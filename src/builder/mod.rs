#![allow(dead_code)] // Allow unused code during development

//! Native Rust build orchestration module
//!
//! This module provides platform-specific build logic that replaces the Python
//! build scripts with native Rust implementations. The goal is ZERO Python
//! dependency - all build logic is implemented in Rust.
//!
//! ## Architecture
//!
//! ```text
//! Rust CLI → build/mod.rs → platforms/<platform>.rs → CMake/Gradle/Hvigor
//! ```
//!
//! ## Modules
//!
//! - `platforms` - Platform-specific builders (linux, macos, windows, ios, android, ohos, etc.)
//! - `toolchains` - Toolchain detection (gcc, clang, xcode, ndk, msvc, mingw, etc.)
//! - `cmake` - CMake configuration and execution
//! - `cache` - Compiler cache support (ccache, sccache)
//! - `analytics` - Build performance metrics and analytics
//! - `incremental` - Incremental build support with smart rebuild detection
//! - `docker` - Docker-based cross-platform builds
//! - `archive` - ZIP archive creation with build_info.json

pub mod analytics;
pub mod archive;
pub mod bazel;
pub mod cache;
pub mod cmake;
pub mod cmake_templates;
pub mod docker;
pub mod elf;
pub mod incremental;
pub mod linkage;
pub mod materialize;
pub mod machine;
pub mod platforms;
pub mod toolchains;
pub mod timing;
pub mod verinfo;
pub mod profile;
pub mod sanitizer;

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::commands::build::{BuildTarget, LinkType, WindowsToolchain};
use crate::config::CcgoConfig;


/// Resolve the C++ runtime for Android/OHOS.
///
/// `--stl` wins, then `[android].stl` / `[ohos].stl` in CCGO.toml, then
/// `c++_shared`. Kept in one place so the two platforms cannot drift, and so the
/// value handed to CMake is the same one reported in build metadata and exported
/// to Gradle (where it decides the `-stdembed` artifact name) — a mismatch there
/// means an artifact named `-stdembed` that actually links the shared runtime.
pub fn resolve_stl(cli: Option<&str>, from_toml: Option<&str>) -> String {
    cli.or(from_toml).unwrap_or("c++_shared").to_string()
}

/// Build options passed to platform builders
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// Target platform
    pub target: BuildTarget,
    /// Architectures to build (platform-specific)
    pub architectures: Vec<String>,
    /// Link type (static, shared, or both)
    pub link_type: LinkType,
    /// Use Docker for building
    pub use_docker: bool,
    /// Automatically use Docker when native build is not possible
    pub auto_docker: bool,
    /// Number of parallel jobs
    pub jobs: Option<usize>,
    /// Maximum Android ABIs built concurrently; shares the total jobs budget.
    /// `0` selects the concurrency automatically to keep the budget busy.
    pub abi_jobs: usize,
    /// Generate IDE project files
    pub ide_project: bool,
    /// Build in release mode
    pub release: bool,
    /// C++ runtime to link against, `c++_shared` or `c++_static`.
    /// `None` = fall back to CCGO.toml, then to `c++_shared`.
    pub stl: Option<String>,
    /// Build only native libraries without packaging (AAR/HAR)
    pub native_only: bool,
    /// Windows toolchain (msvc, mingw, all)
    pub toolchain: WindowsToolchain,
    /// Verbose output
    pub verbose: bool,
    /// Development mode: use pre-built ccgo binary from GitHub releases in Docker
    pub dev: bool,
    /// Do not auto-fetch missing dependencies
    pub no_fetch: bool,
    /// Features to enable (resolved from command line)
    pub features: Vec<String>,
    /// Whether to use default features
    pub use_default_features: bool,
    /// Enable all available features
    pub all_features: bool,
    /// Archive name variants from `--variant` (features do not affect the name)
    pub variants: Vec<String>,
    /// CLI native SDK inputs for KMP; override the corresponding TOML entries.
    pub native_sdks: std::collections::BTreeMap<String, PathBuf>,
    /// Compiler cache type (ccache, sccache, auto, none)
    pub cache: Option<String>,
    /// Show build analytics summary
    pub analytics: bool,
    /// CLI override for project-wide default linkage (`--linkage <value>`).
    /// Falls through to `[build].default_dep_linkage` when `None`.
    pub linkage_default: Option<crate::config::Linkage>,
    /// CLI per-dependency linkage overrides (`--linkage <name>=<value>`).
    /// Highest priority — wins over every CCGO.toml setting.
    pub linkage_overrides: std::collections::HashMap<String, crate::config::Linkage>,
    /// CLI override when the consumer builds as **shared** (`--linkage-on-shared <value>`).
    /// Mirrors `linkage` semantics but only applies when `build_as = shared`.
    pub linkage_on_shared_default: Option<crate::config::Linkage>,
    /// CLI per-dep overrides for shared consumers (`--linkage-on-shared <name>=<value>`).
    pub linkage_on_shared_overrides: std::collections::HashMap<String, crate::config::Linkage>,
    /// CLI override when the consumer builds as **static** (`--linkage-on-static <value>`).
    pub linkage_on_static_default: Option<crate::config::Linkage>,
    /// CLI per-dep overrides for static consumers (`--linkage-on-static <name>=<value>`).
    pub linkage_on_static_overrides: std::collections::HashMap<String, crate::config::Linkage>,
    /// Named build profile to apply (`--profile <name>`). `None` = use defaults.
    pub profile_name: Option<String>,
    /// Built-in sanitizer (`--asan` / `--tsan`). Composes freely with `profile_name`.
    pub sanitizer: Option<sanitizer::SanitizerKind>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            target: BuildTarget::Linux,
            architectures: Vec::new(),
            link_type: LinkType::All,
            stl: None,
            use_docker: false,
            auto_docker: false,
            jobs: None,
            abi_jobs: 0,
            ide_project: false,
            release: true,
            native_only: false,
            toolchain: WindowsToolchain::All,
            verbose: false,
            dev: false,
            no_fetch: false,
            features: Vec::new(),
            variants: Vec::new(),
            native_sdks: std::collections::BTreeMap::new(),
            use_default_features: true,
            all_features: false,
            cache: None,
            analytics: false,
            linkage_default: None,
            linkage_overrides: std::collections::HashMap::new(),
            linkage_on_shared_default: None,
            linkage_on_shared_overrides: std::collections::HashMap::new(),
            linkage_on_static_default: None,
            linkage_on_static_overrides: std::collections::HashMap::new(),
            profile_name: None,
            sanitizer: None,
        }
    }
}

/// Build context containing project configuration and build options
#[derive(Debug)]
pub struct BuildContext {
    /// Measurements shared by parallel build workers.
    pub timings: timing::BuildTimings,
    /// Project root directory (where CCGO.toml is located)
    pub project_root: PathBuf,
    /// Loaded project configuration
    pub config: CcgoConfig,
    /// Build options
    pub options: BuildOptions,
    /// Top-level build directory (e.g. `{project_root}/ccgo_build` or custom from [build].build_dir)
    pub ccgo_build_root: PathBuf,
    /// CMake build directory (ccgo_build/{debug|release}[-<profile>]/<platform>)
    pub cmake_build_dir: PathBuf,
    /// Output directory for final artifacts (target/<platform>)
    pub output_dir: PathBuf,
    /// Git version information
    pub git_version: Option<crate::utils::git_version::GitVersion>,
    /// Resolved profile after inheritance chain expansion. `None` = no profile active.
    pub resolved_profile: Option<crate::builder::profile::ResolvedProfile>,
    /// Package name override from the active profile.
    pub profile_name_override: Option<String>,
}

impl BuildContext {
    /// Create a new build context
    pub fn new(project_root: PathBuf, config: CcgoConfig, options: BuildOptions) -> Self {
        // Convert platform name to lowercase for consistent directory structure
        let platform_name = options.target.to_string().to_lowercase();
        Self::new_with_platform_name(project_root, config, options, platform_name)
    }

