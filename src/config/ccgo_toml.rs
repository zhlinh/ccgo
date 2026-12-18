//! CCGO.toml configuration parsing
//!
//! These structs are parsed from TOML and will be used for native Rust implementation.
//!
//! # Workspace Support
//!
//! CCGO supports workspaces for managing multiple related packages. A workspace is defined
//! by a root CCGO.toml that contains a `[workspace]` section.
//!
//! ## Workspace Configuration Example
//!
//! ```toml
//! [workspace]
//! members = ["core", "utils", "examples/*"]
//! resolver = "2"
//!
//! [workspace.dependencies]
//! fmt = { version = "^10.0", git = "https://github.com/fmtlib/fmt.git" }
//! spdlog = { version = "^1.12" }
//! ```
//!
//! Member packages can inherit workspace dependencies:
//!
//! ```toml
//! [package]
//! name = "my-core"
//! version = "1.0.0"
//!
//! [[dependencies]]
//! name = "fmt"
//! workspace = true
//! ```

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use super::variants::VariantConfig;

/// Root configuration from CCGO.toml
///
/// This can be either a package configuration (with [package] section)
/// or a workspace configuration (with [workspace] section), or both.
///
/// # Simplified Dependencies Syntax
///
/// CCGO supports both array-style and table-style dependency declarations:
///
/// ```toml
/// # Array style (traditional)
/// [[dependencies]]
/// name = "fmt"
/// version = "^10.1"
/// git = "https://github.com/fmtlib/fmt.git"
///
/// # Table style (simplified, requires registry)
/// [dependencies]
/// fmt = "^10.1"
/// spdlog = { version = "1.12.0", features = ["header_only"] }
/// internal-lib = { version = "^2.0", registry = "company" }
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct CcgoConfig {
    /// Package metadata (supports both [package] and [project] sections)
    /// Optional when this is a workspace-only configuration
    #[serde(alias = "project")]
    pub package: Option<PackageConfig>,

    /// Workspace configuration
    pub workspace: Option<WorkspaceConfig>,

    /// Project dependencies (array style: [[dependencies]])
    #[serde(default)]
    pub dependencies: Vec<DependencyConfig>,

    /// Simplified dependencies (table style: [dependencies])
    /// These will be merged with array-style dependencies after parsing
    #[serde(default, rename = "deps")]
    pub simplified_deps: SimplifiedDependencies,

    /// Package registries configuration
    ///
    /// ```toml
    /// [registries]
    /// company = "https://github.com/company/ccgo-index.git"
    /// private = "git@gitlab.internal:packages/ccgo-index.git"
    /// ```
    #[serde(default)]
    pub registries: RegistriesConfig,

    /// Raw `[publish.*]` configuration. Kept as a TOML value because publish
    /// targets have target-specific schemas; consumers merge selected
    /// `[variants.<name>.publish]` overrides over this table.
    #[serde(default)]
    pub publish: Option<toml::Value>,

    /// Features configuration
    #[serde(default)]
    pub features: FeaturesConfig,

    /// Variant dependency overlays (`[variants.<name>]`), keyed by variant name.
    ///
    /// Each overlay can add/remove dependencies and replace same-named base
    /// dependencies with a different version/source/linkage. Selected via
    /// `--variant <name>`. Names must match `[A-Za-z0-9_-]+`.
    #[serde(default)]
    pub variants: BTreeMap<String, VariantConfig>,

    /// Build configuration
    pub build: Option<BuildConfig>,

    /// Platform-specific configurations
    pub platforms: Option<PlatformConfigs>,

    /// Top-level `[android]` section — the one `ccgo` generates. Only the fields
    /// the Rust side needs are declared; the gradle plugin reads the rest
    /// (ndk_version, compile_sdk, ...). Not to be confused with
    /// `[platforms.android]`, which carries dependency linkage.
    #[serde(default)]
    pub android: Option<AndroidSection>,

    /// Top-level `[ohos]` section. Same split as `android` above.
    #[serde(default)]
    pub ohos: Option<OhosSection>,

    /// Top-level `[kmp]` section.
    #[serde(default)]
    pub kmp: Option<KmpSection>,

    /// Binary targets
    #[serde(default, rename = "bin")]
    pub bins: Vec<BinConfig>,

    /// Application projects built with their own toolchain.
    #[serde(default, rename = "app", alias = "example")]
    pub apps: Vec<AppConfig>,

    /// Dependency patches configuration
    /// Allows overriding dependency sources for specific crates
    #[serde(default)]
    pub patch: PatchConfig,

    /// Include directory configuration for SDK packaging
    pub include: Option<IncludeConfig>,

    /// Named build profiles (`[profile.<name>]`).
    #[serde(default)]
    pub profile: HashMap<String, ProfileConfig>,
}

/// Include directory configuration for SDK packaging.
///
/// ```toml
/// [include]
/// src = "dist/include"   # path relative to project root; defaults to "include"
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct IncludeConfig {
    /// Source directory for include headers (relative to project root).
    /// Defaults to `"include"` when not specified.
    pub src: Option<String>,
}

/// Patch configuration from [patch] section
///
/// Allows overriding dependency sources for specific packages.
/// Similar to Cargo's [patch] feature for dependency override.
///
/// # Example
///
/// ```toml
/// Registries configuration from [registries] section
///
/// Allows configuring custom package registries (Git-based index repositories).
///
/// # Example
///
/// ```toml
/// [registries]
/// company = "https://github.com/company/ccgo-index.git"
/// private = "git@gitlab.internal:packages/ccgo-index.git"
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RegistriesConfig {
    /// Registry definitions (name -> URL)
    #[serde(flatten)]
    pub registries: HashMap<String, String>,
}

impl RegistriesConfig {
    /// Check if any registries are configured
    pub fn is_empty(&self) -> bool {
        self.registries.is_empty()
    }

    /// Get a registry URL by name
    pub fn get(&self, name: &str) -> Option<&String> {
        self.registries.get(name)
    }

    /// Iterate over all registries
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.registries.iter()
    }
}

/// Simplified dependencies from [dependencies] table
///
/// Supports shorthand notation for registry-based dependencies:
///
/// ```toml
/// [dependencies]
/// fmt = "^10.1"                          # version only
/// spdlog = { version = "1.12.0" }        # explicit version
/// json = { version = "^3.11", features = ["ordered"] }
/// internal = { version = "^2.0", registry = "company" }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SimplifiedDependencies {
    /// Dependencies in table format
    #[serde(flatten)]
    pub deps: HashMap<String, SimplifiedDep>,
}

/// A simplified dependency specification
///
/// Can be either a version string or a table with version and options.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum SimplifiedDep {
    /// Just a version string: `fmt = "^10.1"`
    Version(String),

    /// Full specification with options
    Full(SimplifiedDepSpec),
}

/// Full simplified dependency specification
#[derive(Debug, Clone, Deserialize)]
pub struct SimplifiedDepSpec {
    /// Version requirement
    pub version: String,

    /// Registry name (defaults to "ccgo-index")
    pub registry: Option<String>,

    /// Features to enable
    #[serde(default)]
    pub features: Vec<String>,

    /// Whether to disable default features
    #[serde(default)]
    pub default_features: Option<bool>,

    /// Whether this dependency is optional
    #[serde(default)]
    pub optional: bool,
}

impl SimplifiedDep {
    /// Get the version requirement
    pub fn version(&self) -> &str {
        match self {
            SimplifiedDep::Version(v) => v,
            SimplifiedDep::Full(spec) => &spec.version,
        }
    }

    /// Get the registry name (None means default)
    pub fn registry(&self) -> Option<&str> {
        match self {
            SimplifiedDep::Version(_) => None,
            SimplifiedDep::Full(spec) => spec.registry.as_deref(),
        }
    }

    /// Get features to enable
    pub fn features(&self) -> &[String] {
        match self {
            SimplifiedDep::Version(_) => &[],
            SimplifiedDep::Full(spec) => &spec.features,
        }
    }

    /// Check if optional
    pub fn is_optional(&self) -> bool {
        match self {
            SimplifiedDep::Version(_) => false,
            SimplifiedDep::Full(spec) => spec.optional,
        }
    }

    /// Convert to DependencyConfig (requires package resolution)
    pub fn to_dependency_config(&self, name: &str) -> DependencyConfig {
        DependencyConfig {
            name: name.to_string(),
            version: self.version().to_string(),
            git: None,
            branch: None,
            path: None,
            zip: None,
            optional: self.is_optional(),
            features: self.features().to_vec(),
            default_features: match self {
                SimplifiedDep::Version(_) => None,
                SimplifiedDep::Full(spec) => spec.default_features,
            },
            workspace: false,
            registry: match self {
                SimplifiedDep::Version(_) => None,
                SimplifiedDep::Full(spec) => spec.registry.clone(),
            },
            linkage: None,
            linkage_on_shared: None,
            linkage_on_static: None,
            android: None,
            ios: None,
            macos: None,
            ohos: None,
            linux: None,
            windows: None,
        }
    }
}

impl SimplifiedDependencies {
    /// Check if there are any simplified dependencies
    pub fn is_empty(&self) -> bool {
        self.deps.is_empty()
    }

    /// Convert all simplified dependencies to DependencyConfig
    pub fn to_dependency_configs(&self) -> Vec<DependencyConfig> {
        self.deps
            .iter()
            .map(|(name, dep)| dep.to_dependency_config(name))
            .collect()
    }
}

