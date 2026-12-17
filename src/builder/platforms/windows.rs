//! Windows platform builder
//!
//! Builds static and dynamic libraries for Windows using CMake with MinGW or MSVC.
//! Supports cross-compilation from macOS/Linux using MinGW-w64.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Context, Result};

use crate::builder::archive::{get_unified_include_path, ArchiveBuilder};
use crate::builder::cmake::{BuildType, CMakeConfig};
use crate::builder::toolchains::mingw::{is_mingw_available, MingwArch, MingwToolchain};
use crate::builder::toolchains::msvc::{is_msvc_available, MsvcToolchain};
use crate::builder::toolchains::Toolchain;
use crate::builder::{BuildContext, BuildOptions, BuildResult, PlatformBuilder};
use crate::commands::build::{LinkType, WindowsToolchain as ToolchainSelection};

#[path = "windows_symbols.rs"]
mod symbols;
use symbols::WindowsSymbols;

/// Windows toolchain type
// MSVC / IOS are how these platforms spell themselves; renaming them to Msvc /
// Ios would churn every call site to satisfy a naming lint.
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WindowsToolchain {
    /// MinGW-w64 (cross-compilation)
    MinGW,
    /// Microsoft Visual C++ (Windows only)
    MSVC,
}

impl WindowsToolchain {
    /// Get the toolchain name for archive paths
    pub fn name(&self) -> &str {
        match self {
            WindowsToolchain::MinGW => "mingw",
            WindowsToolchain::MSVC => "msvc",
        }
    }
}

/// Windows platform builder
pub struct WindowsBuilder;

impl WindowsBuilder {
    pub fn new() -> Self {
        Self
    }

    /// Remove all `.a` files in `out_dir` except for `keep_path`
    fn cleanup_module_libs(out_dir: &Path, keep_path: &Path) -> Result<()> {
        for entry in std::fs::read_dir(out_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path != keep_path {
                if let Some(ext) = path.extension() {
                    if ext == "a" {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
        Ok(())
    }

    /// Collect all `.a` files in `out_dir`, excluding `exclude_path`
    fn collect_a_files(dir: &Path, exclude_path: Option<&PathBuf>) -> Result<Vec<PathBuf>> {
        let mut libs = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension() {
                    if ext == "a" && exclude_path != Some(&path) {
                        libs.push(path);
                    }
                }
            }
        }
        Ok(libs)
    }

    /// Merge all module static libraries into a single library (MinGW)
    /// This is essential for KMP cinterop which expects a single complete library
    fn merge_module_static_libs_mingw(
        &self,
        mingw: &MingwToolchain,
        build_dir: &Path,
        lib_name: &str,
        verbose: bool,
    ) -> Result<()> {
        // Find the output directory where CMake puts libraries
        let out_dir = build_dir.join("out");
        if !out_dir.exists() {
            // No out directory means no libraries to merge
            return Ok(());
        }

        let main_lib_name = format!("lib{}.a", lib_name);
        let main_lib_path = out_dir.join(&main_lib_name);

        // Check if the main library already exists and is non-empty (CMake merged it)
        if Self::main_lib_already_merged(&main_lib_path) {
            if verbose {
                eprintln!(
                    "    Main library {} already exists, skipping merge",
                    main_lib_name
                );
            }
            Self::cleanup_module_libs(&out_dir, &main_lib_path)?;
            return Ok(());
        }

        // Find all .a files (module libraries), excluding the main lib
        let mut module_libs = Self::collect_a_files(&out_dir, None)?;

        if module_libs.is_empty() {
            return Ok(());
        }

        // If the only file is already the main library, nothing to merge
        if module_libs.len() == 1
            && module_libs[0]
                .file_name()
                .is_some_and(|n| n == main_lib_name.as_str())
        {
            return Ok(());
        }

        // Remove the main library from the list (we will recreate it)
        module_libs.retain(|p| p != &main_lib_path);

        if module_libs.is_empty() {
            return Ok(());
        }

        if verbose {
            eprintln!(
                "    Merging {} module libraries into {}",
                module_libs.len(),
                main_lib_name
            );
        }

        mingw.merge_static_libs(&module_libs, &main_lib_path)?;

        // Clean up module libraries after merge
        for lib in &module_libs {
            if lib != &main_lib_path {
                let _ = std::fs::remove_file(lib);
            }
        }

        Ok(())
    }

    /// Returns true when the main library already exists and is non-empty
    fn main_lib_already_merged(main_lib_path: &Path) -> bool {
        if !main_lib_path.exists() {
            return false;
        }
        std::fs::metadata(main_lib_path).is_ok_and(|m| m.len() > 0)
    }

    /// Merge third-party static libs from cmake build root into the main lib (MinGW)
    fn merge_third_party_static_libs_mingw(
        &self,
        mingw: &MingwToolchain,
        build_dir: &Path,
        lib_name: &str,
        verbose: bool,
    ) -> Result<()> {
        let out_dir = build_dir.join("out");
        let main_lib_path = out_dir.join(format!("lib{}.a", lib_name));
        if !main_lib_path.exists() {
            return Ok(());
        }

        let placeholder_name = format!("lib{}.a", lib_name);
        let third_party_libs = Self::collect_third_party_libs(build_dir, &placeholder_name)?;

        if third_party_libs.is_empty() {
            return Ok(());
        }

        if verbose {
            eprintln!(
                "    Merging {} third-party libs into {}",
                third_party_libs.len(),
                placeholder_name
            );
        }

        let mut all_libs = vec![main_lib_path.clone()];
        all_libs.extend(third_party_libs);
        mingw.merge_static_libs(&all_libs, &main_lib_path)?;

        Ok(())
    }

    /// Collect `.a` files in `dir` whose filename differs from `exclude_name`
    fn collect_third_party_libs(dir: &Path, exclude_name: &str) -> Result<Vec<PathBuf>> {
        let mut libs = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension() {
                    if ext == "a" {
                        let fname = path
                            .file_name()
                            .unwrap_or_default()
                            .to_str()
                            .unwrap_or_default();
                        if fname != exclude_name {
                            libs.push(path);
                        }
                    }
                }
            }
        }
        Ok(libs)
    }