    /// Create a build context with an explicit platform directory name.
    ///
    /// `ccgo test` and `ccgo bench` build for the host, so they have no
    /// meaningful `BuildTarget` to pass; both set `BuildTarget::Linux` as a
    /// placeholder. That placeholder is NOT inert: `new()` derives the build
    /// directory from it, so host test builds landed in
    /// `ccgo_build/<mode>/linux/` on macOS and Windows too -- and, worse,
    /// shared that directory with a real `ccgo build linux`, which
    /// `TestsPlatform::build()` wipes on entry. These callers pass the name
    /// their builder already reports from `platform_name()` ("tests",
    /// "benches") instead.
    pub fn new_with_platform_name(
        project_root: PathBuf,
        config: CcgoConfig,
        options: BuildOptions,
        platform_name: String,
    ) -> Self {

        // Resolve the build directory name from config (default: "ccgo_build").
        let build_dir_name = config
            .build
            .as_ref()
            .and_then(|b| b.build_dir.as_deref())
            .unwrap_or(crate::utils::paths::CCGO_BUILD_DIR)
            .to_string();

        // Build subdirectory encodes all three axes:
        //   {mode}[-{profile}][-{sanitizer}]
        //
        //   debug/                        no profile, no sanitizer
        //   release/                      release mode, no extras
        //   debug-ci/                     --profile ci
        //   release-ci/                   --release --profile ci
        //   debug-asan/                   --asan
        //   release-asan/                 --release --asan
        //   debug-ci-asan/                --profile ci --asan
        //   release-ci-tsan/              --release --profile ci --tsan
        let mode = if options.release { "release" } else { "debug" };
        let build_subdir = {
            let mut parts: Vec<String> = vec![mode.to_string()];
            if let Some(ref p) = options.profile_name {
                parts.push(crate::utils::paths::sanitize_for_path(p));
            }
            if let Some(ref s) = options.sanitizer {
                parts.push(s.name().to_string());
            }
            parts.join("-")
        };
        let ccgo_build_root = project_root.join(&build_dir_name);
        let cmake_build_dir = ccgo_build_root.join(&build_subdir).join(&platform_name);
        let output_dir = project_root
            .join("target")
            .join(&build_subdir)
            .join(&platform_name);

        // Get package info (required for builds)
        let package = config
            .package
            .as_ref()
            .expect("Build requires [package] section in CCGO.toml");

        // Calculate git version information (ignore errors - continue without git info)
        let git_version = crate::utils::git_version::GitVersion::from_project_root(
            &project_root,
            &package.version,
        )
        .ok();

        // If [build].verinfo_path is set, regenerate the ccgo verinfo
        // translation unit under ccgo_build/ccgo_generated/ with the
        // current build identity before the C/C++ build starts. Best-
        // effort — skipping on failure so verinfo trouble can't block builds.
        if let Some(header_rel) = config
            .build
            .as_ref()
            .and_then(|b| b.verinfo_path.as_deref())
        {
            if let Some(gv) = git_version.as_ref() {
                let identity = gv.veridentity(&package.version);
                let _ = verinfo::generate(&project_root, header_rel, &package.name, &identity);
            }
        }

        // Resolve cmake flags from profile and sanitizer, then merge.
        //
        // Profile (--profile) is resolved first and owns the base cmake flags.
        // Sanitizer (--asan/--tsan) always extends on top with its cmake flags,
        // whether or not a named profile is also active.
        //
        // apply_profile_scalars() has already validated the profile name before
        // this point, so the panic branch below is unreachable in normal flows.
        let (resolved_profile, profile_name_override) = {
            // Step 1: resolve named profile (if any).
            let (mut base, name_override) = if let Some(ref pname) = options.profile_name {
                match crate::builder::profile::resolve_profile(pname, &config.profile) {
                    Ok(rp) => {
                        let name_override = rp.name.clone();
                        (Some(rp), name_override)
                    }
                    Err(e) => panic!(
                        "BUG: profile '{pname}' was already validated by \
                         apply_profile_scalars but failed here: {e}"
                    ),
                }
            } else {
                (None, None)
            };

            // Step 2: extend with sanitizer cmake flags (always additive).
            if let Some(ref san) = options.sanitizer {
                let san_rp = match crate::builder::profile::resolve_profile(
                    san.name(),
                    &config.profile,
                ) {
                    Ok(rp) => rp,
                    Err(_) => san.to_resolved_profile(),
                };

                if let Some(ref mut b) = base {
                    // Sanitizer always extends, never replaces, the profile cmake flags.
                    b.cmake.c_flags.extend_from_slice(&san_rp.cmake.c_flags);
                    b.cmake.cpp_flags.extend_from_slice(&san_rp.cmake.cpp_flags);
                    b.cmake.link_libraries.extend_from_slice(&san_rp.cmake.link_libraries);
                    b.cmake.link_options.extend_from_slice(&san_rp.cmake.link_options);
                    b.cmake.frameworks.extend_from_slice(&san_rp.cmake.frameworks);
                    b.cmake.arguments.extend_from_slice(&san_rp.cmake.arguments);
                    b.cmake.directory_options.extend_from_slice(&san_rp.cmake.directory_options);
                    for (plat, san_cmake) in &san_rp.platform_cmake {
                        let acc = b.platform_cmake.entry(plat.clone()).or_default();
                        acc.c_flags.extend_from_slice(&san_cmake.c_flags);
                        acc.cpp_flags.extend_from_slice(&san_cmake.cpp_flags);
                        acc.link_libraries.extend_from_slice(&san_cmake.link_libraries);
                        acc.link_options.extend_from_slice(&san_cmake.link_options);
                        acc.frameworks.extend_from_slice(&san_cmake.frameworks);
                        acc.arguments.extend_from_slice(&san_cmake.arguments);
                        acc.directory_options.extend_from_slice(&san_cmake.directory_options);
                    }
                } else {
                    base = Some(san_rp);
                }
            }

            (base, name_override)
        };

        Self {
            project_root,
            config,
            options,
            ccgo_build_root,
            cmake_build_dir,
            output_dir,
            git_version,
            resolved_profile,
            profile_name_override,
            timings: Default::default(),
        }
    }

    /// Get the library name from config
    pub fn lib_name(&self) -> &str {
        if let Some(ref name) = self.profile_name_override {
            return name.as_str();
        }
        &self
            .config
            .package
            .as_ref()
            .expect("Build requires [package] section")
            .name
    }

    /// Get the include source directory for SDK packaging.
    /// Uses explicit headers, upstream installed headers, or the default `include/`.
    pub fn include_source_dir(&self) -> PathBuf {
        if let Some(src) = self.config.include.as_ref().and_then(|c| c.src.as_deref()) {
            self.project_root.join(src)
        } else {
            let platform = self.options.target.to_string().to_lowercase();
            if self.cmake_user_config(&platform).source_dir.is_some() {
                self.cmake_build_dir.join("upstream-include")
            } else {
                self.project_root.join("include")
            }
        }
    }

    /// Get the version string
    pub fn version(&self) -> &str {
        &self
            .config
            .package
            .as_ref()
            .expect("Build requires [package] section")
            .version
    }

    /// Publish suffix (e.g., "beta.18-dirty").
    ///
    /// Plan A (Cargo-aligned): always empty. The version comes solely from
    /// `[package].version` in CCGO.toml; git state is not folded into it.
    /// Retained as a `&str` API so filename templates can pass it through
    /// unchanged — ArchiveBuilder & friends already short-circuit on empty.
    pub fn publish_suffix(&self) -> &str {
        ""
    }

    /// Get the full version (same as `version()` under Plan A — no suffix
    /// is ever appended). Name retained for API compatibility.
    pub fn version_with_suffix(&self) -> &str {
        self.version()
    }

    /// Bound total compile jobs by the CPUs available to this process.
    pub fn jobs(&self) -> usize {
        bounded_jobs(self.options.jobs, num_cpus())
    }

    /// Get the CCGO_CONFIG_DEPS_MAP string for CMake
    ///
    /// Format: "module1;dep1,dep2;module2;dep3"
    /// This tells CMake which submodules depend on which other submodules
    /// for proper shared library linking.
    pub fn deps_map(&self) -> Option<String> {
        let submodule_deps = self
            .config
            .build
            .as_ref()
            .map(|b| &b.submodule_deps)
            .filter(|deps| !deps.is_empty())?;

        let mut deps_list = Vec::new();
        for (module, deps) in submodule_deps {
            if !deps.is_empty() {
                deps_list.push(module.clone());
                deps_list.push(deps.join(","));
            }
        }

        if deps_list.is_empty() {
            None
        } else {
            Some(deps_list.join(";"))
        }
    }

    /// Get the symbol visibility setting (0 = hidden, 1 = default)
    pub fn symbol_visibility(&self) -> u8 {
        if self
            .config
            .build
            .as_ref()
            .map(|b| b.symbol_visibility)
            .unwrap_or(false)
        {
            1
        } else {
            0
        }
    }

    /// Extract the three global-platform linkage fields from the platform-specific
    /// config section (e.g. `[platforms.android]`). Returns `(build_as_hint,
    /// default_hint)` where `build_as_hint` is the consumer-specific field and
    /// `default_hint` is `default_dep_linkage`.
    fn global_platform_linkage(
        &self,
        platform: &str,
        consumer: &crate::commands::build::LinkType,
    ) -> (Option<crate::config::Linkage>, Option<crate::config::Linkage>) {
        use crate::commands::build::LinkType;
        let p = self.config.platforms.as_ref();
        macro_rules! extract {
            ($cfg:expr) => {{
                let build_as = $cfg.and_then(|c| match consumer {
                    LinkType::Shared => c.dep_linkage_on_shared,
                    LinkType::Static => c.dep_linkage_on_static,
                    _ => None,
                });
                (build_as, $cfg.and_then(|c| c.default_dep_linkage))
            }};
        }
        match platform {
            "android" => extract!(p.and_then(|p| p.android.as_ref())),
            "ios" => extract!(p.and_then(|p| p.ios.as_ref())),
            "macos" => extract!(p.and_then(|p| p.macos.as_ref())),
            "ohos" => extract!(p.and_then(|p| p.ohos.as_ref())),
            "linux" => extract!(p.and_then(|p| p.linux.as_ref())),
            "windows" => extract!(p.and_then(|p| p.windows.as_ref())),
            _ => (None, None),
        }
    }

    /// The effective dependency set for the current `--variant` selection.
    ///
    /// Single source of truth for what every dependency-consuming path should
    /// operate on. Empty `overlay_variants` means the base `[[dependencies]]`.
    pub fn effective_dependencies(&self) -> Result<crate::config::EffectiveDependencies> {
        self.config.effective_dependencies(&self.options.variants)
    }

    /// Root directory for installed dependencies: `.ccgo/deps` (base) or
    /// `.ccgo/variant-deps/<slug>` (variant overlay).
    pub fn deps_dir(&self) -> Result<PathBuf> {
        Ok(self.effective_dependencies()?.deps_dir(&self.project_root))
    }

    /// Root directory for vendored dependencies: `project_root/vendor` (base) or
    /// `project_root/vendor/.variants/<slug>` (variant overlay).
    pub fn vendor_dir(&self) -> Result<PathBuf> {
        Ok(self
            .effective_dependencies()?
            .vendor_root(&self.project_root.join("vendor")))
    }