/// [patch.crates-io]
/// fmt = { git = "https://github.com/myorg/fmt.git", branch = "custom-fix" }
///
/// [patch."https://github.com/spdlog/spdlog"]
/// spdlog = { path = "../spdlog-local" }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchConfig {
    /// Patches for registry dependencies (future: when we have package registry)
    #[serde(default, rename = "crates-io")]
    pub crates_io: HashMap<String, PatchDependency>,

    /// Patches for git repositories (keyed by repository URL)
    #[serde(flatten)]
    pub sources: HashMap<String, HashMap<String, PatchDependency>>,
}

/// A patched dependency specification
#[derive(Debug, Clone, Deserialize)]
pub struct PatchDependency {
    /// Git repository URL (alternative source)
    pub git: Option<String>,

    /// Git branch name
    pub branch: Option<String>,

    /// Git tag
    pub tag: Option<String>,

    /// Git revision (commit hash)
    pub rev: Option<String>,

    /// Local path (alternative source)
    pub path: Option<String>,

    /// Version requirement (for verification)
    #[serde(default)]
    pub version: String,
}

impl PatchConfig {
    /// Find a patch for a specific dependency
    ///
    /// Returns the patch specification if a patch is defined for this dependency,
    /// considering both registry patches and source-specific patches.
    pub fn find_patch(&self, dep_name: &str, dep_source: Option<&str>) -> Option<&PatchDependency> {
        // First check source-specific patches if a source is provided
        if let Some(source) = dep_source {
            // Check if we have patches for this specific source
            if let Some(source_patches) = self.sources.get(source) {
                if let Some(patch) = source_patches.get(dep_name) {
                    return Some(patch);
                }
            }
        }

        // Fall back to registry patches (crates-io)
        self.crates_io.get(dep_name)
    }

    /// Check if any patches are defined
    pub fn has_patches(&self) -> bool {
        !self.crates_io.is_empty() || !self.sources.is_empty()
    }

    /// Get all patched dependency names
    pub fn patched_dependencies(&self) -> Vec<&str> {
        let mut deps = Vec::new();

        // Collect from crates-io
        deps.extend(self.crates_io.keys().map(|s| s.as_str()));

        // Collect from source-specific patches
        for source_patches in self.sources.values() {
            deps.extend(source_patches.keys().map(|s| s.as_str()));
        }

        deps.sort();
        deps.dedup();
        deps
    }
}

/// Workspace configuration from [workspace] section
///
/// Workspaces allow managing multiple related packages together with shared
/// dependencies and unified builds.
#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceConfig {
    /// Workspace member paths (relative to workspace root)
    ///
    /// Supports glob patterns like "examples/*" or "crates/**"
    #[serde(default)]
    pub members: Vec<String>,

    /// Paths to exclude from workspace membership
    ///
    /// Useful when using glob patterns in members
    #[serde(default)]
    pub exclude: Vec<String>,

    /// Dependency resolver version
    ///
    /// - "1": Legacy resolver (default)
    /// - "2": New resolver with better feature unification
    #[serde(default = "default_resolver")]
    pub resolver: String,

    /// Shared dependencies that workspace members can inherit
    #[serde(default)]
    pub dependencies: Vec<WorkspaceDependency>,

    /// Default members for workspace commands
    ///
    /// If not specified, all members are used
    #[serde(default)]
    pub default_members: Vec<String>,
}

fn default_resolver() -> String {
    "1".to_string()
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            exclude: Vec::new(),
            resolver: default_resolver(),
            dependencies: Vec::new(),
            default_members: Vec::new(),
        }
    }
}

/// Workspace-level dependency definition
///
/// These dependencies can be inherited by workspace members using `workspace = true`
#[derive(Debug, Clone, Deserialize)]
pub struct WorkspaceDependency {
    /// Dependency name
    pub name: String,

    /// Version requirement
    pub version: String,

    /// Git repository URL
    pub git: Option<String>,

    /// Git branch name
    pub branch: Option<String>,

    /// Git tag
    pub tag: Option<String>,

    /// Git revision (commit hash)
    pub rev: Option<String>,

    /// Local path (for development)
    pub path: Option<String>,

    /// ZIP archive URL or local path (for prebuilt SDK deps)
    pub zip: Option<String>,

    /// Features to enable for this dependency
    #[serde(default)]
    pub features: Vec<String>,

    /// Whether to disable default features for this dependency
    #[serde(default)]
    pub default_features: Option<bool>,
}

impl WorkspaceDependency {
    /// Convert to a regular DependencyConfig
    pub fn to_dependency_config(&self) -> DependencyConfig {
        DependencyConfig {
            name: self.name.clone(),
            version: self.version.clone(),
            git: self.git.clone(),
            branch: self.branch.clone(),
            path: self.path.clone(),
            zip: self.zip.clone(),
            optional: false,
            features: self.features.clone(),
            default_features: self.default_features,
            workspace: false,
            registry: None,
            linkage: None,
            linkage_on_shared: None,
            linkage_on_static: None,
            android: None,
            ios: None,
            macos: None,
            ohos: None,
            linux: None,
            windows: None,
        }
    }
}

/// Package metadata from [package] section
#[derive(Debug, Clone, Deserialize)]
pub struct PackageConfig {
    /// Project name (must be valid C++ identifier)
    pub name: String,

    /// Semver version string
    pub version: String,

    /// Project description
    pub description: Option<String>,

    /// Author list
    pub authors: Option<Vec<String>>,

    /// SPDX license identifier
    pub license: Option<String>,

    /// Git repository URL
    pub repository: Option<String>,
}

/// Binary target configuration from [[bin]] section
///
/// Defines an executable binary target that can be built and run.
///
/// # Example
///
/// ```toml
/// [[bin]]
/// name = "my-cli"
/// path = "src/bin/cli.cpp"
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct BinConfig {
    /// Binary target name (used for executable name)
    pub name: String,

    /// Path to the main source file (relative to project root)
    pub path: String,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AppFramework {
    Cpp,
    Cmake,
    Flutter,
    Tauri,
}

/// Application configuration from [[app]]. Paths are relative to the project root.
#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub name: String,
    /// Defaults to app/<name> or app/<name>.cpp/.cc/.cxx.
    pub path: Option<std::path::PathBuf>,
    /// Inferred from the application manifest when omitted.
    pub framework: Option<AppFramework>,
    /// Optional CMake target to build.
    pub target: Option<String>,
    /// CMake executable path, relative to its build directory.
    pub executable: Option<std::path::PathBuf>,
    /// Flutter build platform (defaults to the host desktop platform).
    pub platform: Option<String>,
    /// Flutter run device (desktop defaults to platform; mobile uses Flutter selection).
    pub device: Option<String>,
    /// CMake configure arguments, or Flutter/Tauri build arguments.
    #[serde(default)]
    pub build_args: Vec<String>,
    /// Native executable arguments, or Flutter/Tauri run arguments.
    #[serde(default)]
    pub run_args: Vec<String>,
}

/// Per-platform linkage overrides inside a `[[dependencies]]` entry.
///
/// All three fields are optional. Unset fields fall through to the
/// corresponding non-platform-specific field on `DependencyConfig`.
///
/// ```toml
/// [[dependencies]]
/// name = "stdcomm"
/// linkage = "shared-external"          # any platform fallback
/// android.linkage = "shared-external"  # android-only override
/// android.linkage_on_shared = "static-embedded"
/// android.linkage_on_static = "static-external"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct PlatformLinkageConfig {
    pub linkage: Option<Linkage>,
    pub linkage_on_shared: Option<Linkage>,
    pub linkage_on_static: Option<Linkage>,
}

/// Per-dependency linkage strategy.
///
/// Encodes two orthogonal facets in one symbol:
/// 1. **Form** — what kind of artifact the dep ultimately becomes in the
///    consumer's link line (`shared` = `.so`/`.dylib`/`.dll`,
///    `static` = `.a`/`.lib`).
/// 2. **Relationship** — `external` keeps the dep as its own file (consumer
///    references it via `DT_NEEDED` / dependent-lib record); `embedded`
///    archives the dep's object code into the consumer's binary.
///
/// `shared-embedded` is intentionally absent: a shared library cannot be
/// archived into another shared library at link time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Linkage {
    /// Dep stays as a separate `.so`/`.dylib`/`.dll`; consumer records a
    /// dependency on it (DT_NEEDED on ELF). Default for shared consumers
    /// when the dep can produce a shared artifact.
    SharedExternal,
    /// Dep's `.a` is archived into the consumer's binary. The consumer
    /// becomes self-contained but bigger; multiple consumers with the same
    /// dep all carry their own copy of its code and globals.
    StaticEmbedded,
    /// Dep stays as a separate `.a`; consumer (also `.a`) just records the
    /// dependency, leaving symbol resolution to the final executable's
    /// linker. The "thin chain" model.
    StaticExternal,
}

impl std::fmt::Display for Linkage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Linkage::SharedExternal => "shared-external",
            Linkage::StaticEmbedded => "static-embedded",
            Linkage::StaticExternal => "static-external",
        };
        f.write_str(s)
    }
}