    /// Resolve the CLI toolchain selection into concrete toolchains that are
    /// actually installed on this host.
    ///
    /// `all` builds every available toolchain and skips the missing ones;
    /// `msvc` / `mingw` are strict and fail when the requested toolchain is
    /// unavailable.
    fn selected_toolchains(options: &BuildOptions) -> Result<Vec<WindowsToolchain>> {
        let mingw = is_mingw_available();
        let msvc = is_msvc_available();

        match options.toolchain {
            ToolchainSelection::Mingw => {
                if !mingw {
                    bail!(
                        "MinGW-w64 not found.\n\
                         Install MinGW-w64 (x86_64-w64-mingw32-gcc) to build with --toolchain mingw."
                    );
                }
                Ok(vec![WindowsToolchain::MinGW])
            }
            ToolchainSelection::Msvc => {
                if !msvc {
                    bail!(
                        "MSVC not found.\n\
                         Install Visual Studio with C++ tools to build with --toolchain msvc."
                    );
                }
                Ok(vec![WindowsToolchain::MSVC])
            }
            ToolchainSelection::All => {
                let mut selected = Vec::new();
                if mingw {
                    selected.push(WindowsToolchain::MinGW);
                }
                if msvc {
                    selected.push(WindowsToolchain::MSVC);
                }
                if selected.is_empty() {
                    bail!(
                        "No Windows toolchain found.\n\
                         - For cross-compilation: Install MinGW-w64 (x86_64-w64-mingw32-gcc)\n\
                         - For native builds: Install Visual Studio with C++ tools"
                    );
                }
                Ok(selected)
            }
        }
    }

    /// Apply shared cmake options common to both MinGW and MSVC builds
    fn apply_common_cmake_options(
        cmake: CMakeConfig,
        ctx: &BuildContext,
        build_shared: bool,
    ) -> Result<CMakeConfig> {
        let mut cmake = cmake
            .variable("CCGO_BUILD_STATIC", if build_shared { "OFF" } else { "ON" })
            .variable("CCGO_BUILD_SHARED", if build_shared { "ON" } else { "OFF" })
            .variable(
                "CCGO_BUILD_SHARED_LIBS",
                if build_shared { "ON" } else { "OFF" },
            )
            .variable("CCGO_LIB_NAME", ctx.lib_name())
            .jobs(ctx.jobs())
            .verbose(ctx.options.verbose);

        if let Some(cmake_dir) = ctx.ccgo_cmake_dir() {
            cmake = cmake.variable("CCGO_CMAKE_DIR", cmake_dir.display().to_string());
        }

        cmake = cmake.variable(
            "CCGO_CONFIG_PRESET_VISIBILITY",
            ctx.symbol_visibility().to_string(),
        );

        if let Some(deps_map) = ctx.deps_map() {
            cmake = cmake.variable("CCGO_CONFIG_DEPS_MAP", deps_map);
        }

        if let Ok(feature_defines) = ctx.cmake_feature_defines() {
            if !feature_defines.is_empty() {
                cmake = cmake.feature_definitions(&feature_defines);
                if ctx.options.verbose {
                    eprintln!(
                        "    Enabled features: {}",
                        feature_defines.replace(';', ", ")
                    );
                }
            }
        }

        if let Some(cache) = ctx.compiler_cache()? {
            cmake = cmake.compiler_cache(cache);
        }

        let user = ctx.cmake_user_config("windows");
        cmake = cmake
            .user_arguments(user.arguments)
            .user_c_flags(user.c_flags)
            .user_cpp_flags(user.cpp_flags)
            .user_cmake_files(ctx.cmake_user_files("windows"));

        Self::apply_dependency_linkages(cmake, ctx, build_shared)
    }