    /// CMake variables that select the current effective dependency/vendor
    /// roots: `[("CCGO_DEPS_DIR", deps_dir), ("CCGO_VENDOR_DIR", vendor_dir)]`.
    ///
    /// Passed on every configure so `find_ccgo_dependencies()` scans exactly the
    /// effective set (and not the base roots a variant overlay may have removed).
    pub fn dependency_cmake_vars(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![
            (
                "CCGO_DEPS_DIR".to_string(),
                self.deps_dir()?.to_string_lossy().into_owned(),
            ),
            (
                "CCGO_VENDOR_DIR".to_string(),
                self.vendor_dir()?.to_string_lossy().into_owned(),
            ),
        ])
    }

    /// Resolve and get enabled features based on build options
    ///
    /// Returns the full set of enabled features after resolving:
    /// - Default features (unless --no-default-features)
    /// - Explicitly requested features (--features), merged with the features
    ///   declared by the selected `--variant` blocks
    /// - All features (if --all-features)
    pub fn resolved_features(&self) -> Result<HashSet<String>> {
        let features_config = &self.config.features;

        if self.options.all_features {
            // Enable all available features
            let mut all = HashSet::new();
            for name in features_config.feature_names() {
                features_config.resolve_feature(name, &mut all)?;
            }
            // Also include default features
            features_config.resolve_feature("default", &mut all)?;
            Ok(all)
        } else {
            // Merge variant-declared features into the requested set, then
            // resolve with/without defaults.
            let requested = self.config.feature_requests_with_variants(
                &self.options.variants,
                &self.options.features,
            );
            features_config.resolve_features(&requested, self.options.use_default_features)
        }
    }

    /// Get CMake feature definitions as a semicolon-separated list
    ///
    /// Returns a string like "CCGO_FEATURE_NETWORKING;CCGO_FEATURE_ADVANCED"
    /// that can be passed to CMake as compile definitions.
    pub fn cmake_feature_defines(&self) -> Result<String> {
        let resolved = self.resolved_features()?;
        let defines: Vec<String> = resolved
            .iter()
            .filter(|f| !f.contains('/')) // Skip dep/feature syntax
            .map(|f| format!("CCGO_FEATURE_{}", f.to_uppercase().replace('-', "_")))
            .collect();
        Ok(defines.join(";"))
    }