impl TryFrom<String> for Linkage {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        match s.as_str() {
            "shared-external" => Ok(Linkage::SharedExternal),
            "static-embedded" => Ok(Linkage::StaticEmbedded),
            "static-external" => Ok(Linkage::StaticExternal),
            "shared-embedded" => Err("linkage = \"shared-embedded\" is invalid: a .so cannot be \
                 archived into another .so. Use shared-external (DT_NEEDED) \
                 or static-embedded (merge dep's .a into consumer)."
                .to_string()),
            other => Err(format!(
                "linkage = \"{other}\" is not recognized. Valid values: \
                 shared-external, static-embedded, static-external."
            )),
        }
    }
}

/// Dependency configuration from [[dependencies]] array
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct DependencyConfig {
    /// Dependency name
    pub name: String,

    /// Version requirement (supports semver ranges like ^1.0, ~1.2.3, >=1.0,<2.0)
    /// Can be empty if `workspace = true` (inherited from workspace)
    #[serde(default)]
    pub version: String,

    /// Git repository URL
    pub git: Option<String>,

    /// Git branch name
    pub branch: Option<String>,

    /// Local path (for development)
    pub path: Option<String>,

    /// ZIP archive URL or local path (for prebuilt SDK deps)
    /// Supports https:// URLs and relative/absolute local paths.
    /// Example: "https://cdn.example.com/foundrycomm_CCGO_PACKAGE-1.0.0.zip"
    pub zip: Option<String>,

    /// Per-dependency override for how this dep is linked into the consumer.
    /// When `None`, falls back to `[build].default_dep_linkage`, then to a
    /// platform-default chosen from the dep's available artifacts.
    pub linkage: Option<Linkage>,

    /// Override when the consumer itself is building as a **shared** library.
    /// Takes priority over `linkage` for shared consumers.
    pub linkage_on_shared: Option<Linkage>,

    /// Override when the consumer itself is building as a **static** library.
    /// Takes priority over `linkage` for static consumers.
    pub linkage_on_static: Option<Linkage>,

    /// Android-specific linkage overrides (fields: `linkage`, `linkage_on_shared`, `linkage_on_static`).
    #[serde(default)]
    pub android: Option<PlatformLinkageConfig>,

    /// iOS-specific linkage overrides.
    #[serde(default)]
    pub ios: Option<PlatformLinkageConfig>,

    /// macOS-specific linkage overrides.
    #[serde(default)]
    pub macos: Option<PlatformLinkageConfig>,

    /// OpenHarmony-specific linkage overrides.
    #[serde(default)]
    pub ohos: Option<PlatformLinkageConfig>,

    /// Linux-specific linkage overrides.
    #[serde(default)]
    pub linux: Option<PlatformLinkageConfig>,

    /// Windows-specific linkage overrides.
    #[serde(default)]
    pub windows: Option<PlatformLinkageConfig>,

    /// Whether this dependency is optional (only included when a feature enables it)
    #[serde(default)]
    pub optional: bool,

    /// Features to enable for this dependency
    #[serde(default)]
    pub features: Vec<String>,

    /// Whether to disable default features for this dependency
    #[serde(default)]
    pub default_features: Option<bool>,

    /// Whether to inherit this dependency from workspace
    ///
    /// When true, the dependency configuration is inherited from
    /// [workspace.dependencies] in the workspace root CCGO.toml.
    /// Additional features can be specified that will be merged
    /// with the workspace dependency's features.
    #[serde(default)]
    pub workspace: bool,

    /// Registry name (for packages from a specific registry)
    ///
    /// When specified, the package will be resolved from the named registry
    /// instead of the default registry. Registry must be configured in
    /// [registries] section.
    #[serde(default)]
    pub registry: Option<String>,
}

impl DependencyConfig {
    /// Return the platform-specific linkage overrides for `platform`, or `None`
    /// if no per-platform block was configured for that platform.
    pub fn platform_config(&self, platform: &str) -> Option<&PlatformLinkageConfig> {
        match platform {
            "android" => self.android.as_ref(),
            "ios" => self.ios.as_ref(),
            "macos" => self.macos.as_ref(),
            "ohos" => self.ohos.as_ref(),
            "linux" => self.linux.as_ref(),
            "windows" => self.windows.as_ref(),
            _ => None,
        }
    }

    /// Merge with a workspace dependency, inheriting missing fields
    pub fn merge_with_workspace(&mut self, ws_dep: &WorkspaceDependency) {
        // Only merge if workspace inheritance is enabled
        if !self.workspace {
            return;
        }

        // Inherit version if not specified
        if self.version.is_empty() {
            self.version = ws_dep.version.clone();
        }

        // Inherit git if not specified
        if self.git.is_none() {
            self.git = ws_dep.git.clone();
        }

        // Inherit branch if not specified
        if self.branch.is_none() {
            self.branch = ws_dep.branch.clone();
        }

        // Inherit path if not specified
        if self.path.is_none() {
            self.path = ws_dep.path.clone();
        }

        // Merge features (local features are added to workspace features)
        let mut merged_features = ws_dep.features.clone();
        for feat in &self.features {
            if !merged_features.contains(feat) {
                merged_features.push(feat.clone());
            }
        }
        self.features = merged_features;

        // Use workspace default_features if not explicitly set
        if self.default_features.is_none() {
            self.default_features = ws_dep.default_features;
        }
    }
}

/// Features configuration from [features] section
///
/// Features allow conditional compilation and optional dependencies.
/// Similar to Cargo's features system.
///
/// # Example
///
/// ```toml
/// [features]
/// default = ["std"]
/// std = []
/// networking = ["http-client"]
/// advanced = ["networking", "async"]
/// full = ["networking", "advanced", "logging"]
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FeaturesConfig {
    /// Default features enabled when none are specified
    #[serde(default)]
    pub default: Vec<String>,

    /// Feature definitions - maps feature name to its dependencies
    /// The dependencies can be:
    /// - Other feature names (e.g., "networking")
    /// - Optional dependency names (e.g., "http-client")
    /// - Dependency feature syntax (e.g., "dep-name/feature-name")
    #[serde(flatten)]
    pub features: HashMap<String, Vec<String>>,
}

impl FeaturesConfig {
    /// Check if a feature is defined
    pub fn has_feature(&self, name: &str) -> bool {
        name == "default" || self.features.contains_key(name)
    }

    /// Get all feature names (excluding "default")
    pub fn feature_names(&self) -> Vec<&str> {
        self.features.keys().map(|s| s.as_str()).collect()
    }

    /// Resolve a feature and all its transitive dependencies
    pub fn resolve_feature(&self, name: &str, resolved: &mut HashSet<String>) -> Result<()> {
        // Avoid infinite loops from circular dependencies
        if resolved.contains(name) {
            return Ok(());
        }

        if name == "default" {
            // Resolve all default features
            for default_feature in &self.default {
                self.resolve_feature(default_feature, resolved)?;
            }
            return Ok(());
        }

        // Add this feature to resolved set
        resolved.insert(name.to_string());

        // Get dependencies of this feature
        if let Some(deps) = self.features.get(name) {
            for dep in deps {
                // Check if this is a dependency/feature syntax (e.g., "dep-name/feature")
                if dep.contains('/') {
                    // This is a dependency feature, add as-is for later processing
                    resolved.insert(dep.clone());
                } else if self.has_feature(dep) {
                    // This is another feature, resolve recursively
                    self.resolve_feature(dep, resolved)?;
                } else {
                    // This is likely an optional dependency name
                    resolved.insert(dep.clone());
                }
            }
        }

        Ok(())
    }

    /// Resolve multiple features and return the full set of enabled features
    pub fn resolve_features(
        &self,
        requested: &[String],
        use_defaults: bool,
    ) -> Result<HashSet<String>> {
        let mut resolved = HashSet::new();

        // Include default features if requested
        if use_defaults {
            self.resolve_feature("default", &mut resolved)?;
        }

        // Resolve each requested feature
        for feature in requested {
            if !self.has_feature(feature) && !feature.contains('/') {
                bail!(
                    "Unknown feature: '{}'. Available features: {:?}",
                    feature,
                    self.feature_names()
                );
            }
            self.resolve_feature(feature, &mut resolved)?;
        }

        Ok(resolved)
    }

    /// Get optional dependencies enabled by a set of resolved features
    pub fn get_enabled_optional_deps<'a>(
        &self,
        resolved_features: &HashSet<String>,
        dependencies: &'a [DependencyConfig],
    ) -> Vec<&'a DependencyConfig> {
        dependencies
            .iter()
            .filter(|dep| {
                if !dep.optional {
                    return true; // Non-optional deps are always included
                }
                // Check if this optional dep is enabled by any feature
                resolved_features.contains(&dep.name)
            })
            .collect()
    }
}

/// Return an error if `value` is `static-external`, which is never valid for a
/// shared consumer. `field` is used only in the error message.
fn reject_static_external_for_shared(
    value: Option<Linkage>,
    field: &str,
) -> Result<()> {
    if value == Some(Linkage::StaticExternal) {
        bail!(
            "`{field}` cannot be \"static-external\": a shared consumer cannot have \
             unresolved external static references. Use \"shared-external\" or \
             \"static-embedded\" instead."
        );
    }
    Ok(())
}