    fn apply_dependency_linkages(
        cmake: CMakeConfig,
        ctx: &BuildContext,
        build_shared: bool,
    ) -> Result<CMakeConfig> {
        let consumer = if build_shared {
            LinkType::Shared
        } else {
            LinkType::Static
        };
        let linkages = ctx.resolved_dep_linkages("windows", consumer)?;
        let value = linkages
            .iter()
            .map(|(name, linkage)| format!("{name}={linkage}"))
            .collect::<Vec<_>>()
            .join(";");
        Ok(cmake.variable("CCGO_DEPENDENCY_LINKAGES", value))
    }

    /// Build for a specific link type with MinGW for a target architecture
    fn build_with_mingw(&self, ctx: &BuildContext, link_type: &str, arch: &str) -> Result<PathBuf> {
        let mingw_arch = MingwArch::parse(arch)?;
        let mingw = MingwToolchain::detect_for_arch(mingw_arch)?;
        let build_dir = ctx
            .cmake_build_dir
            .join(format!("{}/{}/mingw", link_type, arch));
        let install_dir = build_dir.join("install");
        let build_shared = link_type == "shared";

        let cmake_vars = mingw.cmake_variables_for_arch();

        let mut cmake = CMakeConfig::for_project(ctx, build_dir.clone())?
            .generator("Unix Makefiles")
            .build_type(if ctx.options.release {
                BuildType::RelWithDebInfo
            } else {
                BuildType::Debug
            })
            .install_prefix(install_dir.clone());

        cmake = Self::apply_common_cmake_options(cmake, ctx, build_shared)?;
        cmake = cmake.variable("CCGO_TARGET_ARCH", arch);

        for (name, value) in cmake_vars {
            cmake = cmake.variable(&name, &value);
        }

        cmake.configure_build_install()?;

        // For static builds, merge all module libraries into a single library
        if !build_shared {
            self.merge_module_static_libs_mingw(
                &mingw,
                &build_dir,
                ctx.lib_name(),
                ctx.options.verbose,
            )?;
            self.merge_third_party_static_libs_mingw(
                &mingw,
                &build_dir,
                ctx.lib_name(),
                ctx.options.verbose,
            )?;
        }

        Ok(build_dir)
    }

    /// Build for a specific link type with MSVC for a target architecture.
    /// Supports both native Windows (Visual Studio) and Linux (xwin + clang-cl).
    fn build_with_msvc(&self, ctx: &BuildContext, link_type: &str, arch: &str) -> Result<PathBuf> {
        let config = ctx.config.windows_msvc()?;
        Self::validate_msvc_user_settings(ctx, &config)?;
        let msvc = MsvcToolchain::detect_for_config(arch, &config)?;
        let build_dir = ctx.cmake_build_dir.join(format!(
            "{}/{}/msvc-{}-{}",
            link_type, arch, config.toolset, config.runtime_library
        ));
        let install_dir = build_dir.join("install");
        let build_shared = link_type == "shared";

        let mut cmake = CMakeConfig::for_project(ctx, build_dir.clone())?
            .generator(msvc.cmake_generator())
            .build_type(if ctx.options.release {
                BuildType::RelWithDebInfo
            } else {
                BuildType::Debug
            })
            .install_prefix(install_dir);

        for (name, value) in msvc.cmake_variables() {
            cmake = cmake.variable(&name, &value);
        }

        cmake = cmake
            .variable(
                "CMAKE_GENERATOR_INSTANCE",
                msvc.path().unwrap().display().to_string(),
            )
            .variable("CMAKE_GENERATOR_TOOLSET", &config.toolset)
            .variable("CMAKE_POLICY_DEFAULT_CMP0091", "NEW")
            .variable("CCGO_MSVC_RUNTIME_LIBRARY", &config.runtime_library)
            .variable("CMAKE_MSVC_RUNTIME_LIBRARY", config.cmake_runtime());

        cmake = Self::apply_common_cmake_options(cmake, ctx, build_shared)?;
        cmake = cmake.variable("CCGO_TARGET_ARCH", arch);

        cmake.configure_build_install()?;

        Ok(build_dir)
    }