/// Variant tail for a component file name: `-OVERSEA-STDEMBED`, or empty.
    ///
    /// Same dimensions the SDK archive uses, so a component never collides with
    /// the other flavor's copy in `target/<mode>/<platform>/`.
    pub fn variant_tail(&self, stl: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        if stl.ends_with("_static") {
            parts.push("stdembed".to_string());
        }
        parts.extend(self.options.variants.iter().cloned());
        let mut parts: Vec<String> = parts.iter().map(|p| p.to_uppercase()).collect();
        parts.sort();
        parts.dedup();
        if parts.is_empty() {
            String::new()
        } else {
            format!("-{}", parts.join("-"))
        }
    }

        /// An `ArchiveBuilder` with every name dimension already applied: the
    /// static-STL `stdembed` marker plus any `--variant`.
    ///
    /// Features deliberately do NOT show up here. Two variants may share a
    /// feature, so deriving the name from `-F` would be ambiguous; naming the
    /// artifact stays an explicit `--variant` decision.
    pub fn archive_builder(
        &self,
        platform: &str,
        stl: &str,
    ) -> Result<crate::builder::archive::ArchiveBuilder> {
        let mut archive = crate::builder::archive::ArchiveBuilder::new(
            self.lib_name(),
            self.version(),
            self.publish_suffix(),
            self.options.release,
            platform,
            self.output_dir.clone(),
        )?.with_performance(self.timings.clone());
        if stl.ends_with("_static") {
            archive = archive.with_variant("stdembed");
        }
        for variant in &self.options.variants {
            archive = archive.with_variant(variant.as_str());
        }
        Ok(archive)
    }

    /// Get enabled dependencies (non-optional + enabled optional deps)
    pub fn enabled_dependencies(&self) -> Result<Vec<&crate::config::DependencyConfig>> {
        let resolved = self.resolved_features()?;
        Ok(self
            .config
            .features
            .get_enabled_optional_deps(&resolved, &self.config.dependencies))
    }

    /// Get the CCGO cmake directory path
    ///
    /// Searches in the following order:
    /// 1. Embedded CMake templates (extracted to ~/.ccgo/cmake/)
    /// 2. CCGO_CMAKE_DIR environment variable
    /// 3. Relative to ccgo-rs binary (for development)
    /// 4. Installed ccgo package location
    pub fn ccgo_cmake_dir(&self) -> Option<PathBuf> {
        // 1. Use embedded CMake templates (primary method)
        if let Ok(cmake_dir) = cmake_templates::get_cmake_dir() {
            return Some(cmake_dir);
        }

        // 2. Check environment variable (fallback)
        if let Ok(dir) = std::env::var("CCGO_CMAKE_DIR") {
            let path = PathBuf::from(dir);
            if path.exists() {
                return Some(path);
            }
        }

        // 3. Check relative to current executable (development mode)
        if let Ok(exe) = std::env::current_exe() {
            // Go up from ccgo-rs/target/debug/ccgo to ccgo-rs/../ccgo/ccgo/build_scripts/cmake
            if let Some(ccgo_rs_root) = exe
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
            {
                let cmake_dir = ccgo_rs_root
                    .parent()
                    .map(|p| p.join("ccgo/ccgo/build_scripts/cmake"));
                if let Some(ref dir) = cmake_dir {
                    if dir.exists() {
                        return cmake_dir;
                    }
                }
            }
        }

        // 4. Try to find installed ccgo package via pip (last resort)
        if let Ok(output) = std::process::Command::new("pip3")
            .args(["show", "-f", "ccgo"])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // Parse "Location: /path/to/site-packages"
                for line in stdout.lines() {
                    if let Some(location) = line.strip_prefix("Location: ") {
                        let cmake_dir =
                            PathBuf::from(location.trim()).join("ccgo/build_scripts/cmake");
                        if cmake_dir.exists() {
                            return Some(cmake_dir);
                        }
                    }
                }
            }
        }

        None
    }

    /// Resolve compiler caching, reporting explicit unavailable selections.
    pub fn compiler_cache(&self) -> Result<Option<cache::CacheConfig>> {
        cache::CacheConfig::resolve(self.options.cache.as_deref())
    }

    /// Get CCGO.toml configuration hash
    pub fn config_hash(&self) -> Result<String> {
        let config_path = self.project_root.join("CCGO.toml");
        incremental::BuildState::hash_config(&config_path)
    }

    /// Get build options hash
    pub fn options_hash(&self) -> String {
        // Create a canonical string representation of build options
        let mut options_str = format!(
            "target={:?},arch={:?},link={:?},release={},jobs={:?},features={:?},variants={:?},cache={:?}",
            self.options.target,
            self.options.architectures,
            self.options.link_type,
            self.options.release,
            self.options.jobs,
            self.options.features,
            self.options.variants,
            self.options.cache
        );
        if self.options.target == BuildTarget::Windows {
            options_str.push_str(&format!(",msvc={:?}", self.config.windows_msvc()));
        }
        incremental::BuildState::hash_options(&options_str)
    }

    /// Resolve the linkage for every entry in the effective dependency set
    /// against the dep's already-fetched artifacts in the effective deps root
    /// (`.ccgo/deps/<name>/`, or `.ccgo/variant-deps/<slug>/<name>/` when a
    /// variant overlay is selected). Returns `(name, ResolvedLinkage)` pairs
    /// for CMake to consume.
    pub fn resolved_dep_linkages(
        &self,
        platform: &str,
        consumer: LinkType,
    ) -> anyhow::Result<Vec<(String, crate::builder::linkage::ResolvedLinkage)>> {
        use crate::builder::linkage::{detect_dep_artifacts, resolve_linkage};

        if consumer == LinkType::All {
            anyhow::bail!(
                "resolved_dep_linkages requires a concrete consumer (static or shared), got all"
            );
        }

        // Normalize platform to lowercase: artifact paths
        // (<deps root>/<name>/lib/<platform>/, whether base `.ccgo/deps` or a
        // variant `.ccgo/variant-deps/<slug>`) are always lowercase, but
        // PlatformBuilder::platform_name() returns "Android" (capital A) for
        // historical reasons. Lowercase here so the helper is resilient to
        // whatever the caller passes.
        let platform = platform.to_lowercase();

        // Resolve the effective dependency set for the current `--variant`
        // selection, and iterate only those deps (from the effective root).
        let effective = self.effective_dependencies()?;
        let deps_root = effective.deps_dir(&self.project_root);

        // Warn about CLI per-dep overrides that reference a dep that isn't
        // declared in the effective dependency set — likely a user typo. Don't
        // fail; the override just won't apply, same as cargo's behavior on
        // unknown --features.
        let declared: std::collections::HashSet<&str> = effective
            .deps
            .iter()
            .map(|d| d.name.as_str())
            .collect();
        for name in self.options.linkage_overrides.keys() {
            if !declared.contains(name.as_str()) {
                eprintln!(
                    "warning: --linkage {name}=<...> referenced an unknown dependency. \
                     '{name}' is not declared in the effective dependencies; the override is ignored. \
                     Declared deps: {}",
                    if declared.is_empty() {
                        "(none)".to_string()
                    } else {
                        let mut names: Vec<&&str> = declared.iter().collect();
                        names.sort();
                        names
                            .iter()
                            .map(|s| s.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                );
            }
        }

        let mut out = Vec::new();
        for dep in &effective.deps {
            let dep_root = deps_root.join(&dep.name);
            let artifacts = detect_dep_artifacts(&dep_root, &platform);
            let hint = self.resolved_linkage_hint(dep, &platform, &consumer);
            let resolved = resolve_linkage(consumer.clone(), artifacts, hint, &dep.name)?;
            out.push((dep.name.clone(), resolved));
        }
        Ok(out)
    }

    /// Extract the four profile dep-linkage tiers for `resolved_linkage_hint`.
    /// Returns `(plat_build_as, global_build_as, plat_default, global_default)`.
    fn profile_linkage_tiers(
        &self,
        platform: &str,
        consumer: &crate::commands::build::LinkType,
    ) -> (
        Option<crate::config::Linkage>,
        Option<crate::config::Linkage>,
        Option<crate::config::Linkage>,
        Option<crate::config::Linkage>,
    ) {
        use crate::commands::build::LinkType;

        let (plat_build_as, plat_default) = self
            .resolved_profile
            .as_ref()
            .and_then(|rp| rp.platform_dep_linkage.get(platform))
            .map(|pdl| {
                let build_as = match consumer {
                    LinkType::Shared => pdl.on_shared,
                    LinkType::Static => pdl.on_static,
                    _ => None,
                };
                (build_as, pdl.default)
            })
            .unwrap_or((None, None));

        let global_build_as =
            self.resolved_profile.as_ref().and_then(|rp| match consumer {
                LinkType::Shared => rp.dep_linkage.on_shared,
                LinkType::Static => rp.dep_linkage.on_static,
                _ => None,
            });

        let global_default = self
            .resolved_profile
            .as_ref()
            .and_then(|rp| rp.dep_linkage.default);

        (plat_build_as, global_build_as, plat_default, global_default)
    }

    /// Resolve the linkage hint for a single dep using the canonical 8-tier
    /// precedence chain. Centralises the rule so [`Self::resolved_dep_linkages`]
    /// (which feeds the resolver) and [`Self::materialize_source_deps`] (which
    /// feeds the recursive build) cannot drift.
    ///
    /// Precedence (highest to lowest, after CLI overrides):
    ///   1. CLI per-dep (`--linkage <name>=<value>`)
    ///   2. CLI default (`--linkage <value>`)
    ///   3. dep.{platform}.linkage_on_{shared|static}  (platform + build_as + dep)
    ///   4. dep.linkage_on_{shared|static}              (build_as + dep)
    ///   5. dep.{platform}.linkage                      (platform + dep)
    ///   6. dep.linkage                                 (dep only)
    ///   7. [platforms.X].dep_linkage_on_{shared|static} (global: platform + build_as)
    ///   8. [build].dep_linkage_on_{shared|static}       (global: build_as)
    ///   9. [platforms.X].default_dep_linkage             (global: platform)
    ///  10. [build].default_dep_linkage                   (global default)
    ///  11. None → resolver picks based on artifacts
    ///
    /// CLI `--linkage-on-shared/static` flags mirror the TOML `linkage_on_shared/static`
    /// fields but sit above their TOML counterparts in priority:
    ///   - `--linkage-on-shared <name>=<value>` beats tier 3
    ///   - `--linkage-on-shared <value>`        beats tier 4
    fn resolved_linkage_hint(
        &self,
        dep: &crate::config::DependencyConfig,
        platform: &str,
        consumer: &crate::commands::build::LinkType,
    ) -> Option<crate::config::Linkage> {
        use crate::commands::build::LinkType;

        let plat_dep = dep.platform_config(platform);
        let (global_plat_build_as, global_plat_default) =
            self.global_platform_linkage(platform, consumer);
        let build_cfg = self.config.build.as_ref();

        let global_build_as = build_cfg.and_then(|b| match consumer {
            LinkType::Shared => b.dep_linkage_on_shared,
            LinkType::Static => b.dep_linkage_on_static,
            _ => None,
        });
        let global_default = build_cfg.and_then(|b| b.default_dep_linkage);

        // Profile dep_linkage tiers (above CCGO.toml global, below per-dep)
        let (profile_plat_build_as, profile_global_build_as, profile_plat_default, profile_global_default) =
            self.profile_linkage_tiers(platform, consumer);

        let plat_dep_build_as = plat_dep.and_then(|p| match consumer {
            LinkType::Shared => p.linkage_on_shared,
            LinkType::Static => p.linkage_on_static,
            _ => None,
        });
        let dep_build_as = match consumer {
            LinkType::Shared => dep.linkage_on_shared,
            LinkType::Static => dep.linkage_on_static,
            _ => None,
        };

        // CLI build-as-specific overrides (above toml per-dep)
        let (cli_build_as_override, cli_build_as_default) = match consumer {
            LinkType::Shared => (
                self.options
                    .linkage_on_shared_overrides
                    .get(&dep.name)
                    .copied(),
                self.options.linkage_on_shared_default,
            ),
            LinkType::Static => (
                self.options
                    .linkage_on_static_overrides
                    .get(&dep.name)
                    .copied(),
                self.options.linkage_on_static_default,
            ),
            _ => (None, None),
        };

        self.options
            .linkage_overrides
            .get(&dep.name)
            .copied()
            .or(self.options.linkage_default)
            .or(cli_build_as_override)
            .or(cli_build_as_default)
            .or(plat_dep_build_as)
            .or(dep_build_as)
            .or_else(|| plat_dep.and_then(|p| p.linkage))
            .or(dep.linkage)
            // Profile tiers: above CCGO.toml global, below per-dep
            .or(profile_plat_build_as)
            .or(profile_global_build_as)
            .or(profile_plat_default)
            .or(profile_global_default)
            // CCGO.toml global tiers
            .or(global_plat_build_as)
            .or(global_build_as)
            .or(global_plat_default)
            .or(global_default)
    }

    /// Resolve the linkage hint for materialize (pre-build of source deps).
    ///
    /// `materialize_source_deps` builds dep artifacts without knowing which
    /// build-as the final consumer will use. If both Shared and Static consumers
    /// would select the same hint, use it (avoids building artifacts we won't
    /// need). If they differ, return `None` so the materializer builds both
    /// artifact shapes.
    fn resolved_materialize_hint(
        &self,
        dep: &crate::config::DependencyConfig,
        platform: &str,
    ) -> Option<crate::config::Linkage> {
        use crate::commands::build::LinkType;
        let shared_hint = self.resolved_linkage_hint(dep, platform, &LinkType::Shared);
        let static_hint = self.resolved_linkage_hint(dep, platform, &LinkType::Static);
        if shared_hint == static_hint {
            shared_hint
        } else {
            None
        }
    }

    /// Run the source-only-dep materialize pass: for any dep that ships
    /// source code we can rebuild from, spawn `ccgo build` inside it when
    /// its artifacts are missing OR the source has changed since the last
    /// successful materialize. Skips deps whose source fingerprint matches
    /// the persisted sidecar AND whose `lib/<platform>/` already has
    /// artifacts on disk.
    pub fn materialize_source_deps(&self, platform: &str) -> anyhow::Result<()> {
        use crate::builder::materialize::{
            global_fingerprint_cache, materialize_source_deps_with_msvc,
        };

        // Build only the effective dependency set, from the effective root.
        let effective = self.effective_dependencies()?;
        let deps_root = effective.deps_dir(&self.project_root);
        let fingerprint_scope = effective.slug();

        let dep_hints: Vec<(String, Option<crate::config::Linkage>)> = effective
            .deps
            .iter()
            .map(|d| (d.name.clone(), self.resolved_materialize_hint(d, platform)))
            .collect();

        // `BuildOptions::architectures` is already lowercased by
        // `parse_arch_arg` at parse time, but `materialize_source_deps_inner`
        // requires lowercase for fingerprint-key consistency. Re-applying
        // is cheap and pins the invariant locally so a future change to
        // `parse_arch_arg` can't silently corrupt cache keys.
        let archs: Vec<String> = self
            .options
            .architectures
            .iter()
            .map(|a| a.to_lowercase())
            .collect();

        let ccgo_bin =
            std::env::current_exe().context("failed to resolve current ccgo binary path")?;

        let msvc = if platform.eq_ignore_ascii_case("windows")
            && self.options.toolchain != WindowsToolchain::Mingw
            && toolchains::msvc::is_msvc_available()
        {
            Some(self.config.windows_msvc()?)
        } else {
            None
        };
        materialize_source_deps_with_msvc(
            &self.project_root,
            platform,
            &archs,
            self.options.release,
            &dep_hints,
            ccgo_bin.to_str().context("ccgo binary path is not UTF-8")?,
            &global_fingerprint_cache(),
            &deps_root,
            &fingerprint_scope,
            msvc.as_ref(),
            Some(self.options.toolchain.to_string().as_str()),
        )
    }

    /// Return merged cmake user config: 4 layers concatenated (each after the previous):
    /// 1. global `[build.cmake]`
    /// 2. profile global cmake
    /// 3. platform `[platforms.X.build.cmake]`
    /// 4. profile per-platform cmake
    pub fn cmake_user_config(&self, platform: &str) -> crate::config::CmakeUserConfig {
        use crate::config::CmakeUserConfig;

        let global = self
            .config
            .build
            .as_ref()
            .and_then(|b| b.cmake.clone())
            .unwrap_or_default();

        let profile_global = self
            .resolved_profile
            .as_ref()
            .map(|rp| CmakeUserConfig {
                arguments: rp.cmake.arguments.clone(),
                c_flags: rp.cmake.c_flags.clone(),
                cpp_flags: rp.cmake.cpp_flags.clone(),
                link_libraries: rp.cmake.link_libraries.clone(),
                link_options: rp.cmake.link_options.clone(),
                frameworks: rp.cmake.frameworks.clone(),
                directory_options: rp.cmake.directory_options.clone(),
                ..Default::default()
            })
            .unwrap_or_default();

        let p = self.config.platforms.as_ref();
        let plat_lower = platform.to_lowercase();
        let platform_cfg: CmakeUserConfig = match plat_lower.as_str() {
            "android" => p
                .and_then(|p| p.android.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            "ios" => p
                .and_then(|p| p.ios.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            "macos" => p
                .and_then(|p| p.macos.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            "windows" => p
                .and_then(|p| p.windows.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            "linux" => p
                .and_then(|p| p.linux.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            "ohos" => p
                .and_then(|p| p.ohos.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake.clone())
                .unwrap_or_default(),
            _ => CmakeUserConfig::default(),
        };

        let profile_plat = self
            .resolved_profile
            .as_ref()
            .and_then(|rp| rp.platform_cmake.get(plat_lower.as_str()))
            .map(|rc| CmakeUserConfig {
                arguments: rc.arguments.clone(),
                c_flags: rc.c_flags.clone(),
                cpp_flags: rc.cpp_flags.clone(),
                link_libraries: rc.link_libraries.clone(),
                link_options: rc.link_options.clone(),
                frameworks: rc.frameworks.clone(),
                directory_options: rc.directory_options.clone(),
                ..Default::default()
            })
            .unwrap_or_default();

        CmakeUserConfig {
            source_dir: platform_cfg.source_dir.or(global.source_dir),
            target: platform_cfg.target.or(global.target),
            install_include_dir: platform_cfg
                .install_include_dir
                .or(global.install_include_dir),
            arguments: [
                global.arguments,
                profile_global.arguments,
                platform_cfg.arguments,
                profile_plat.arguments,
            ]
            .concat(),
            c_flags: [
                global.c_flags,
                profile_global.c_flags,
                platform_cfg.c_flags,
                profile_plat.c_flags,
            ]
            .concat(),
            link_libraries: [
                global.link_libraries,
                profile_global.link_libraries,
                platform_cfg.link_libraries,
                profile_plat.link_libraries,
            ]
            .concat(),
            link_options: [
                global.link_options,
                profile_global.link_options,
                platform_cfg.link_options,
                profile_plat.link_options,
            ]
            .concat(),
            frameworks: [
                global.frameworks,
                profile_global.frameworks,
                platform_cfg.frameworks,
                profile_plat.frameworks,
            ]
            .concat(),
            directory_options: [
                global.directory_options,
                profile_global.directory_options,
                platform_cfg.directory_options,
                profile_plat.directory_options,
            ]
            .concat(),
            cpp_flags: [
                global.cpp_flags,
                profile_global.cpp_flags,
                platform_cfg.cpp_flags,
                profile_plat.cpp_flags,
            ]
            .concat(),
        }
    }

    /// Compute explicit cmake file list for the given platform.
    ///
    /// Returns `None` when neither global nor platform `cmake_file` is configured
    /// (cmake will auto-discover `CCGO.cmake`). Returns `Some(files)` — possibly
    /// empty — when at least one side is configured; an empty vec suppresses all
    /// cmake file inclusion.
    pub fn cmake_user_files(&self, platform: &str) -> Option<Vec<std::path::PathBuf>> {
        let global = self
            .config
            .build
            .as_ref()
            .and_then(|b| b.cmake_file.as_deref());

        let p = self.config.platforms.as_ref();
        let plat_lower = platform.to_lowercase();
        let platform_val: Option<&str> = match plat_lower.as_str() {
            "android" => p
                .and_then(|p| p.android.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            "ios" => p
                .and_then(|p| p.ios.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            "macos" => p
                .and_then(|p| p.macos.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            "windows" => p
                .and_then(|p| p.windows.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            "linux" => p
                .and_then(|p| p.linux.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            "ohos" => p
                .and_then(|p| p.ohos.as_ref())
                .and_then(|a| a.build.as_ref())
                .and_then(|b| b.cmake_file.as_deref()),
            _ => None,
        };

        match (global, platform_val) {
            (None, None) => None,
            (g, p) => {
                // Platform "" suppresses everything regardless of global.
                if p == Some("") {
                    return Some(vec![]);
                }
                let mut files: Vec<std::path::PathBuf> = vec![];
                if let Some(g) = g {
                    if !g.is_empty() {
                        files.push(self.project_root.join(g));
                    }
                    // global "" with no platform override → files stays empty → suppress
                }
                if let Some(p) = p {
                    if !p.is_empty() {
                        files.push(self.project_root.join(p));
                    }
                }
                Some(files)
            }
        }
    }

    /// Create incremental build analyzer for a specific link type
    pub fn create_incremental_analyzer(
        &self,
        link_type: &str,
    ) -> Result<incremental::IncrementalAnalyzer> {
        let config_hash = self.config_hash()?;
        let options_hash = self.options_hash();

        incremental::IncrementalAnalyzer::new(
            &self.cmake_build_dir,
            self.lib_name().to_string(),
            self.options.target.to_string(),
            link_type.to_string(),
            config_hash,
            options_hash,
        )
    }
}

/// Get number of CPUs for parallel builds
fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(1)
}

fn bounded_jobs(requested: Option<usize>, available: usize) -> usize {
    requested.unwrap_or(available).max(1).min(available.max(1))
}

/// Build information stored in build_info.json
///
/// Field names are aligned with Python ccgo for compatibility:
/// - `project` (not `name`) - Project name (lowercase)
/// - `build_time` (not `timestamp`) - ISO 8601 with microseconds, local time
/// - `build_host` - Build host OS (Darwin, Linux, Windows)
#[derive(Debug, Serialize, Deserialize)]
pub struct BuildInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance: Option<timing::PerformanceReport>,
    /// Project name (lowercase) - renamed from 'name' to match Python ccgo
    pub project: String,
    /// Platform name (linux, windows, macos, ios, android, ohos, etc.)
    pub platform: String,
    /// Version string
    pub version: String,
    /// Link type (static, shared, both)
    pub link_type: String,
    /// Build timestamp (ISO 8601 with microseconds, local time) - renamed from 'timestamp'
    pub build_time: String,
    /// Build host OS (Darwin, Linux, Windows, etc.)
    pub build_host: String,
    /// Architectures built
    pub architectures: Vec<String>,
    /// Toolchain used (optional, e.g., "msvc", "mingw")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<String>,
    /// Git commit hash (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
    /// Git branch (if available)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// Comprehensive build information matching pyccgo format
///
/// This is the full JSON structure that matches Python ccgo's build_info output:
/// - build_metadata: version, generated_at, generator
/// - project: name, version
/// - git: branch, revision, revision_full, tag, is_dirty, remote_url
/// - build: time, timestamp, platform, and platform-specific info
/// - environment: os, os_version, python_version, ccgo_version
#[derive(Debug, Serialize, Deserialize)]
pub struct BuildInfoFull {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub performance: Option<timing::PerformanceReport>,
    pub build_metadata: BuildMetadata,
    pub project: ProjectInfo,
    pub git: GitInfo,
    pub build: BuildDetails,
    pub environment: EnvironmentInfo,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BuildMetadata {
    pub version: String,
    pub generated_at: String,
    pub generator: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct GitInfo {
    pub branch: String,
    pub revision: String,
    pub revision_full: String,
    pub tag: String,
    pub is_dirty: bool,
    pub remote_url: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct BuildDetails {
    pub time: String,
    pub timestamp: i64,
    pub platform: String,
    /// Platform-specific build info (ios, android, etc.)
    #[serde(flatten)]
    pub platform_info: Option<PlatformBuildInfo>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PlatformBuildInfo {
    Ios { ios: IosBuildInfo },
    Android { android: AndroidBuildInfo },
    Macos { macos: MacosBuildInfo },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IosBuildInfo {
    pub xcode_version: String,
    pub xcode_build: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AndroidBuildInfo {
    pub ndk_version: String,
    pub stl: String,
    pub min_sdk_version: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MacosBuildInfo {
    pub xcode_version: String,
    pub xcode_build: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EnvironmentInfo {
    pub os: String,
    pub os_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python_version: Option<String>,
    pub ccgo_version: String,
}

/// Trait for platform-specific builders
pub trait PlatformBuilder {
    /// Get the platform name
    fn platform_name(&self) -> &str;

    /// Get default architectures for this platform
    fn default_architectures(&self) -> Vec<String>;

    /// Validate build prerequisites (toolchains, SDKs, etc.)
    fn validate_prerequisites(&self, ctx: &BuildContext) -> Result<()>;

    /// Execute the build
    fn build(&self, ctx: &BuildContext) -> Result<BuildResult>;

    /// Clean build artifacts
    fn clean(&self, ctx: &BuildContext) -> Result<()>;
}

/// Result of a successful build
#[derive(Debug)]
pub struct BuildResult {
    /// Path to the main SDK archive
    pub sdk_archive: PathBuf,
    /// Path to the symbols archive (if generated)
    pub symbols_archive: Option<PathBuf>,
    /// Path to the AAR archive (Android only, if generated)
    pub aar_archive: Option<PathBuf>,
    /// Build duration in seconds
    pub duration_secs: f64,
    /// Architectures that were built
    pub architectures: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::build::LinkType;
    use crate::config::{BuildConfig, CcgoConfig, DependencyConfig, Linkage, PlatformLinkageConfig};

    fn make_ctx(options: BuildOptions, config: CcgoConfig) -> BuildContext {
        BuildContext {
            project_root: PathBuf::from("/tmp/test"),
            config,
            options,
            ccgo_build_root: PathBuf::from("/tmp/test/ccgo_build"),
            cmake_build_dir: PathBuf::from("/tmp/test/ccgo_build"),
            output_dir: PathBuf::from("/tmp/test/target"),
            git_version: None,
            resolved_profile: None,
            profile_name_override: None,
            timings: Default::default(),
        }
    }

    #[test]
    fn compile_jobs_respect_process_cpu_budget() {
        for (requested, available, expected) in [
            (None, 8, 8),
            (Some(12), 4, 4),
            (Some(2), 8, 2),
            (Some(0), 8, 1),
            (None, 0, 1),
        ] {
            assert_eq!(bounded_jobs(requested, available), expected);
        }
    }

    #[test]
    fn dependency_linkage_is_resolved_per_build_axis() {
        let tmp = tempfile::tempdir().unwrap();
        let dep_lib = tmp.path().join(".ccgo/deps/dep/lib/macos");
        std::fs::create_dir_all(dep_lib.join("static")).unwrap();
        std::fs::create_dir_all(dep_lib.join("shared")).unwrap();
        std::fs::write(dep_lib.join("static/libdep.a"), b"x").unwrap();
        std::fs::write(dep_lib.join("shared/libdep.dylib"), b"x").unwrap();

        let config: CcgoConfig = toml::from_str(
            "[package]\nname = \"demo\"\nversion = \"1.0.0\"\n\n[[dependencies]]\nname = \"dep\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        let mut ctx = make_ctx(BuildOptions::default(), config);
        ctx.project_root = tmp.path().to_path_buf();

        let static_links = ctx
            .resolved_dep_linkages("macos", LinkType::Static)
            .unwrap();
        assert_eq!(static_links[0].1.to_string(), "static-external");

        let shared_links = ctx
            .resolved_dep_linkages("macos", LinkType::Shared)
            .unwrap();
        assert_eq!(shared_links[0].1.to_string(), "shared-external");
    }

    fn bare_dep(name: &str) -> DependencyConfig {
        DependencyConfig {
            name: name.to_string(),
            ..Default::default()
        }
    }

    fn bare_config() -> CcgoConfig {
        toml::from_str("").expect("empty toml should parse")
    }

    fn bare_options() -> BuildOptions {
        BuildOptions::default()
    }

    // --- archive name variants ---

    fn variant_ctx(toml: &str, features: &[&str], variants: &[&str]) -> BuildContext {
        let toml = format!("[package]\nname = \"demo\"\nversion = \"5.1.0\"\n\n{toml}");
        let config: CcgoConfig = toml::from_str(&toml).expect("toml should parse");
        let mut options = bare_options();
        options.features = features.iter().map(|s| s.to_string()).collect();
        options.variants = variants.iter().map(|s| s.to_string()).collect();
        make_ctx(options, config)
    }

    fn variant_name(ctx: &BuildContext) -> String {
        ctx.archive_builder("Android", "c++_shared")
            .expect("archive builder")
            .archive_file_name(".zip")
    }

    #[test]
    fn features_do_not_change_the_archive_name() {
        // Two variants could legitimately share a feature, so -F must never
        // decide the suffix on its own.
        let plain = variant_name(&variant_ctx("", &[], &[]));
        let with_feature = variant_ctx("[features]\noversea = []\n", &["oversea"], &[]);
        assert_eq!(variant_name(&with_feature), plain);
    }

    #[test]
    fn aar_name_carries_the_same_variants_as_the_archive() {
        // Two flavors write into the same target/<mode>/android/ dir; identical
        // AAR names mean the second build silently overwrites the first.
        let plain = variant_ctx("", &[], &[]);
        assert_eq!(plain.variant_tail("c++_shared"), "");
        assert_eq!(plain.variant_tail("c++_static"), "-STDEMBED");

        let oversea = variant_ctx("", &[], &["oversea"]);
        assert_eq!(oversea.variant_tail("c++_shared"), "-OVERSEA");
        assert_eq!(oversea.variant_tail("c++_static"), "-OVERSEA-STDEMBED");
    }

    #[test]
    fn cli_variant_is_what_names_the_archive() {
        let ctx = variant_ctx("[features]\noversea = []\n", &["oversea"], &["oversea"]);
        assert!(
            variant_name(&ctx).contains("-OVERSEA"),
            "expected -OVERSEA in {}",
            variant_name(&ctx)
        );
    }

    // --- variant dependency overlays ---

    #[test]
    fn variant_features_are_merged_into_cmake_defines() {
        let ctx = variant_ctx(
            "[features]\noversea = []\n\n[variants.oversea]\nfeatures = [\"oversea\"]\n",
            &[],
            &["oversea"],
        );
        assert!(ctx.resolved_features().unwrap().contains("oversea"));
        let defines = ctx.cmake_feature_defines().unwrap();
        assert!(
            defines.contains("CCGO_FEATURE_OVERSEA"),
            "expected CCGO_FEATURE_OVERSEA in defines: {defines}"
        );
        // The same project without --variant does not enable the feature.
        let base = variant_ctx("[features]\noversea = []\n", &[], &[]);
        assert!(!base.resolved_features().unwrap().contains("oversea"));
    }

    #[test]
    fn variant_selection_changes_options_hash() {
        let base = variant_ctx("", &[], &[]);
        let oversea = variant_ctx("", &[], &["oversea"]);
        assert_ne!(
            base.options_hash(),
            oversea.options_hash(),
            "switching --variant must invalidate incremental builds"
        );
    }

    #[test]
    fn deps_dir_points_at_variant_root_and_linkages_read_only_effective_deps() {
        let tmp = tempfile::tempdir().unwrap();
        // Base dep ships artifacts in .ccgo/deps.
        let base_lib = tmp.path().join(".ccgo/deps/base/lib/macos/static");
        std::fs::create_dir_all(&base_lib).unwrap();
        std::fs::write(base_lib.join("libbase.a"), b"x").unwrap();
        // Variant dep ships artifacts in .ccgo/variant-deps/oversea.
        let variant_lib = tmp
            .path()
            .join(".ccgo/variant-deps/oversea/leaf/lib/macos/static");
        std::fs::create_dir_all(&variant_lib).unwrap();
        std::fs::write(variant_lib.join("libleaf.a"), b"x").unwrap();

        let mut ctx = variant_ctx(
            "[[dependencies]]\nname = \"base\"\nversion = \"1.0.0\"\n\n\
             [variants.oversea]\nremove = [\"base\"]\n\n\
             [[variants.oversea.dependencies]]\nname = \"leaf\"\nversion = \"1.0.0\"\n",
            &[],
            &["oversea"],
        );
        ctx.project_root = tmp.path().to_path_buf();
        assert_eq!(
            ctx.deps_dir().unwrap(),
            tmp.path().join(".ccgo/variant-deps/oversea")
        );

        let links = ctx.resolved_dep_linkages("macos", LinkType::Static).unwrap();
        let names: Vec<&str> = links.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["leaf"], "only the effective variant dep is linked");

        // A base ctx (no variant) sees the base dep, not the variant one.
        let mut base_ctx = variant_ctx(
            "[[dependencies]]\nname = \"base\"\nversion = \"1.0.0\"\n",
            &[],
            &[],
        );
        base_ctx.project_root = tmp.path().to_path_buf();
        let links = base_ctx.resolved_dep_linkages("macos", LinkType::Static).unwrap();
        let names: Vec<&str> = links.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["base"]);
    }

    #[test]
    fn dependency_cmake_vars_reflect_effective_roots() {
        let mut ctx = variant_ctx(
            "[[dependencies]]\nname = \"base\"\nversion = \"1.0.0\"\n\n\
             [variants.oversea]\nremove = [\"base\"]\n\n\
             [[variants.oversea.dependencies]]\nname = \"leaf\"\nversion = \"1.0.0\"\n",
            &[],
            &["oversea"],
        );
        ctx.project_root = PathBuf::from("/proj");
        let vars = ctx.dependency_cmake_vars().unwrap();
        assert_eq!(
            vars,
            vec![
                ("CCGO_DEPS_DIR".to_string(), "/proj/.ccgo/variant-deps/oversea".to_string()),
                ("CCGO_VENDOR_DIR".to_string(), "/proj/vendor/.variants/oversea".to_string()),
            ]
        );

        // Base context passes the default roots.
        let mut base = variant_ctx(
            "[[dependencies]]\nname = \"base\"\nversion = \"1.0.0\"\n",
            &[],
            &[],
        );
        base.project_root = PathBuf::from("/proj");
        let vars = base.dependency_cmake_vars().unwrap();
        assert_eq!(
            vars,
            vec![
                ("CCGO_DEPS_DIR".to_string(), "/proj/.ccgo/deps".to_string()),
                ("CCGO_VENDOR_DIR".to_string(), "/proj/vendor".to_string()),
            ]
        );
    }

    // --- tier 6: dep.linkage (dep only) ---

    #[test]
    fn dep_linkage_field_used_when_no_platform_or_build_as() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticEmbedded)
        );
    }

    // --- tier 4: dep.linkage_on_shared / dep.linkage_on_static ---

    #[test]
    fn dep_linkage_on_shared_beats_dep_linkage() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        dep.linkage_on_shared = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticEmbedded)
        );
        // Static consumer still falls back to dep.linkage
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Static),
            Some(Linkage::SharedExternal)
        );
    }

    #[test]
    fn dep_linkage_on_static_beats_dep_linkage() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        dep.linkage_on_static = Some(Linkage::StaticExternal);
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Static),
            Some(Linkage::StaticExternal)
        );
    }

    // --- tier 5 & 3: dep.{platform}.linkage / dep.{platform}.linkage_on_X ---

    #[test]
    fn platform_dep_linkage_beats_bare_dep_linkage() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        dep.android = Some(PlatformLinkageConfig {
            linkage: Some(Linkage::StaticEmbedded),
            linkage_on_shared: None,
            linkage_on_static: None,
        });
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "android", &LinkType::Shared),
            Some(Linkage::StaticEmbedded),
            "android.linkage should win over dep.linkage for android platform"
        );
        // Non-android platform falls back to dep.linkage
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "ios", &LinkType::Shared),
            Some(Linkage::SharedExternal),
        );
    }

    #[test]
    fn platform_dep_build_as_beats_platform_dep_linkage() {
        let mut dep = bare_dep("leaf");
        dep.android = Some(PlatformLinkageConfig {
            linkage: Some(Linkage::SharedExternal),
            linkage_on_shared: Some(Linkage::StaticEmbedded),
            linkage_on_static: None,
        });
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "android", &LinkType::Shared),
            Some(Linkage::StaticEmbedded),
            "android.linkage_on_shared beats android.linkage"
        );
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "android", &LinkType::Static),
            Some(Linkage::SharedExternal),
            "android.linkage used when linkage_on_static is absent"
        );
    }

    // --- tier 10: [build].default_dep_linkage (global default) ---

    #[test]
    fn global_build_default_used_when_nothing_else_set() {
        let dep = bare_dep("leaf");
        let mut config = bare_config();
        config.build = Some(BuildConfig {
            default_dep_linkage: Some(Linkage::StaticExternal),
            ..Default::default()
        });
        let ctx = make_ctx(bare_options(), config);
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticExternal)
        );
    }

    // --- tier 8: [build].dep_linkage_on_shared / dep_linkage_on_static ---

    #[test]
    fn global_build_build_as_beats_global_build_default() {
        let dep = bare_dep("leaf");
        let mut config = bare_config();
        config.build = Some(BuildConfig {
            default_dep_linkage: Some(Linkage::SharedExternal),
            dep_linkage_on_shared: Some(Linkage::StaticEmbedded),
            dep_linkage_on_static: None,
            ..Default::default()
        });
        let ctx = make_ctx(bare_options(), config);
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticEmbedded)
        );
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Static),
            Some(Linkage::SharedExternal)
        );
    }

    // --- CLI overrides beat everything ---

    #[test]
    fn cli_per_dep_override_beats_all_toml() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        dep.android = Some(PlatformLinkageConfig {
            linkage: Some(Linkage::StaticEmbedded),
            linkage_on_shared: Some(Linkage::StaticEmbedded),
            linkage_on_static: Some(Linkage::StaticEmbedded),
        });
        let mut options = bare_options();
        options
            .linkage_overrides
            .insert("leaf".to_string(), Linkage::StaticExternal);
        let ctx = make_ctx(options, bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "android", &LinkType::Shared),
            Some(Linkage::StaticExternal)
        );
    }

    // --- CLI --linkage-on-shared / --linkage-on-static ---

    #[test]
    fn cli_linkage_on_shared_default_beats_toml_dep_linkage_for_shared_consumer() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        let mut options = bare_options();
        options.linkage_on_shared_default = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(options, bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticEmbedded),
            "--linkage-on-shared default should beat dep.linkage for shared consumer"
        );
        // Static consumer unaffected — falls through to dep.linkage
        let ctx2 = make_ctx(
            {
                let mut o = bare_options();
                o.linkage_on_shared_default = Some(Linkage::StaticEmbedded);
                o
            },
            bare_config(),
        );
        assert_eq!(
            ctx2.resolved_linkage_hint(&dep, "linux", &LinkType::Static),
            Some(Linkage::SharedExternal),
        );
    }

    #[test]
    fn cli_linkage_on_shared_per_dep_beats_default() {
        let dep = bare_dep("leaf");
        let mut options = bare_options();
        options.linkage_on_shared_default = Some(Linkage::SharedExternal);
        options
            .linkage_on_shared_overrides
            .insert("leaf".to_string(), Linkage::StaticEmbedded);
        let ctx = make_ctx(options, bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::StaticEmbedded),
            "--linkage-on-shared leaf=X should beat --linkage-on-shared default"
        );
    }

    #[test]
    fn cli_linkage_on_static_default_beats_toml_dep_linkage_for_static_consumer() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::SharedExternal);
        let mut options = bare_options();
        options.linkage_on_static_default = Some(Linkage::StaticExternal);
        let ctx = make_ctx(options, bare_config());
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Static),
            Some(Linkage::StaticExternal)
        );
    }

    #[test]
    fn cli_bare_linkage_still_beats_cli_build_as_linkage() {
        let dep = bare_dep("leaf");
        let mut options = bare_options();
        options.linkage_default = Some(Linkage::SharedExternal);
        options.linkage_on_shared_default = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(options, bare_config());
        // --linkage (bare) sits above --linkage-on-shared in priority
        assert_eq!(
            ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared),
            Some(Linkage::SharedExternal),
        );
    }

    // --- resolved_materialize_hint ---

    #[test]
    fn materialize_hint_returns_hint_when_shared_static_agree() {
        let mut dep = bare_dep("leaf");
        dep.linkage = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(
            ctx.resolved_materialize_hint(&dep, "linux"),
            Some(Linkage::StaticEmbedded)
        );
    }

    #[test]
    fn materialize_hint_returns_none_when_shared_static_differ() {
        let mut dep = bare_dep("leaf");
        dep.linkage_on_shared = Some(Linkage::SharedExternal);
        dep.linkage_on_static = Some(Linkage::StaticEmbedded);
        let ctx = make_ctx(bare_options(), bare_config());
        assert_eq!(ctx.resolved_materialize_hint(&dep, "linux"), None);
    }

    #[test]
    fn profile_release_applied_to_context() {
        use crate::config::CcgoConfig;
        use crate::builder::profile::resolve_profile;

        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.mysanitize]