impl DependencyConfig {
    /// Validate the dependency configuration
    pub fn validate(&self) -> Result<()> {
        // Validate version requirement syntax
        crate::version::VersionReq::parse(&self.version).with_context(|| {
            format!(
                "Invalid version requirement '{}' for dependency '{}'",
                self.version, self.name
            )
        })?;

        // linkage_on_shared fields must not be static-external (invalid for shared consumers)
        let dep = &self.name;
        reject_static_external_for_shared(
            self.linkage_on_shared,
            &format!("[[dependencies]].linkage_on_shared (dep '{dep}')"),
        )?;
        for (plat, cfg) in [
            ("android", &self.android),
            ("ios", &self.ios),
            ("macos", &self.macos),
            ("ohos", &self.ohos),
            ("linux", &self.linux),
            ("windows", &self.windows),
        ] {
            if let Some(cfg) = cfg {
                reject_static_external_for_shared(
                    cfg.linkage_on_shared,
                    &format!("[[dependencies]].{plat}.linkage_on_shared (dep '{dep}')"),
                )?;
            }
        }

        Ok(())
    }
}

/// Build configuration from [build] section
/// Kotlin Multiplatform configuration
///
/// ```toml
/// [kmp]
/// # Which KMP targets this project ships. Omit for every target the build
/// # host can produce (the historical behaviour).
/// targets = ["android"]
/// ```
///
/// Names are target groups, not Kotlin target names: `android`, `desktop`,
/// `ios` (device + both simulators), `macos`, `linux`. They must match the
/// targets declared in the project's `kmp/build.gradle.kts`.
///
/// There is deliberately no `ohos`: Kotlin/Native has no HarmonyOS target.
/// OHOS ships through `ccgo build ohos` (HAR/NAPI), a separate pipeline.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct KmpSection {
    /// Target groups to build. Empty means "whatever the host supports".
    #[serde(default)]
    pub targets: Vec<String>,
    /// Prebuilt C/C++ SDK ZIPs, keyed by platform; paths are relative to CCGO.toml.
    #[serde(default)]
    pub native_sdks: std::collections::BTreeMap<String, std::path::PathBuf>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BuildConfig {
    /// Native build backend; existing projects default to CMake.
    #[serde(default)]
    pub backend: BuildBackend,

    pub bazel: Option<BazelConfig>,

    /// Enable parallel builds
    #[serde(default)]
    pub parallel: bool,

    /// Number of parallel jobs
    pub jobs: Option<usize>,

    /// Symbol visibility (false = hidden, true = default)
    #[serde(default)]
    pub symbol_visibility: bool,

    /// Submodule internal dependencies for shared library linking
    /// Format: { "api" = ["base"], "feature" = ["base", "core"] }
    /// This maps to CCGO_CONFIG_DEPS_MAP CMake variable
    #[serde(default)]
    pub submodule_deps: std::collections::HashMap<String, Vec<String>>,

    /// Include-namespace subpath for the ccgo-generated verinfo header.
    ///
    /// When set, `ccgo build` writes two files under the project's
    /// `ccgo_build/` tree (which every ccgo project already gitignores):
    ///
    /// * `ccgo_build/ccgo_generated/include/<verinfo_path>/verinfo_ccgo_gen.h`
    /// * `ccgo_build/ccgo_generated/src/verinfo_ccgo_gen.cc`
    ///
    /// The `<verinfo_path>` segment controls only the `#include` path that
    /// project code uses to pull in the `<PROJECT>_CCGO_PROJECT_VERIDENTITY`
    /// macro and `<project>_ccgo_project_veridentity` symbol — e.g.
    /// `verinfo_path = "stdcomm/base/"` lets project code write
    /// `#include "stdcomm/base/verinfo_ccgo_gen.h"`. It is *not* a filesystem
    /// output path; ccgo always writes under `ccgo_build/`.
    ///
    /// When unset, no generation happens at all.
    ///
    /// The generated files embed a build identity:
    ///   `<PROJECT>_CCGO_PROJECT_VERIDENTITY=<version>-<ts>-<sha>[-dirty]`
    /// so operators can recover source state via
    /// `strings libfoo.so | grep VERIDENTITY=`.
    pub verinfo_path: Option<String>,

    /// Project-wide default for how dependencies are linked into this
    /// project's output. Each `[[dependencies]]` entry may override via its
    /// own `linkage` field. When this is also `None`, the platform builder
    /// picks the natural default for the consumer's `link_type` (static
    /// consumers always get thin static-external; shared consumers prefer
    /// shared-external when the dep can produce a `.so`).
    pub default_dep_linkage: Option<Linkage>,

    /// Project-wide default linkage when the consumer is building as **shared**.
    /// Takes priority over `default_dep_linkage` for shared consumers.
    pub dep_linkage_on_shared: Option<Linkage>,

    /// Project-wide default linkage when the consumer is building as **static**.
    /// Takes priority over `default_dep_linkage` for static consumers.
    pub dep_linkage_on_static: Option<Linkage>,

    /// User-specified extra CMake arguments and compiler flags.
    pub cmake: Option<CmakeUserConfig>,

    /// Path to a cmake script file to include during configure.
    ///
    /// Relative to the project root. When set, ccgo passes
    /// `-DCCGO_USER_CMAKE_FILES=<path>` to cmake, disabling auto-discovery of
    /// `CCGO.cmake`. An empty string suppresses cmake file inclusion entirely.
    pub cmake_file: Option<String>,

    /// Custom build directory name (default: `"ccgo_build"`).
    ///
    /// ccgo creates this directory at the project root for all intermediate
    /// build artifacts. Override it when `ccgo_build` conflicts with another
    /// tool or your team's conventions.
    ///
    /// ```toml
    /// [build]
    /// build_dir = "my_build"
    /// ```
    ///
    /// The configured name is automatically added to `.gitignore` and IDE
    /// exclude lists alongside `.ccgo`.
    pub build_dir: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildBackend {
    #[default]
    Cmake,
    Bazel,
}

/// Settings for an existing Bazel workspace. Dependency rules remain project-owned.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BazelConfig {
    pub targets: Vec<String>,
    /// Executable name or path, e.g. "bazelisk". Defaults to "bazel".
    pub executable: Option<String>,
    #[serde(default)]
    pub startup_arguments: Vec<String>,
    #[serde(default)]
    pub arguments: Vec<String>,
}

/// User-configurable CMake flags for a build or platform section.
///
/// Mirrors the Android Gradle `CmakeFlags` interface:
/// - `arguments` — passed verbatim to the cmake configure command
/// - `c_flags`   — appended to `CMAKE_C_FLAGS`
/// - `cpp_flags` — appended to `CMAKE_CXX_FLAGS`
///
/// When both `[build.cmake]` and `[platforms.X.build.cmake]` are set, lists are
/// concatenated: global first, then platform-specific.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CmakeUserConfig {
    /// Upstream CMake source directory, relative to the project root.
    pub source_dir: Option<String>,
    /// Upstream library target to package (may be overridden per platform).
    pub target: Option<String>,
    /// Public headers directory relative to the upstream install prefix.
    pub install_include_dir: Option<String>,
    /// Raw arguments passed verbatim to the cmake configure invocation.
    /// Example: `["-DANDROID_ARM_NEON=TRUE", "-DANDROID_TOOLCHAIN=clang"]`
    #[serde(default)]
    pub arguments: Vec<String>,

    /// Extra flags appended to `CMAKE_C_FLAGS`.
    /// Example: `["-D__STDC_FORMAT_MACROS"]`
    #[serde(default)]
    pub c_flags: Vec<String>,

    /// Extra flags appended to `CMAKE_CXX_FLAGS`.
    /// Example: `["-fexceptions", "-frtti"]`
    #[serde(default)]
    pub cpp_flags: Vec<String>,
    #[serde(default)]
    pub directory_options: Vec<DirectoryOptions>,
    /// Libraries or CMake targets linked to the final SDK targets.
    #[serde(default)]
    pub link_libraries: Vec<String>,
    /// Options applied with target_link_options, independent of toolchain flag variables.
    #[serde(default)]
    pub link_options: Vec<String>,
    /// Apple system framework names, without the -framework prefix.
    #[serde(default)]
    pub frameworks: Vec<String>,
}

/// Compiler options for source files beneath a project-relative directory.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryOptions {
    pub path: String,
    #[serde(default = "directory_options_recursive")]
    pub recursive: bool,
    #[serde(default)]
    pub c_flags: Vec<String>,
    #[serde(default)]
    pub cpp_flags: Vec<String>,
}

fn directory_options_recursive() -> bool {
    true
}

/// How a profile list field merges with its inherited parent.
#[derive(Debug, Clone, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MergeStrategy {
    /// Discard parent's list; use only this profile's list.
    #[default]
    Replace,
    /// Append this profile's list after the parent's accumulated list.
    Extend,
}

/// A list field inside a profile that carries a merge strategy.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfileListField {
    #[serde(default)]
    pub merge: MergeStrategy,
    #[serde(default)]
    pub list: Vec<String>,
}

/// CMake flags block inside a profile (mirrors `CmakeUserConfig` + merge).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfileCmake {
    #[serde(default)]
    pub merge: MergeStrategy,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub c_flags: Vec<String>,
    #[serde(default)]
    pub cpp_flags: Vec<String>,
    #[serde(default)]
    pub directory_options: Vec<DirectoryOptions>,
    /// Libraries or CMake targets linked to the final SDK targets.
    #[serde(default)]
    pub link_libraries: Vec<String>,
    /// Options applied with target_link_options, independent of toolchain flag variables.
    #[serde(default)]
    pub link_options: Vec<String>,
    /// Apple system framework names, without the -framework prefix.
    #[serde(default)]
    pub frameworks: Vec<String>,
}