    fn validate_msvc_user_settings(
        ctx: &BuildContext,
        config: &crate::config::WindowsMsvcConfig,
    ) -> Result<()> {
        let user = ctx.cmake_user_config("windows");
        for arg in &user.arguments {
            if arg.starts_with("-T")
                || arg.starts_with("-G")
                || [
                    "CMAKE_GENERATOR_TOOLSET",
                    "CMAKE_GENERATOR_INSTANCE",
                    "CMAKE_GENERATOR",
                    "CMAKE_MSVC_RUNTIME_LIBRARY",
                    "CCGO_MSVC_RUNTIME_LIBRARY",
                ]
                .iter()
                .any(|name| {
                    arg.starts_with(&format!("-D{name}=")) || arg.starts_with(&format!("-D{name}:"))
                })
            {
                bail!("Configure the MSVC toolset and runtime in [platforms.windows.msvc], not through CMake argument '{}'", arg);
            }
        }
        for flag in user
            .c_flags
            .iter()
            .chain(&user.cpp_flags)
            .flat_map(|flags| flags.split_whitespace())
        {
            if matches!(flag, "/MT" | "/MTd" | "/MD" | "/MDd")
                && flag.trim_end_matches('d') != format!("/{}", config.runtime_library)
            {
                bail!("Compiler flag '{}' conflicts with [platforms.windows.msvc].runtime_library = '{}'", flag, config.runtime_library);
            }
        }
        Ok(())
    }