release = false
"#;
        let config = CcgoConfig::parse(toml).unwrap();
        let resolved = resolve_profile("mysanitize", &config.profile).unwrap();
        assert_eq!(resolved.release, Some(false));
    }

    #[test]
    fn cmake_user_config_includes_profile_flags() {
        use crate::config::CcgoConfig;

        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[build.cmake]
arguments = ["-DGLOBAL=1"]

[profile.foo.cmake]
merge = "extend"
arguments = ["-DPROFILE=1"]
"#;
        let config = CcgoConfig::parse(toml).unwrap();
        let resolved = crate::builder::profile::resolve_profile("foo", &config.profile).unwrap();

        let mut ctx = make_ctx(bare_options(), config);
        ctx.resolved_profile = Some(resolved);

        let cmake_cfg = ctx.cmake_user_config("linux");
        assert!(cmake_cfg.arguments.contains(&"-DGLOBAL=1".to_string()));
        assert!(cmake_cfg.arguments.contains(&"-DPROFILE=1".to_string()));
    }

    #[test]
    fn directory_options_merge_global_profile_platform() {
        let config = crate::config::CcgoConfig::parse(r#"
[package]
name = "fixture"
version = "1.0.0"
[build.cmake]
link_libraries = ["global"]
link_options = ["-Lglobal"]
[[build.cmake.directory_options]]
path = "global"
[profile.base.cmake]
link_libraries = ["base"]
frameworks = ["Foundation"]
[[profile.base.cmake.directory_options]]
path = "base"
[profile.child]
inherits = "base"
[profile.child.cmake]
merge = "extend"
link_libraries = ["child"]
link_options = ["-Lchild"]
[[profile.child.cmake.directory_options]]
path = "child"
recursive = false
[platforms.android.build.cmake]
link_libraries = ["android"]
[[platforms.android.build.cmake.directory_options]]
path = "android"
[profile.child.platforms.android.build.cmake]
link_libraries = ["profile-android"]
[[profile.child.platforms.android.build.cmake.directory_options]]
path = "profile-android"
"#).unwrap();
        let profile = crate::builder::profile::resolve_profile("child", &config.profile).unwrap();
        let mut ctx = make_ctx(bare_options(), config);
        ctx.resolved_profile = Some(profile);
        let config = ctx.cmake_user_config("android");
        assert_eq!(
            config.directory_options.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["global", "base", "child", "android", "profile-android"]
        );
        assert_eq!(
            config.link_libraries,
            ["global", "base", "child", "android", "profile-android"]
        );
        assert_eq!(config.link_options, ["-Lglobal", "-Lchild"]);
        assert_eq!(config.frameworks, ["Foundation"]);
        assert!(config.directory_options[0].recursive);
        assert!(!config.directory_options[2].recursive);
        assert_eq!(ctx.cmake_user_config("linux").directory_options.len(), 3);
    }

    #[test]
    fn cmake_upstream_fields_inherit_and_override_per_platform() {
        let config = crate::config::CcgoConfig::parse(
            r#"
[package]
name = "wrapper"
version = "1.0.0"
[build.cmake]
source_dir = "vendor/upstream"
target = "common"
install_include_dir = "include/vendor"
[platforms.android.build.cmake]
target = "android_lib"
"#,
        )
        .unwrap();
        let ctx = make_ctx(bare_options(), config);
        let android = ctx.cmake_user_config("android");
        assert_eq!(android.target.as_deref(), Some("android_lib"));
        assert_eq!(android.source_dir.as_deref(), Some("vendor/upstream"));
        assert_eq!(
            android.install_include_dir.as_deref(),
            Some("include/vendor")
        );
        assert_eq!(
            ctx.cmake_user_config("macos").target.as_deref(),
            Some("common")
        );
        assert_eq!(
            ctx.include_source_dir(),
            ctx.cmake_build_dir.join("upstream-include")
        );
    }

    #[test]
    fn profile_dep_linkage_default_applied() {
        use crate::builder::profile::ResolvedProfile;

        let config: CcgoConfig = toml::from_str(
            r#"
[package]
name = "mylib"
version = "0.1.0"
"#,
        )
        .unwrap();

        let dep = bare_dep("leafdep");

        let mut profile = ResolvedProfile::default();
        profile.dep_linkage.default = Some(Linkage::StaticEmbedded);

        let mut ctx = make_ctx(bare_options(), config);
        ctx.resolved_profile = Some(profile);

        let hint = ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared);
        assert_eq!(hint, Some(Linkage::StaticEmbedded));
    }

    #[test]
    fn cli_linkage_beats_profile_dep_linkage() {
        use crate::builder::profile::ResolvedProfile;

        let config: CcgoConfig = toml::from_str(
            r#"
[package]
name = "mylib"
version = "0.1.0"
"#,
        )
        .unwrap();

        let dep = bare_dep("leafdep");

        let mut profile = ResolvedProfile::default();
        profile.dep_linkage.default = Some(Linkage::StaticEmbedded);

        let mut options = bare_options();
        options.linkage_default = Some(Linkage::SharedExternal);

        let mut ctx = make_ctx(options, config);
        ctx.resolved_profile = Some(profile);

        let hint = ctx.resolved_linkage_hint(&dep, "linux", &LinkType::Shared);
        assert_eq!(hint, Some(Linkage::SharedExternal));
    }
    #[test]
    fn full_profile_integration() {
        use crate::config::CcgoConfig;
        use crate::builder::profile::resolve_profile;

        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[build.cmake]
arguments = ["-DGLOBAL=1"]

[profile.debug]
release = false

[profile.sanitize]
inherits = "debug"
name = "mylib-asan"
jobs = 2

[profile.sanitize.cmake]
merge = "extend"
arguments = ["-DENABLE_ASAN=ON"]

[profile.sanitize.platforms.android.build.cmake]
merge = "replace"
arguments = ["-DANDROID_SPECIFIC=1"]

[profile.sanitize.dep_linkage]
default = "static-embedded"
"#;
        let config = CcgoConfig::parse(toml).unwrap();
        let rp = resolve_profile("sanitize", &config.profile).unwrap();

        // Inherited from debug
        assert_eq!(rp.release, Some(false));
        // Own fields
        assert_eq!(rp.name.as_deref(), Some("mylib-asan"));
        assert_eq!(rp.jobs, Some(2));
        // cmake extended (profile sanitize extends debug which has no cmake)
        assert_eq!(rp.cmake.arguments, vec!["-DENABLE_ASAN=ON"]);
        // android platform cmake: replaced (no parent android cmake to extend from)
        let android_cmake = rp.platform_cmake.get("android").unwrap();
        assert_eq!(android_cmake.arguments, vec!["-DANDROID_SPECIFIC=1"]);
        // dep_linkage
        assert_eq!(rp.dep_linkage.default, Some(crate::config::Linkage::StaticEmbedded));

        // cmake_user_config() merges all 4 layers for linux (no platform override):
        // [GLOBAL=1] + [ENABLE_ASAN=ON] + [] + []
        let mut ctx = make_ctx(bare_options(), config);
        ctx.resolved_profile = Some(rp);
        let cfg = ctx.cmake_user_config("linux");
        assert_eq!(cfg.arguments, vec!["-DGLOBAL=1", "-DENABLE_ASAN=ON"]);

        // For android: [GLOBAL=1] + [ENABLE_ASAN=ON] + [] + [ANDROID_SPECIFIC=1]
        let cfg_android = ctx.cmake_user_config("android");
        assert_eq!(cfg_android.arguments, vec!["-DGLOBAL=1", "-DENABLE_ASAN=ON", "-DANDROID_SPECIFIC=1"]);
    }

    // --- build path construction ---

    const PATH_TEST_TOML: &str = r#"