/// Dependency linkage block inside a profile.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfileDepLinkage {
    pub default: Option<Linkage>,
    pub on_shared: Option<Linkage>,
    pub on_static: Option<Linkage>,
}

/// Per-platform build overrides inside a profile (`[profile.X.platforms.Y.build]`).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfilePlatformBuild {
    pub cmake: Option<ProfileCmake>,
    pub dep_linkage: Option<ProfileDepLinkage>,
}

/// Mirrors the `[platforms.Y.build]` nesting used in top-level CCGO.toml.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfilePlatformConfig {
    pub build: Option<ProfilePlatformBuild>,
}

/// All per-platform overrides inside a profile.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfilePlatforms {
    pub android: Option<ProfilePlatformConfig>,
    pub ios: Option<ProfilePlatformConfig>,
    pub macos: Option<ProfilePlatformConfig>,
    pub windows: Option<ProfilePlatformConfig>,
    pub linux: Option<ProfilePlatformConfig>,
    pub ohos: Option<ProfilePlatformConfig>,
}

/// A named build profile (`[profile.<name>]`).
///
/// Profiles are full configuration slices that can override cmake flags,
/// link type, release mode, features, dependency linkage, and package name.
/// They support single inheritance via `inherits`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProfileConfig {
    /// Name of the profile to inherit from (single inheritance).
    pub inherits: Option<String>,
    /// Override the package name used in build output.
    pub name: Option<String>,
    /// Override release/debug mode. `true` = release, `false` = debug.
    pub release: Option<bool>,
    /// Override what the project produces: `static`, `shared`, or `both`.
    pub link_type: Option<crate::commands::build::LinkType>,
    /// Override the number of parallel build jobs.
    pub jobs: Option<u32>,
    /// Extra CMake flags (global, all platforms).
    pub cmake: Option<ProfileCmake>,
    /// Additional features to enable.
    pub features: Option<ProfileListField>,
    /// Override dependency linkage strategy.
    pub dep_linkage: Option<ProfileDepLinkage>,
    /// Per-platform overrides.
    pub platforms: Option<ProfilePlatforms>,
}

/// Per-platform build configuration (`[platforms.X.build]`).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct PlatformBuildConfig {
    pub cmake: Option<CmakeUserConfig>,

    /// Platform-specific cmake script file to include during configure.
    ///
    /// Relative to project root. An empty string suppresses all cmake file
    /// inclusion for this platform, overriding any global `cmake_file`.
    pub cmake_file: Option<String>,
}

/// The `stl` knob from the top-level `[android]` section.
///
/// `--stl` overrides it. Whatever wins must reach both CMake (ANDROID_STL) and
/// Gradle (which turns c++_static into the `-stdembed` artifact name), or you get
/// a package named `-stdembed` whose .so still links the shared runtime.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AndroidSection {
    #[serde(default)]
    pub stl: Option<String>,

    /// Ship libc++_shared.so inside this project's package.
    ///
    /// Off by default, and it must stay that way: of everything published under
    /// com.cyber.mna only stdcomm carries the runtime — logcomm, foundrycomm and
    /// kvcomm all ship zero copies, because two packages carrying it means the
    /// consumer's packager picks one arbitrarily. Turn it on in the one project
    /// whose job is distributing the runtime.
    ///
    /// Ignored when the runtime is static: c++_static has nothing to ship.
    #[serde(default)]
    pub distribute_stl: Option<bool>,

    /// Put this project's own shared library in the package. Defaults to true.
    ///
    /// Turn it off for a package whose whole payload is the runtime: stdcomm's
    /// published AAR carries the three libc++_shared.so and no libstdcomm.so,
    /// because its own library is a build intermediate nobody loads.
    #[serde(default)]
    pub export_own_lib: Option<bool>,
}

/// The `stl` knob from the top-level `[ohos]` section. See [`AndroidSection`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OhosSection {
    #[serde(default)]
    pub stl: Option<String>,

    /// Ship libc++_shared.so inside this project's package.
    ///
    /// Off by default, and it must stay that way: of everything published under
    /// com.cyber.mna only stdcomm carries the runtime — logcomm, foundrycomm and
    /// kvcomm all ship zero copies, because two packages carrying it means the
    /// consumer's packager picks one arbitrarily. Turn it on in the one project
    /// whose job is distributing the runtime.
    ///
    /// Ignored when the runtime is static: c++_static has nothing to ship.
    #[serde(default)]
    pub distribute_stl: Option<bool>,

    /// Put this project's own shared library in the package. Defaults to true.
    ///
    /// Turn it off for a package whose whole payload is the runtime: stdcomm's
    /// published AAR carries the three libc++_shared.so and no libstdcomm.so,
    /// because its own library is a build intermediate nobody loads.
    #[serde(default)]
    pub export_own_lib: Option<bool>,
}

/// Platform-specific configurations
#[derive(Debug, Clone, Deserialize)]
pub struct PlatformConfigs {
    /// Android configuration
    pub android: Option<AndroidConfig>,

    /// iOS configuration
    pub ios: Option<IosConfig>,

    /// macOS configuration
    pub macos: Option<MacosConfig>,

    /// Windows configuration
    pub windows: Option<WindowsConfig>,

    /// Linux configuration
    pub linux: Option<LinuxConfig>,

    /// OpenHarmony configuration
    pub ohos: Option<OhosConfig>,
}

/// Android platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct AndroidConfig {
    /// Minimum SDK version
    pub min_sdk: Option<u32>,

    /// Target architectures
    pub architectures: Option<Vec<String>>,

    /// Platform-wide default dep linkage (any build_as).
    pub default_dep_linkage: Option<Linkage>,
    /// Platform-wide dep linkage when consumer builds as shared.
    pub dep_linkage_on_shared: Option<Linkage>,
    /// Platform-wide dep linkage when consumer builds as static.
    pub dep_linkage_on_static: Option<Linkage>,

    /// Android-specific build config (`[platforms.android.build]`).
    pub build: Option<PlatformBuildConfig>,
}

/// iOS platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct IosConfig {
    /// Minimum iOS version
    pub min_version: Option<String>,

    pub default_dep_linkage: Option<Linkage>,
    pub dep_linkage_on_shared: Option<Linkage>,
    pub dep_linkage_on_static: Option<Linkage>,

    pub build: Option<PlatformBuildConfig>,
}

/// macOS platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct MacosConfig {
    /// Minimum macOS version
    pub min_version: Option<String>,

    pub default_dep_linkage: Option<Linkage>,
    pub dep_linkage_on_shared: Option<Linkage>,
    pub dep_linkage_on_static: Option<Linkage>,

    pub build: Option<PlatformBuildConfig>,
}

/// Windows platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct WindowsConfig {
    /// Toolchain (all, msvc, mingw)
    pub toolchain: Option<String>,

    pub msvc: Option<WindowsMsvcConfig>,

    pub default_dep_linkage: Option<Linkage>,
    pub dep_linkage_on_shared: Option<Linkage>,
    pub dep_linkage_on_static: Option<Linkage>,

    pub build: Option<PlatformBuildConfig>,
}

/// Native MSVC ABI settings shared by a consumer and its source dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowsMsvcConfig {
    pub toolset: String,
    pub runtime_library: String,
}

impl Default for WindowsMsvcConfig {
    fn default() -> Self {
        Self {
            toolset: "v142".into(),
            runtime_library: "MT".into(),
        }
    }
}

impl WindowsMsvcConfig {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            matches!(self.toolset.as_str(), "v141" | "v142" | "v143" | "v145"),
            "Unsupported MSVC toolset '{}'; expected v141, v142, v143 or v145",
            self.toolset
        );
        anyhow::ensure!(
            matches!(self.runtime_library.as_str(), "MT" | "MD"),
            "MSVC runtime_library must be MT or MD (Debug uses MTd or MDd automatically)"
        );
        Ok(())
    }

    pub fn cmake_runtime(&self) -> &'static str {
        if self.runtime_library == "MD" {
            "MultiThreaded$<$<CONFIG:Debug>:Debug>DLL"
        } else {
            "MultiThreaded$<$<CONFIG:Debug>:Debug>"
        }
    }
}

#[cfg(test)]
mod windows_msvc_tests {
    use super::*;

    #[test]
    fn defaults_and_overrides() {
        let default = WindowsMsvcConfig::default();
        assert_eq!(default.toolset, "v142");
        assert_eq!(default.runtime_library, "MT");
        let base = "[package]\nname='probe'\nversion='1.0.0'\n";
        let empty = CcgoConfig::parse(base).unwrap();
        assert_eq!(empty.windows_msvc().unwrap(), default);
        let partial = CcgoConfig::parse(&format!(
            "{base}\n[platforms.windows.msvc]\ntoolset='v143'\n"
        ))
        .unwrap();
        let msvc = partial.windows_msvc().unwrap();
        assert_eq!(msvc.toolset, "v143");
        assert_eq!(msvc.runtime_library, "MT");
        let dynamic = CcgoConfig::parse(&format!(
            "{base}\n[platforms.windows.msvc]\nruntime_library='MD'\n"
        ))
        .unwrap();
        assert_eq!(
            dynamic.windows_msvc().unwrap().cmake_runtime(),
            "MultiThreaded$<$<CONFIG:Debug>:Debug>DLL"
        );
    }