    /// Scan `lib_dir` and add files with `extension` to `libs`, skipping duplicates by filename
    fn collect_libs_from_dir(
        lib_dir: &Path,
        extension: &str,
        libs: &mut Vec<PathBuf>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(lib_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(ext) = path.extension() {
                    if ext == extension
                        && !libs
                            .iter()
                            .any(|p: &PathBuf| p.file_name() == path.file_name())
                    {
                        libs.push(path);
                    }
                }
            }
        }
        Ok(())
    }

    /// Scan `lib_dir` and add import library files (matching `import_ext` suffix) to `libs`
    fn collect_import_libs_from_dir(
        lib_dir: &Path,
        import_ext: &str,
        libs: &mut Vec<PathBuf>,
    ) -> Result<()> {
        for entry in std::fs::read_dir(lib_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap().to_str().unwrap();
                if name.ends_with(import_ext)
                    && !libs
                        .iter()
                        .any(|p: &PathBuf| p.file_name() == path.file_name())
                {
                    libs.push(path);
                }
            }
        }
        Ok(())
    }

    /// Find library files in build directory
    fn find_libraries(
        &self,
        build_dir: &Path,
        is_shared: bool,
        toolchain: WindowsToolchain,
    ) -> Result<Vec<PathBuf>> {
        let (static_ext, shared_ext) = match toolchain {
            WindowsToolchain::MinGW => ("a", "dll"),
            WindowsToolchain::MSVC => ("lib", "dll"),
        };

        let extension = if is_shared { shared_ext } else { static_ext };
        let mut libs = Vec::new();

        // Prioritize out/ directory (merged library), then fall back to install/lib, lib, bin
        let possible_dirs = [
            build_dir.join("out"),
            build_dir.join("install/lib"),
            build_dir.join("lib"),
            build_dir.join("bin"),
        ];

        for lib_dir in &possible_dirs {
            if !lib_dir.exists() {
                continue;
            }
            Self::collect_libs_from_dir(lib_dir, extension, &mut libs)?;
            if !libs.is_empty() {
                break;
            }
        }

        // For shared libraries, also look for import libraries (.dll.a or .lib)
        if is_shared {
            let import_ext = match toolchain {
                WindowsToolchain::MinGW => "dll.a",
                WindowsToolchain::MSVC => "lib",
            };

            for lib_dir in &[
                build_dir.join("out"),
                build_dir.join("install/lib"),
                build_dir.join("lib"),
            ] {
                if !lib_dir.exists() {
                    continue;
                }
                Self::collect_import_libs_from_dir(lib_dir, import_ext, &mut libs)?;
            }
        }

        Ok(libs)
    }

    /// Build for a specific link type and target architecture
    fn build_link_type(
        &self,
        ctx: &BuildContext,
        link_type: &str,
        arch: &str,
        toolchain: WindowsToolchain,
    ) -> Result<PathBuf> {
        if ctx.options.verbose {
            eprintln!(
                "Building {} library for Windows/{} ({})...",
                link_type,
                arch,
                toolchain.name()
            );
        }

        match toolchain {
            WindowsToolchain::MinGW => self.build_with_mingw(ctx, link_type, arch),
            WindowsToolchain::MSVC => self.build_with_msvc(ctx, link_type, arch),
        }
    }

    /// Add libraries to archive with arch- and toolchain-specific paths
    fn add_libraries_to_archive(
        &self,
        archive: &ArchiveBuilder,
        build_dir: &Path,
        link_type: &str,
        arch: &str,
        is_shared: bool,
        toolchain: WindowsToolchain,
    ) -> Result<()> {
        let libs = self.find_libraries(build_dir, is_shared, toolchain)?;

        for lib in &libs {
            let lib_name = lib.file_name().unwrap().to_str().unwrap();
            // Group architectures by toolchain so consumers can copy one compiler's libraries.
            let dest = format!(
                "lib/{}/{}/{}/{}/{}",
                self.platform_name(),
                link_type,
                toolchain.name(),
                arch,
                lib_name
            );
            archive.add_file(lib, &dest)?;
        }

        Ok(())
    }

    /// Run `cmake -S … -B … -G …` and return the exit status
    fn run_cmake_configure(ctx: &BuildContext, build_dir: &Path, generator: &str) -> Result<()> {
        use std::process::Command;

        let mut cmake_cmd = Command::new("cmake");
        cmake_cmd
            .arg("-S")
            .arg(&ctx.project_root)
            .arg("-B")
            .arg(build_dir)
            .arg("-G")
            .arg(generator)
            .arg("-DCMAKE_EXPORT_COMPILE_COMMANDS=ON");

        if let Some(cmake_dir) = ctx.ccgo_cmake_dir() {
            cmake_cmd.arg(format!("-DCCGO_CMAKE_DIR={}", cmake_dir.display()));
        }

        cmake_cmd.arg(format!("-DCCGO_LIB_NAME={}", ctx.lib_name()));

        for (name, value) in ctx.dependency_cmake_vars()? {
            cmake_cmd.arg(format!("-D{}={}", name, value));
        }

        if generator.starts_with("Visual Studio") {
            let config = ctx.config.windows_msvc()?;
            Self::validate_msvc_user_settings(ctx, &config)?;
            let msvc = MsvcToolchain::detect_for_config("x86_64", &config)?;
            cmake_cmd
                .arg(format!(
                    "-DCMAKE_GENERATOR_INSTANCE={}",
                    msvc.path().unwrap().display()
                ))
                .arg("-T")
                .arg(&config.toolset)
                .arg("-DCMAKE_POLICY_DEFAULT_CMP0091=NEW")
                .arg(format!(
                    "-DCCGO_MSVC_RUNTIME_LIBRARY={}",
                    config.runtime_library
                ))
                .arg(format!(
                    "-DCMAKE_MSVC_RUNTIME_LIBRARY={}",
                    config.cmake_runtime()
                ));
        }

        if ctx.options.verbose {
            eprintln!("CMake configure: {:?}", cmake_cmd);
        }

        let status = cmake_cmd
            .status()
            .context("Failed to run CMake configure")?;
        if !status.success() {
            bail!("CMake configure failed");
        }

        Ok(())
    }

    /// Print the location of generated IDE project files
    fn report_project_files(ctx: &BuildContext, build_dir: &Path) {
        let sln_file = build_dir.join(format!("{}.sln", ctx.lib_name()));
        let workspace_file = build_dir.join(format!("{}.workspace", ctx.lib_name()));

        if sln_file.exists() {
            eprintln!(
                "\n✓ Visual Studio solution generated: {}",
                sln_file.display()
            );

            #[cfg(target_os = "windows")]
            {
                let _ = std::process::Command::new("cmd")
                    .args(["/C", "start", ""])
                    .arg(&sln_file)
                    .status();
            }
        } else if workspace_file.exists() {
            eprintln!(
                "\n✓ CodeLite workspace generated: {}",
                workspace_file.display()
            );
        } else {
            eprintln!(
                "\n✓ IDE project files generated in: {}",
                build_dir.display()
            );
        }

        let compile_commands = build_dir.join("compile_commands.json");
        if compile_commands.exists() {
            eprintln!("   compile_commands.json: {}", compile_commands.display());
        }
    }

    /// Generate Visual Studio IDE project for Windows
    pub fn generate_ide_project(&self, ctx: &BuildContext) -> Result<BuildResult> {
        let build_dir = ctx.cmake_build_dir.join("ide_project");

        // Clean build directory
        if build_dir.exists() {
            std::fs::remove_dir_all(&build_dir)
                .with_context(|| format!("Failed to clean {}", build_dir.display()))?;
        }

        // Create build directory
        std::fs::create_dir_all(&build_dir)
            .with_context(|| format!("Failed to create {}", build_dir.display()))?;

        // Determine generator from the selected toolchain. When several are
        // available (`all`), prefer Visual Studio as before.
        let toolchains = Self::selected_toolchains(&ctx.options)?;
        let msvc;
        let (generator, toolchain_name) = if toolchains.contains(&WindowsToolchain::MSVC) {
            msvc = MsvcToolchain::detect_for_config("x86_64", &ctx.config.windows_msvc()?)?;
            (msvc.cmake_generator(), "MSVC")
        } else {
            ("CodeLite - MinGW Makefiles", "MinGW")
        };

        eprintln!(
            "Generating {} project for Windows in {}...",
            toolchain_name,
            build_dir.display()
        );

        Self::run_cmake_configure(ctx, &build_dir, generator)?;
        Self::report_project_files(ctx, &build_dir);

        Ok(BuildResult {
            sdk_archive: build_dir,
            symbols_archive: None,
            aar_archive: None,
            duration_secs: 0.0,
            architectures: vec![],
        })
    }

    /// Strip shared libraries (MinGW only)
    fn strip_libraries(
        &self,
        mingw: &MingwToolchain,
        build_dir: &Path,
        verbose: bool,
    ) -> Result<()> {
        let strip_path = mingw.strip_path();
        let libs = self.find_libraries(build_dir, true, WindowsToolchain::MinGW)?;

        for lib in libs {
            // Only strip DLLs
            if let Some(ext) = lib.extension() {
                if ext == "dll" {
                    if verbose {
                        eprintln!("  Stripping {}...", lib.display());
                    }

                    let status = std::process::Command::new(&strip_path)
                        .arg("--strip-unneeded")
                        .arg(&lib)
                        .status()
                        .with_context(|| format!("Failed to strip {}", lib.display()))?;

                    if !status.success() && verbose {
                        eprintln!("Warning: Failed to strip {}", lib.display());
                    }
                }
            }
        }

        Ok(())
    }

    /// Validate the MinGW toolchain and optionally print its version
    fn validate_mingw_toolchain(verbose: bool) -> Result<()> {
        let mingw = MingwToolchain::detect()?;
        mingw.validate()?;
        if verbose {
            eprintln!(
                "Using MinGW-w64 {} at {}",
                mingw.version(),
                mingw.path().unwrap().display()
            );
        }
        Ok(())
    }

    /// Validate the MSVC toolchain and optionally print its version
    fn validate_msvc_toolchain(ctx: &BuildContext) -> Result<()> {
        let msvc = MsvcToolchain::detect_for_config("x86_64", &ctx.config.windows_msvc()?)?;
        msvc.validate()?;
        if ctx.options.verbose {
            eprintln!(
                "Using MSVC {} at {}",
                msvc.version(),
                msvc.path().unwrap().display()
            );
        }
        Ok(())
    }

    /// Build and archive the static link type for a specific architecture
    fn build_and_archive_static(
        &self,
        ctx: &BuildContext,
        archive: &ArchiveBuilder,
        arch: &str,
        toolchain: WindowsToolchain,
        symbols: &mut WindowsSymbols,
    ) -> Result<()> {
        let build_dir = self.build_link_type(ctx, "static", arch, toolchain)?;
        if toolchain == WindowsToolchain::MSVC {
            symbols.collect_pdbs(&build_dir, arch, "static")?;
        }
        self.add_libraries_to_archive(archive, &build_dir, "static", arch, false, toolchain)
    }

    /// Build and archive the shared link type for a specific architecture, stripping when appropriate
    fn build_and_archive_shared(
        &self,
        ctx: &BuildContext,
        archive: &ArchiveBuilder,
        arch: &str,
        toolchain: WindowsToolchain,
        symbols: &mut WindowsSymbols,
    ) -> Result<()> {
        let build_dir = self.build_link_type(ctx, "shared", arch, toolchain)?;

        match toolchain {
            WindowsToolchain::MSVC => symbols.collect_pdbs(&build_dir, arch, "shared")?,
            WindowsToolchain::MinGW => {
                symbols.collect_dlls(&self.find_libraries(&build_dir, true, toolchain)?, arch)?;
            }
        }

        // Strip shared libraries for release builds (MinGW only)
        if ctx.options.release && toolchain == WindowsToolchain::MinGW {
            if ctx.options.verbose {
                eprintln!("Stripping shared libraries...");
            }
            let mingw_arch = MingwArch::parse(arch)?;
            let mingw = MingwToolchain::detect_for_arch(mingw_arch)?;
            self.strip_libraries(&mingw, &build_dir, ctx.options.verbose)?;
        }

        self.add_libraries_to_archive(archive, &build_dir, "shared", arch, true, toolchain)
    }

    fn build_arch(
        &self,
        ctx: &BuildContext,
        archive: &ArchiveBuilder,
        arch: &str,
        toolchain: WindowsToolchain,
        symbols: &mut WindowsSymbols,
    ) -> Result<()> {
        if ctx.options.verbose {
            eprintln!("Building for arch: {}", arch);
        }

        if matches!(ctx.options.link_type, LinkType::Static | LinkType::All) {
            self.build_and_archive_static(ctx, archive, arch, toolchain, symbols)?;
        }

        if matches!(ctx.options.link_type, LinkType::Shared | LinkType::All) {
            self.build_and_archive_shared(ctx, archive, arch, toolchain, symbols)?;
        }
        Ok(())
    }

    /// Add include files from the project's include directory into the archive
    fn add_include_files(ctx: &BuildContext, archive: &ArchiveBuilder) -> Result<()> {
        let include_source = ctx.include_source_dir();
        if include_source.exists() {
            let include_path = get_unified_include_path(ctx.lib_name(), &include_source);
            archive.add_directory(&include_source, &include_path)?;
            if ctx.options.verbose {
                eprintln!(
                    "Added include files from {} to {}",
                    include_source.display(),
                    include_path
                );
            }
        }
        Ok(())
    }

    fn add_msvc_metadata(ctx: &BuildContext, archive: &ArchiveBuilder, has_msvc: bool) -> Result<()> {
        if has_msvc {
            crate::builder::materialize::write_msvc_artifacts(
                archive.staging_dir(), &ctx.config.windows_msvc()?, ctx.options.release)?;
        }

        Ok(())
    }

    /// Remove a list of directories if they exist, surfacing errors with context
    fn remove_dirs_if_exist(dirs: &[PathBuf]) -> Result<()> {
        for dir in dirs {
            if dir.exists() {
                std::fs::remove_dir_all(dir)
                    .with_context(|| format!("Failed to clean {}", dir.display()))?;
            }
        }
        Ok(())
    }
}