[package]
name = "mylib"
version = "0.1.0"
"#;

    #[test]
    fn build_context_default_dir_no_profile() {
        let config: CcgoConfig = CcgoConfig::parse(PATH_TEST_TOML).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: true,
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.ccgo_build_root, PathBuf::from("/proj/ccgo_build"));
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/ccgo_build/release/android"));
    }

    #[test]
    fn build_context_with_profile_uses_sanitized_subdir() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.my-profile]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: true,
            profile_name: Some("my-profile".to_string()),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.ccgo_build_root, PathBuf::from("/proj/ccgo_build"));
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/ccgo_build/release-my-profile/android"));
    }

    #[test]
    fn build_context_respects_custom_build_dir() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[build]
build_dir = "my_build"
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: true,
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.ccgo_build_root, PathBuf::from("/proj/my_build"));
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/my_build/release/android"));
    }

    #[test]
    fn build_context_custom_dir_and_profile_combined() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[build]
build_dir = "my_build"

[profile.staging]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            profile_name: Some("staging".to_string()),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.ccgo_build_root, PathBuf::from("/proj/my_build"));
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/my_build/debug-staging/android"));
    }

    // --- sanitizer path construction ---

    #[test]
    fn asan_flag_produces_debug_asan_subdir() {
        let config: CcgoConfig = CcgoConfig::parse(PATH_TEST_TOML).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/ccgo_build/debug-asan/android"));
    }

    #[test]
    fn tsan_flag_produces_debug_tsan_subdir() {
        let config: CcgoConfig = CcgoConfig::parse(PATH_TEST_TOML).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Thread),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(ctx.cmake_build_dir, PathBuf::from("/proj/ccgo_build/debug-tsan/android"));
    }

    #[test]
    fn asan_injects_builtin_cmake_flags() {
        let config: CcgoConfig = CcgoConfig::parse(PATH_TEST_TOML).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        assert!(cmake_cfg.c_flags.iter().any(|f| f.contains("-fsanitize=address")));
        assert!(cmake_cfg.cpp_flags.iter().any(|f| f.contains("-fsanitize=address")));
        assert!(cmake_cfg.arguments.iter().any(|a| a.contains("EXE_LINKER_FLAGS")));
    }

    #[test]
    fn asan_user_profile_overrides_builtin() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.asan]