    #[test]
    fn invalid_settings_are_rejected_on_load() {
        for setting in [
            "toolset='2019'",
            "runtime_library='MTd'",
            "runtime_library='other'",
            "toolsset='v142'",
        ] {
            assert!(CcgoConfig::parse(&format!("[package]\nname='probe'\nversion='1.0.0'\n[platforms.windows.msvc]\n{setting}\n")).is_err(), "{setting}");
        }
    }
}

impl CcgoConfig {
    pub fn windows_msvc(&self) -> Result<WindowsMsvcConfig> {
        let configured = self
            .platforms
            .as_ref()
            .and_then(|p| p.windows.as_ref())
            .and_then(|w| w.msvc.as_ref());
        // Recursive dependency builds inherit the root consumer's ABI contract.
        let resolved = match std::env::var("CCGO_INTERNAL_MSVC_CONFIG") {
            Ok(value) => {
                let inherited: WindowsMsvcConfig = serde_json::from_str(&value)?;
                if let Some(local) = configured {
                    anyhow::ensure!(
                        local == &inherited,
                        "Dependency MSVC settings {:?} conflict with consumer {:?}",
                        local,
                        inherited
                    );
                }
                inherited
            }
            Err(std::env::VarError::NotPresent) => configured.cloned().unwrap_or_default(),
            Err(error) => return Err(error.into()),
        };
        resolved.validate()?;
        Ok(resolved)
    }
}

/// Linux platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct LinuxConfig {
    /// Target architectures
    pub architectures: Option<Vec<String>>,

    pub default_dep_linkage: Option<Linkage>,
    pub dep_linkage_on_shared: Option<Linkage>,
    pub dep_linkage_on_static: Option<Linkage>,

    pub build: Option<PlatformBuildConfig>,
}

/// OpenHarmony platform configuration
#[derive(Debug, Clone, Deserialize)]
pub struct OhosConfig {
    /// Minimum API version
    pub min_api: Option<u32>,

    /// Target architectures
    pub architectures: Option<Vec<String>>,

    pub default_dep_linkage: Option<Linkage>,
    pub dep_linkage_on_shared: Option<Linkage>,
    pub dep_linkage_on_static: Option<Linkage>,

    pub build: Option<PlatformBuildConfig>,
}

impl CcgoConfig {
    /// Load configuration from CCGO.toml in current directory
    pub fn load() -> Result<Self> {
        Self::load_from_path("CCGO.toml")
    }

    /// Load configuration from a specific path
    pub fn load_from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read configuration from {}", path.display()))?;

        Self::parse(&content)
    }

    /// Load configuration from a specific file path (alias for compatibility)
    pub fn load_from<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::load_from_path(path)
    }

    /// Parse configuration from TOML string
    pub fn parse(content: &str) -> Result<Self> {
        let mut config: Self = toml::from_str(content).context("Failed to parse CCGO.toml")?;
        if let Some(msvc) = config.platforms.as_ref().and_then(|p| p.windows.as_ref()).and_then(|w| w.msvc.as_ref()) {
            msvc.validate()?;
        }

        // Validate: must have either package or workspace
        if config.package.is_none() && config.workspace.is_none() {
            bail!("CCGO.toml must contain either [package] or [workspace] section");
        }

        // Merge simplified dependencies into the main dependencies list
        // These will need to be resolved via the package registry later
        config.merge_simplified_dependencies();

        // Validate dependencies (only non-workspace dependencies need version validation)
        for dep in &config.dependencies {
            if !dep.workspace {
                dep.validate()
                    .with_context(|| format!("Invalid dependency: {}", dep.name))?;
            }
        }

        // Validate [build] shared-consumer linkage fields
        if let Some(build) = &config.build {
            reject_static_external_for_shared(
                build.dep_linkage_on_shared,
                "[build].dep_linkage_on_shared",
            )?;
        }

        // Validate [platforms.X] shared-consumer linkage fields
        if let Some(platforms) = &config.platforms {
            macro_rules! check_plat {
                ($cfg:expr, $name:literal) => {
                    if let Some(cfg) = $cfg {
                        reject_static_external_for_shared(
                            cfg.dep_linkage_on_shared,
                            concat!("[platforms.", $name, "].dep_linkage_on_shared"),
                        )?;
                    }
                };
            }
            check_plat!(platforms.android.as_ref(), "android");
            check_plat!(platforms.ios.as_ref(), "ios");
            check_plat!(platforms.macos.as_ref(), "macos");
            check_plat!(platforms.ohos.as_ref(), "ohos");
            check_plat!(platforms.linux.as_ref(), "linux");
            check_plat!(platforms.windows.as_ref(), "windows");
        }

        // Validate [variants.*] names, dependency fields, and features.
        config.validate_variants()?;

        Ok(config)
    }

    /// Merge simplified dependencies into the main dependencies list
    fn merge_simplified_dependencies(&mut self) {
        if self.simplified_deps.is_empty() {
            return;
        }

        // Convert simplified deps to DependencyConfig
        let simplified_configs = self.simplified_deps.to_dependency_configs();

        // Check for duplicates - collect existing names first
        let existing_names: HashSet<String> =
            self.dependencies.iter().map(|d| d.name.clone()).collect();

        for config in simplified_configs {
            if !existing_names.contains(&config.name) {
                self.dependencies.push(config);
            }
        }
    }

    /// Get all registry dependencies (simplified deps that need resolution)
    pub fn registry_dependencies(&self) -> Vec<(&str, &SimplifiedDep)> {
        self.simplified_deps
            .deps
            .iter()
            .map(|(name, dep)| (name.as_str(), dep))
            .collect()
    }

    /// Find CCGO.toml by searching up from current directory
    pub fn find_config() -> Result<PathBuf> {
        let current_dir = std::env::current_dir().context("Failed to get current directory")?;

        let mut dir = current_dir.as_path();
        loop {
            let config_path = dir.join("CCGO.toml");
            if config_path.exists() {
                return Ok(config_path);
            }

            match dir.parent() {
                Some(parent) => dir = parent,
                None => {
                    anyhow::bail!(
                        "Could not find CCGO.toml in current directory or any parent directory"
                    )
                }
            }
        }
    }

    /// Check if this is a workspace configuration
    pub fn is_workspace(&self) -> bool {
        self.workspace.is_some()
    }

    /// Check if this is a package configuration
    pub fn is_package(&self) -> bool {
        self.package.is_some()
    }

    /// Get package configuration, returning an error if not present
    /// Return the effective build directory name for this project.
    ///
    /// Uses `[build].build_dir` when set, otherwise defaults to `"ccgo_build"`.
    pub fn build_dir_name(&self) -> &str {
        self.build
            .as_ref()
            .and_then(|b| b.build_dir.as_deref())
            .unwrap_or(crate::utils::paths::CCGO_BUILD_DIR)
    }

    pub fn require_package(&self) -> Result<&PackageConfig> {
        self.package.as_ref().context(
            "This operation requires a [package] section in CCGO.toml.\n\
             Workspace-only configurations cannot be used for this operation.",
        )
    }

    /// Get workspace configuration, returning an error if not present
    pub fn require_workspace(&self) -> Result<&WorkspaceConfig> {
        self.workspace
            .as_ref()
            .context("This operation requires a [workspace] section in CCGO.toml.")
    }

    /// Find workspace root by searching up from the given directory
    ///
    /// Returns (workspace_root_path, workspace_config)
    pub fn find_workspace_root(start_dir: &Path) -> Result<Option<(PathBuf, Self)>> {
        let mut dir = start_dir;

        loop {
            let config_path = dir.join("CCGO.toml");
            if config_path.exists() {
                let config = Self::load_from_path(&config_path)?;
                if config.is_workspace() {
                    return Ok(Some((dir.to_path_buf(), config)));
                }
            }

            match dir.parent() {
                Some(parent) => dir = parent,
                None => return Ok(None),
            }
        }
    }

    /// Get workspace member paths
    ///
    /// Resolves glob patterns and returns absolute paths to member directories
    pub fn get_workspace_members(&self, workspace_root: &Path) -> Result<Vec<PathBuf>> {
        let workspace = self.require_workspace()?;
        let mut members = Vec::new();

        for pattern in &workspace.members {
            let full_pattern = workspace_root.join(pattern);
            let pattern_str = full_pattern.to_string_lossy();

            // Use glob to expand patterns
            let paths = glob::glob(&pattern_str)
                .with_context(|| format!("Invalid glob pattern: {}", pattern))?;

            for path_result in paths {
                let path = path_result
                    .with_context(|| format!("Failed to resolve glob pattern: {}", pattern))?;

                // Check if it's a directory with CCGO.toml
                if path.is_dir() && path.join("CCGO.toml").exists() {
                    // Check if excluded
                    let relative = path
                        .strip_prefix(workspace_root)
                        .unwrap_or(&path)
                        .to_string_lossy();

                    let is_excluded = workspace.exclude.iter().any(|exc| {
                        // Simple check - could be improved with proper glob matching
                        relative.starts_with(exc) || relative.as_ref() == exc
                    });

                    if !is_excluded {
                        members.push(path);
                    }
                }
            }
        }

        // Sort for consistent ordering
        members.sort();
        Ok(members)
    }

    /// Load all workspace member configurations
    ///
    /// Returns a list of (member_path, member_config) tuples
    pub fn load_workspace_members(&self, workspace_root: &Path) -> Result<Vec<(PathBuf, Self)>> {
        let member_paths = self.get_workspace_members(workspace_root)?;
        let mut members = Vec::new();

        for member_path in member_paths {
            let config_path = member_path.join("CCGO.toml");
            let config = Self::load_from_path(&config_path).with_context(|| {
                format!("Failed to load member config: {}", config_path.display())
            })?;
            members.push((member_path, config));
        }

        Ok(members)
    }

    /// Resolve workspace dependencies for this configuration
    ///
    /// If this is a member of a workspace, inherits dependencies marked with `workspace = true`
    /// from the workspace root configuration.
    pub fn resolve_workspace_dependencies(&mut self, workspace_config: &Self) -> Result<()> {
        let workspace = workspace_config.require_workspace()?;

        // Build a map of workspace dependencies for quick lookup
        let ws_deps: HashMap<&str, &WorkspaceDependency> = workspace
            .dependencies
            .iter()
            .map(|d| (d.name.as_str(), d))
            .collect();

        // Resolve each dependency that uses workspace inheritance
        for dep in &mut self.dependencies {
            if dep.workspace {
                if let Some(ws_dep) = ws_deps.get(dep.name.as_str()) {
                    dep.merge_with_workspace(ws_dep);
                } else {
                    bail!(
                        "Dependency '{}' is marked as workspace = true, but not found in \
                         [workspace.dependencies]",
                        dep.name
                    );
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minimal_config() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"
"#;

        let config = CcgoConfig::parse(toml).unwrap();
        let package = config.package.as_ref().unwrap();
        assert_eq!(package.name, "mylib");
        assert_eq!(package.version, "1.0.0");
    }

    #[test]
    fn test_parse_full_config() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"
description = "My C++ library"
authors = ["Test Author"]
license = "MIT"

[[dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"

[build]
parallel = true
jobs = 4

[platforms.android]
min_sdk = 21
architectures = ["arm64-v8a", "armeabi-v7a"]

[platforms.ios]
min_version = "12.0"
"#;

        let config = CcgoConfig::parse(toml).unwrap();
        let package = config.package.as_ref().unwrap();
        assert_eq!(package.name, "mylib");
        assert_eq!(config.dependencies.len(), 1);
        assert_eq!(config.dependencies[0].name, "fmt");
        assert!(config.build.is_some());
        assert!(config.platforms.is_some());
    }

    #[test]
    fn test_parse_features_config() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[features]
default = ["std"]
std = []
networking = ["http-client"]
advanced = ["networking", "async"]
full = ["networking", "advanced"]

[[dependencies]]
name = "http-client"
version = "^1.0"
optional = true

[[dependencies]]
name = "async"
version = "^2.0"
optional = true
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // Check features parsed correctly
        assert_eq!(config.features.default, vec!["std"]);
        assert!(config.features.has_feature("std"));
        assert!(config.features.has_feature("networking"));
        assert!(config.features.has_feature("advanced"));
        assert!(config.features.has_feature("full"));

        // Check optional dependencies
        assert_eq!(config.dependencies.len(), 2);
        assert!(config.dependencies[0].optional);
        assert!(config.dependencies[1].optional);
    }

    #[test]
    fn test_features_resolution() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[features]
default = ["std"]
std = []
networking = ["http-client"]
advanced = ["networking"]
full = ["advanced", "logging"]
logging = []
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // Test resolving single feature
        let resolved = config
            .features
            .resolve_features(&["networking".to_string()], false)
            .unwrap();
        assert!(resolved.contains("networking"));
        assert!(resolved.contains("http-client"));
        assert!(!resolved.contains("std")); // No defaults

        // Test resolving with defaults
        let resolved = config
            .features
            .resolve_features(&["networking".to_string()], true)
            .unwrap();
        assert!(resolved.contains("networking"));
        assert!(resolved.contains("std")); // Default included

        // Test resolving transitive features
        let resolved = config
            .features
            .resolve_features(&["advanced".to_string()], false)
            .unwrap();
        assert!(resolved.contains("advanced"));
        assert!(resolved.contains("networking"));
        assert!(resolved.contains("http-client"));

        // Test resolving complex feature
        let resolved = config
            .features
            .resolve_features(&["full".to_string()], false)
            .unwrap();
        assert!(resolved.contains("full"));
        assert!(resolved.contains("advanced"));
        assert!(resolved.contains("networking"));
        assert!(resolved.contains("logging"));
        assert!(resolved.contains("http-client"));
    }

    #[test]
    fn test_features_unknown_feature_error() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[features]
std = []
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // Requesting unknown feature should error
        let result = config
            .features
            .resolve_features(&["unknown".to_string()], false);
        assert!(result.is_err());
    }

    #[test]
    fn test_optional_dependency_filtering() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[features]
networking = ["http-client"]

[[dependencies]]
name = "fmt"
version = "^10.0"

[[dependencies]]
name = "http-client"
version = "^1.0"
optional = true

[[dependencies]]
name = "unused-optional"
version = "^1.0"
optional = true
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // Without networking feature, only non-optional deps
        let resolved = config.features.resolve_features(&[], false).unwrap();
        let enabled_deps = config
            .features
            .get_enabled_optional_deps(&resolved, &config.dependencies);
        assert_eq!(enabled_deps.len(), 1);
        assert_eq!(enabled_deps[0].name, "fmt");

        // With networking feature, http-client should be enabled
        let resolved = config
            .features
            .resolve_features(&["networking".to_string()], false)
            .unwrap();
        let enabled_deps = config
            .features
            .get_enabled_optional_deps(&resolved, &config.dependencies);
        assert_eq!(enabled_deps.len(), 2);
        let names: Vec<_> = enabled_deps.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"fmt"));
        assert!(names.contains(&"http-client"));
        assert!(!names.contains(&"unused-optional"));
    }

    #[test]
    fn test_dependency_features() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[[dependencies]]