fn resolve_arches(ctx: &BuildContext) -> Vec<String> {
    if ctx.options.architectures.is_empty() {
        vec!["x86_64".to_string(), "aarch64".to_string()]
    } else {
        ctx.options.architectures.clone()
    }
}

impl PlatformBuilder for WindowsBuilder {
    fn platform_name(&self) -> &str {
        "windows"
    }

    fn default_architectures(&self) -> Vec<String> {
        vec!["x86_64".to_string(), "aarch64".to_string()]
    }

    fn validate_prerequisites(&self, ctx: &BuildContext) -> Result<()> {
        // Check for CMake
        if !crate::builder::cmake::is_cmake_available() {
            bail!("CMake is required for Windows builds. Please install CMake.");
        }

        let toolchains = Self::selected_toolchains(&ctx.options)?;

        for toolchain in &toolchains {
            match toolchain {
                WindowsToolchain::MinGW => Self::validate_mingw_toolchain(ctx.options.verbose)?,
                WindowsToolchain::MSVC => Self::validate_msvc_toolchain(ctx)?,
            }
        }
        Ok(())
    }

    fn build(&self, ctx: &BuildContext) -> Result<BuildResult> {
        if ctx.options.ide_project {
            return self.generate_ide_project(ctx);
        }

        let start = Instant::now();
        self.validate_prerequisites(ctx)?;

        let toolchains = Self::selected_toolchains(&ctx.options)?;

        if ctx.options.verbose {
            eprintln!("Building {} for Windows...", ctx.lib_name());
        }

        ctx.materialize_source_deps(self.platform_name())?;
        std::fs::create_dir_all(&ctx.output_dir)?;

        let archive = ctx.archive_builder("windows", "")?;
        let has_msvc = toolchains.contains(&WindowsToolchain::MSVC);

        let mut symbols = WindowsSymbols::new()?;
        let arches = resolve_arches(ctx);
        let link_type_str = ctx.options.link_type.to_string();

        for toolchain in toolchains {
            for arch in &arches {
                self.build_arch(ctx, &archive, arch, toolchain, &mut symbols)?;
            }
        }

        Self::add_include_files(ctx, &archive)?;

        Self::add_msvc_metadata(ctx, &archive, has_msvc)?;

        let sdk_archive = archive.create_sdk_archive(&arches, &link_type_str)?;

        let symbols_archive = symbols.finish(&archive)?;
        let duration = start.elapsed();

        if ctx.options.verbose {
            eprintln!(
                "Windows build completed in {:.2}s: {}",
                duration.as_secs_f64(),
                sdk_archive.display()
            );
        }

        Ok(BuildResult {
            sdk_archive,
            symbols_archive,
            aar_archive: None,
            duration_secs: duration.as_secs_f64(),
            architectures: arches,
        })
    }