[profile.asan.cmake]
c_flags = ["-fsanitize=address", "-DCUSTOM=1"]
cpp_flags = ["-fsanitize=address", "-DCUSTOM=1"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        assert!(cmake_cfg.c_flags.contains(&"-DCUSTOM=1".to_string()), "user profile should be used");
    }

    // --- apply_profile_scalars: user-defined [profile.asan] scalar interaction ---
    //
    // These tests verify that when --asan is combined with a user-defined
    // [profile.asan] in CCGO.toml, the cmake flags from the user profile are
    // applied (not the built-in ones). The scalar fields (release, link_type, etc.)
    // are exercised via apply_profile_scalars() which is tested separately in
    // the commands layer; here we confirm cmake_user_config reflects the user profile.

    #[test]
    fn asan_user_profile_cmake_flags_fully_replace_builtin() {
        // User-defined [profile.asan] cmake.c_flags replaces the built-in flags entirely
        // (resolve_profile uses Replace merge strategy by default).
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.asan.cmake]
c_flags   = ["-fsanitize=address", "-DUSER_FLAG=1"]
cpp_flags = ["-fsanitize=address", "-DUSER_FLAG=1"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        // User's flag is present
        assert!(cmake_cfg.c_flags.contains(&"-DUSER_FLAG=1".to_string()));
        // Built-in linker args are NOT injected (user profile has no arguments → empty)
        assert!(
            cmake_cfg.arguments.is_empty(),
            "user profile should replace built-in linker args; got {:?}",
            cmake_cfg.arguments
        );
    }

    #[test]
    fn builtin_asan_linker_args_absent_when_user_profile_defines_asan() {
        // When user has [profile.asan] but no cmake.arguments, the built-in
        // -DCMAKE_EXE_LINKER_FLAGS arg should NOT bleed through.
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.asan]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        // Empty user profile → all cmake fields empty, no built-in injection
        assert!(cmake_cfg.c_flags.is_empty());
        assert!(cmake_cfg.arguments.is_empty());
    }

    // --- three-axis composition: profile + sanitizer + mode ---

    #[test]
    fn profile_and_asan_compose_path() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.ci]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            profile_name: Some("ci".to_string()),
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(
            ctx.cmake_build_dir,
            PathBuf::from("/proj/ccgo_build/debug-ci-asan/android")
        );
    }

    #[test]
    fn release_profile_and_tsan_compose_path() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.ci]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: true,
            profile_name: Some("ci".to_string()),
            sanitizer: Some(sanitizer::SanitizerKind::Thread),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        assert_eq!(
            ctx.cmake_build_dir,
            PathBuf::from("/proj/ccgo_build/release-ci-tsan/android")
        );
    }

    #[test]
    fn profile_cmake_flags_extended_by_builtin_asan() {
        // --profile ci --asan: ci cmake flags + built-in asan flags merged
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.ci.cmake]
merge = "extend"
c_flags = ["-DCI=1"]
cpp_flags = ["-DCI=1"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            profile_name: Some("ci".to_string()),
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        // ci profile flag present
        assert!(cmake_cfg.c_flags.contains(&"-DCI=1".to_string()), "ci flag missing");
        // asan built-in flags extended on top
        assert!(
            cmake_cfg.c_flags.iter().any(|f| f.contains("-fsanitize=address")),
            "asan c_flags missing"
        );
        assert!(
            cmake_cfg.arguments.iter().any(|a| a.contains("EXE_LINKER_FLAGS")),
            "asan linker args missing"
        );
    }

    #[test]
    fn profile_cmake_flags_extended_by_user_asan_profile() {
        // --profile ci --asan, user has [profile.asan]: ci flags + user asan flags merged
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.ci.cmake]
merge = "extend"
c_flags = ["-DCI=1"]

[profile.asan.cmake]
merge = "extend"
c_flags = ["-fsanitize=address", "-DASAN_CUSTOM=1"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).unwrap();
        let options = BuildOptions {
            target: BuildTarget::Android,
            release: false,
            profile_name: Some("ci".to_string()),
            sanitizer: Some(sanitizer::SanitizerKind::Address),
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(PathBuf::from("/proj"), config, options);
        let cmake_cfg = ctx.cmake_user_config("android");
        assert!(cmake_cfg.c_flags.contains(&"-DCI=1".to_string()), "ci flag missing");
        assert!(cmake_cfg.c_flags.contains(&"-DASAN_CUSTOM=1".to_string()), "user asan flag missing");
    }
}