name = "serde"
version = "^1.0"
features = ["derive", "std"]
default_features = false
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        assert_eq!(config.dependencies[0].features, vec!["derive", "std"]);
        assert_eq!(config.dependencies[0].default_features, Some(false));
    }

    #[test]
    fn test_dependency_feature_syntax() {
        // Test dep/feature syntax in feature dependencies
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[features]
derive = ["serde/derive"]
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        let resolved = config
            .features
            .resolve_features(&["derive".to_string()], false)
            .unwrap();
        assert!(resolved.contains("derive"));
        assert!(resolved.contains("serde/derive"));
    }

    #[test]
    fn test_parse_workspace_config() {
        let toml = r#"
[workspace]
members = ["core", "utils", "examples/*"]
exclude = ["examples/deprecated"]
resolver = "2"

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"

[[workspace.dependencies]]
name = "spdlog"
version = "^1.12"
"#;

        let config = CcgoConfig::parse(toml).unwrap();
        assert!(config.is_workspace());
        assert!(!config.is_package());

        let workspace = config.workspace.as_ref().unwrap();
        assert_eq!(workspace.members, vec!["core", "utils", "examples/*"]);
        assert_eq!(workspace.exclude, vec!["examples/deprecated"]);
        assert_eq!(workspace.resolver, "2");
        assert_eq!(workspace.dependencies.len(), 2);
        assert_eq!(workspace.dependencies[0].name, "fmt");
        assert_eq!(workspace.dependencies[1].name, "spdlog");
    }

    #[test]
    fn test_parse_workspace_with_package() {
        // A CCGO.toml can have both workspace and package sections
        // (virtual workspace root that is also a package)
        let toml = r#"
[workspace]
members = ["crates/*"]

[package]
name = "my-workspace"
version = "1.0.0"
"#;

        let config = CcgoConfig::parse(toml).unwrap();
        assert!(config.is_workspace());
        assert!(config.is_package());

        let package = config.package.as_ref().unwrap();
        assert_eq!(package.name, "my-workspace");
    }

    #[test]
    fn test_workspace_dependency_inheritance() {
        // Workspace config
        let ws_toml = r#"
[workspace]
members = ["core"]

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"
features = ["std"]
"#;

        // Member config with workspace dependency inheritance
        let member_toml = r#"
[package]
name = "my-core"
version = "1.0.0"

[[dependencies]]
name = "fmt"
workspace = true
features = ["extra"]
"#;

        let ws_config = CcgoConfig::parse(ws_toml).unwrap();
        let mut member_config = CcgoConfig::parse(member_toml).unwrap();

        // Before resolution
        assert!(member_config.dependencies[0].workspace);
        assert!(member_config.dependencies[0].version.is_empty());

        // Resolve workspace dependencies
        member_config
            .resolve_workspace_dependencies(&ws_config)
            .unwrap();

        // After resolution
        let dep = &member_config.dependencies[0];
        assert_eq!(dep.version, "^10.0");
        assert_eq!(
            dep.git.as_ref().unwrap(),
            "https://github.com/fmtlib/fmt.git"
        );
        // Features should be merged (workspace + local)
        assert!(dep.features.contains(&"std".to_string()));
        assert!(dep.features.contains(&"extra".to_string()));
    }

    #[test]
    fn test_workspace_dependency_not_found() {
        let ws_toml = r#"
[workspace]
members = ["core"]

[[workspace.dependencies]]
name = "fmt"
version = "^10.0"
"#;

        let member_toml = r#"
[package]
name = "my-core"
version = "1.0.0"

[[dependencies]]
name = "nonexistent"
workspace = true
"#;

        let ws_config = CcgoConfig::parse(ws_toml).unwrap();
        let mut member_config = CcgoConfig::parse(member_toml).unwrap();

        // Should fail because 'nonexistent' is not in workspace.dependencies
        let result = member_config.resolve_workspace_dependencies(&ws_config);
        assert!(result.is_err());
    }

    #[test]
    fn test_config_requires_package_or_workspace() {
        // Empty config should fail
        let toml = r#"
[build]
parallel = true
"#;

        let result = CcgoConfig::parse(toml);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_patch_config() {
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[[dependencies]]
name = "fmt"
version = "^10.0"
git = "https://github.com/fmtlib/fmt.git"

[patch.crates-io]
fmt = { git = "https://github.com/myorg/fmt.git", branch = "custom-fix" }

[patch."https://github.com/spdlog/spdlog"]
spdlog = { path = "../spdlog-local" }
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // Check patches parsed correctly
        assert!(config.patch.has_patches());
        assert_eq!(config.patch.patched_dependencies(), vec!["fmt", "spdlog"]);

        // Check crates-io patch
        let fmt_patch = config.patch.find_patch("fmt", None).unwrap();
        assert_eq!(
            fmt_patch.git.as_ref().unwrap(),
            "https://github.com/myorg/fmt.git"
        );
        assert_eq!(fmt_patch.branch.as_ref().unwrap(), "custom-fix");

        // Check source-specific patch
        let spdlog_patch = config
            .patch
            .find_patch("spdlog", Some("https://github.com/spdlog/spdlog"))
            .unwrap();
        assert_eq!(spdlog_patch.path.as_ref().unwrap(), "../spdlog-local");
    }

    #[test]
    fn test_patch_priority() {
        // Source-specific patches should take priority over registry patches
        let toml = r#"
[package]
name = "mylib"
version = "1.0.0"

[patch.crates-io]
fmt = { git = "https://github.com/fallback/fmt.git" }

[patch."https://github.com/fmtlib/fmt.git"]
fmt = { path = "../fmt-local" }
"#;

        let config = CcgoConfig::parse(toml).unwrap();

        // When querying with source, should get source-specific patch
        let fmt_with_source = config
            .patch
            .find_patch("fmt", Some("https://github.com/fmtlib/fmt.git"))
            .unwrap();
        assert!(fmt_with_source.path.is_some());

        // When querying without source, should get registry patch
        let fmt_without_source = config.patch.find_patch("fmt", None).unwrap();
        assert!(fmt_without_source.git.is_some());
    }

    #[test]
    fn test_dependency_zip_field() {
        let toml_str = r#"
[package]
name = "myproject"
version = "1.0.0"

[[dependencies]]
name = "foundrycomm"
version = "1.0.0"
zip = "https://cdn.example.com/foundrycomm_CCGO_PACKAGE-1.0.0.zip"
"#;
        let config: CcgoConfig = toml::from_str(toml_str).unwrap();
        let dep = &config.dependencies[0];
        assert_eq!(dep.name, "foundrycomm");
        assert_eq!(
            dep.zip.as_deref(),
            Some("https://cdn.example.com/foundrycomm_CCGO_PACKAGE-1.0.0.zip")
        );
        assert!(dep.git.is_none());
        assert!(dep.path.is_none());
    }

    #[test]
    fn test_dependency_zip_field_absent() {
        let toml_str = r#"
[package]
name = "myproject"
version = "1.0.0"

[[dependencies]]
name = "somelib"
version = "1.0.0"
git = "https://github.com/example/somelib.git"
"#;
        let config: CcgoConfig = toml::from_str(toml_str).unwrap();
        let dep = &config.dependencies[0];
        assert!(dep.zip.is_none());
    }

    #[test]
    fn parses_dependency_linkage_shared_external() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
            linkage = "shared-external"
        "#;
        let cfg: CcgoConfig = toml::from_str(toml).unwrap();
        assert_eq!(cfg.dependencies[0].linkage, Some(Linkage::SharedExternal));
    }

    #[test]
    fn parses_dependency_linkage_static_embedded() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
            linkage = "static-embedded"
        "#;
        let cfg: CcgoConfig = toml::from_str(toml).unwrap();
        assert_eq!(cfg.dependencies[0].linkage, Some(Linkage::StaticEmbedded));
    }

    #[test]
    fn parses_dependency_linkage_static_external() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
            linkage = "static-external"
        "#;
        let cfg: CcgoConfig = toml::from_str(toml).unwrap();
        assert_eq!(cfg.dependencies[0].linkage, Some(Linkage::StaticExternal));
    }

    #[test]
    fn rejects_dependency_linkage_shared_embedded() {
        // shared-embedded is intentionally not a valid combination — a .so cannot
        // be archived into another .so.
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
            linkage = "shared-embedded"
        "#;
        let err = toml::from_str::<CcgoConfig>(toml).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("shared-embedded") && msg.contains("invalid"),
            "expected error mentioning shared-embedded as invalid, got: {msg}"
        );
    }

    #[test]
    fn rejects_dependency_linkage_garbage() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
            linkage = "wibble"
        "#;
        let err = toml::from_str::<CcgoConfig>(toml).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("wibble") && msg.contains("not recognized"),
            "expected error mentioning 'wibble' as unrecognized, got: {msg}"
        );
    }

    #[test]
    fn parses_build_default_dep_linkage() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [build]
            default_dep_linkage = "shared-external"
        "#;
        let cfg: CcgoConfig = toml::from_str(toml).unwrap();
        let build = cfg.build.expect("build section missing");
        assert_eq!(build.default_dep_linkage, Some(Linkage::SharedExternal));
    }

    #[test]
    fn dependency_linkage_defaults_to_none() {
        let toml = r#"
            [package]
            name = "x"
            version = "0.1.0"

            [[dependencies]]
            name = "stdcomm"
            version = "1.0.0"
        "#;
        let cfg: CcgoConfig = toml::from_str(toml).unwrap();
        assert_eq!(cfg.dependencies[0].linkage, None);
    }
}