    fn clean(&self, ctx: &BuildContext) -> Result<()> {
        // Clean all profile variants under ccgo_build/
        crate::utils::paths::clean_ccgo_build_platform(&ctx.ccgo_build_root, "windows")?;

        // Clean old cmake_build/ structure for backwards compatibility with Python ccgo
        let old_build_dirs = [
            ctx.project_root.join("cmake_build/Windows"),
            ctx.project_root.join("cmake_build/windows"),
        ];
        Self::remove_dirs_if_exist(&old_build_dirs)?;

        // Clean target directories
        let target_dirs = [
            ctx.project_root.join("target/release/windows"),
            ctx.project_root.join("target/debug/windows"),
            ctx.project_root.join("target/release/Windows"),
            ctx.project_root.join("target/debug/Windows"),
            ctx.project_root.join("target/windows"),
            ctx.project_root.join("target/Windows"),
        ];
        Self::remove_dirs_if_exist(&target_dirs)?;

        Ok(())
    }
}

impl Default for WindowsBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod metadata_tests {
    use super::*;
    use crate::commands::build::BuildTarget;
    use crate::config::CcgoConfig;

    #[test]
    fn sdk_groups_all_architectures_under_each_toolchain() {
        let temp = tempfile::tempdir().unwrap();
        let archive = ArchiveBuilder::new(
            "probe",
            "1.0.0",
            "",
            true,
            "windows",
            temp.path().join("sdk"),
        )
        .unwrap();
        let builder = WindowsBuilder::new();
        let mut expected = Vec::new();
        for toolchain in [WindowsToolchain::MSVC, WindowsToolchain::MinGW] {
            for arch in ["x86_64", "aarch64"] {
                for link_type in ["static", "shared"] {
                    let shared = link_type == "shared";
                    let extension = if shared {
                        "dll"
                    } else if toolchain == WindowsToolchain::MSVC {
                        "lib"
                    } else {
                        "a"
                    };
                    let build = temp
                        .path()
                        .join("build")
                        .join(link_type)
                        .join(arch)
                        .join(toolchain.name());
                    std::fs::create_dir_all(build.join("out")).unwrap();
                    let name = format!("probe.{extension}");
                    std::fs::write(build.join("out").join(&name), arch).unwrap();
                    builder
                        .add_libraries_to_archive(
                            &archive, &build, link_type, arch, shared, toolchain,
                        )
                        .unwrap();
                    expected.push(format!(
                        "lib/windows/{link_type}/{}/{arch}/{name}",
                        toolchain.name()
                    ));
                    assert!(!archive
                        .staging_dir()
                        .join(format!("lib/windows/{link_type}/{arch}"))
                        .exists());
                }
            }
        }
        let sdk = archive
            .create_sdk_archive(&["x86_64".into(), "aarch64".into()], "all")
            .unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(sdk).unwrap()).unwrap();
        for name in expected {
            assert!(zip.by_name(&name).is_ok(), "Missing {name}");
        }
    }

    #[test]
    fn msvc_metadata_stays_inside_the_sdk_archive() {
        let temp = tempfile::tempdir().unwrap();
        let config = CcgoConfig::parse("[package]\nname='probe'\nversion='1.0.0'\n").unwrap();
        let ctx = BuildContext::new(
            temp.path().to_path_buf(),
            config,
            BuildOptions {
                target: BuildTarget::Windows,
                ..Default::default()
            },
        );
        let archive = ArchiveBuilder::new(
            "probe",
            "1.0.0",
            "",
            true,
            "windows",
            ctx.output_dir.clone(),
        )
        .unwrap();
        WindowsBuilder::add_msvc_metadata(&ctx, &archive, false).unwrap();
        assert!(!archive.staging_dir().join("lib").exists());
        WindowsBuilder::add_msvc_metadata(&ctx, &archive, true).unwrap();
        let metadata: serde_json::Value = serde_json::from_slice(
            &std::fs::read(archive.staging_dir().join("lib/windows/msvc.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata["toolset"], "v142");
        assert_eq!(metadata["runtime_library"], "MT");
        let sdk = archive
            .create_sdk_archive(&["x86_64".into()], "static")
            .unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(sdk).unwrap()).unwrap();
        assert!(zip.by_name("lib/windows/msvc.json").is_ok());
        assert!(!ctx.output_dir.join("lib").exists());
    }
}