#[cfg(test)]
mod profile_parse_tests {
    use super::*;

    #[test]
    fn profile_parses_basic_fields() {
        let toml = r#"
[package]
name = "mylib"
version = "0.1.0"

[profile.sanitize]
inherits = "debug"
name = "mylib-asan"
release = false
link_type = "static"
jobs = 4

[profile.sanitize.features]
merge = "extend"
list = ["asan", "ubsan"]

[profile.sanitize.cmake]
merge = "replace"
arguments = ["-DENABLE_ASAN=ON"]
c_flags = ["-fsanitize=address"]
cpp_flags = ["-fsanitize=address"]

[profile.sanitize.dep_linkage]
default = "static-embedded"
on_shared = "static-embedded"
on_static = "static-embedded"

[profile.sanitize.platforms.android.build.cmake]
merge = "extend"
arguments = ["-DANDROID_ARM_NEON=TRUE"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).expect("should parse");
        let prof = config.profile.get("sanitize").expect("sanitize profile");
        assert_eq!(prof.inherits.as_deref(), Some("debug"));
        assert_eq!(prof.name.as_deref(), Some("mylib-asan"));
        assert_eq!(prof.release, Some(false));
        assert_eq!(prof.link_type, Some(crate::commands::build::LinkType::Static));
        assert_eq!(prof.jobs, Some(4));

        let feat = prof.features.as_ref().expect("features");
        assert_eq!(feat.merge, MergeStrategy::Extend);
        assert_eq!(feat.list, vec!["asan", "ubsan"]);

        let cmake = prof.cmake.as_ref().expect("cmake");
        assert_eq!(cmake.merge, MergeStrategy::Replace);
        assert_eq!(cmake.arguments, vec!["-DENABLE_ASAN=ON"]);

        let dep = prof.dep_linkage.as_ref().expect("dep_linkage");
        assert_eq!(dep.default, Some(Linkage::StaticEmbedded));

        let plat_cmake = prof.platforms.as_ref()
            .and_then(|p| p.android.as_ref())
            .and_then(|a| a.build.as_ref())
            .and_then(|b| b.cmake.as_ref())
            .expect("android.build.cmake");
        assert_eq!(plat_cmake.merge, MergeStrategy::Extend);
        assert_eq!(plat_cmake.arguments, vec!["-DANDROID_ARM_NEON=TRUE"]);
    }

    #[test]
    fn merge_strategy_defaults_to_replace() {
        let toml = r#"
[package]
name = "x"
version = "0.1.0"

[profile.foo.cmake]
arguments = ["-DFOO=1"]
"#;
        let config: CcgoConfig = CcgoConfig::parse(toml).expect("should parse");
        let cmake = config.profile["foo"].cmake.as_ref().unwrap();
        assert_eq!(cmake.merge, MergeStrategy::Replace);
    }
}
