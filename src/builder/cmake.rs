//! CMake configuration and execution
//!
//! This module handles invoking CMake for configure, build, and install steps.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

/// CMake build type
#[derive(Debug, Clone, Copy, Default)]
pub enum BuildType {
    Debug,
    #[default]
    Release,
    RelWithDebInfo,
    MinSizeRel,
}

impl std::fmt::Display for BuildType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildType::Debug => write!(f, "Debug"),
            BuildType::Release => write!(f, "Release"),
            BuildType::RelWithDebInfo => write!(f, "RelWithDebInfo"),
            BuildType::MinSizeRel => write!(f, "MinSizeRel"),
        }
    }
}

/// CMake configuration builder
#[derive(Debug, Default)]
pub struct CMakeConfig {
    timings: super::timing::BuildTimings,
    timing_label: String,
    /// Source directory (where CMakeLists.txt is located)
    source_dir: PathBuf,
    /// Build directory
    build_dir: PathBuf,
    /// Install prefix
    install_prefix: Option<PathBuf>,
    /// Build type
    build_type: BuildType,
    /// CMake variables (-D options)
    variables: Vec<(String, String)>,
    /// CMake cache variables (-D with type)
    cache_variables: Vec<(String, String, String)>,
    /// Generator (e.g., "Ninja", "Unix Makefiles")
    generator: Option<String>,
    /// Toolchain file
    toolchain_file: Option<PathBuf>,
    /// Number of parallel jobs
    jobs: Option<usize>,
    /// Verbose output
    verbose: bool,
    /// Compile definitions to add
    compile_definitions: Vec<String>,
    /// Compiler cache configuration
    compiler_cache: Option<super::cache::CacheConfig>,
    /// User-specified raw cmake arguments (from [build.cmake] / [platforms.X.build.cmake])
    user_arguments: Vec<String>,
    /// User-specified extra C compiler flags
    user_c_flags: Vec<String>,
    /// User-specified extra C++ compiler flags
    user_cpp_flags: Vec<String>,
    /// Explicit cmake script files from [build].cmake_file / [platforms.X.build].cmake_file.
    /// None = auto-discover; Some(vec![]) = suppress; Some(paths) = include these files.
    user_cmake_files: Option<Vec<PathBuf>>,
    upstream: bool,
    directory_options: Vec<crate::config::DirectoryOptions>,
    project_root: PathBuf,
    link_settings: LinkSettings,
}

#[derive(Debug, Default)]
struct LinkSettings {
    libraries: Vec<String>,
    options: Vec<String>,
    frameworks: Vec<String>,
}

impl LinkSettings {
    fn is_empty(&self) -> bool {
        self.libraries.is_empty() && self.options.is_empty() && self.frameworks.is_empty()
    }

    fn append_script(&self, script: &mut String, shared_flags: &str) -> Result<()> {
        if self.is_empty() && shared_flags.is_empty() {
            return Ok(());
        }
        script.push_str(&format!(
            "set(CCGO_CMAKE_SHARED_LINKER_FLAGS {})\n",
            cmake_literal(shared_flags)
        ));
        script.push_str(include_str!("link_settings.cmake"));
        for (name, values) in [
            ("libraries", &self.libraries),
            ("options", &self.options),
            ("frameworks", &self.frameworks),
        ] {
            script.push_str(&format!("set(_ccgo_link_{name})\n"));
            for value in values {
                if value.is_empty() || value.contains(';') {
                    bail!("CMake link {name} entries must be nonempty and cannot contain ';'");
                }
                script.push_str(&format!(
                    "list(APPEND _ccgo_link_{name} {})\n",
                    cmake_literal(value)
                ));
            }
        }
        script.push_str("cmake_language(DEFER DIRECTORY \"${CMAKE_SOURCE_DIR}\" CALL _ccgo_apply_link_settings)\n");
        Ok(())
    }
}

impl CMakeConfig {
    /// Adapt an upstream library without adding files to its source tree.
    pub fn for_project(ctx: &super::BuildContext, build_dir: PathBuf) -> Result<Self> {
        let label = build_dir
            .strip_prefix(&ctx.ccgo_build_root)
            .unwrap_or(&build_dir)
            .display()
            .to_string();
        let mut cmake = Self::for_project_inner(ctx, build_dir)?;
        cmake.timings = ctx.timings.clone();
        cmake.timing_label = label;
        Ok(cmake)
    }

    fn for_project_inner(ctx: &super::BuildContext, build_dir: PathBuf) -> Result<Self> {
        let platform = ctx.options.target.to_string().to_lowercase();
        let config = ctx.cmake_user_config(&platform);
        let link_settings = LinkSettings {
            libraries: config.link_libraries,
            options: config.link_options,
            frameworks: config.frameworks,
        };
        // Select the current effective dependency/vendor roots so
        // find_ccgo_dependencies() scans exactly the effective set.
        let dep_vars = ctx.dependency_cmake_vars()?;
        let Some(source) = config.source_dir else {
            let mut cmake = Self::new(ctx.project_root.clone(), build_dir)
                .directory_options(ctx.project_root.clone(), config.directory_options);
            cmake.link_settings = link_settings;
            cmake = cmake.variables(dep_vars);
            return Ok(cmake);
        };
        let mut cmake = Self::new(build_dir.join("ccgo-adapter"), build_dir)
            .variable(
                "CCGO_UPSTREAM_SOURCE",
                ctx.project_root.join(source).to_string_lossy(),
            )
            .variable("CCGO_UPSTREAM_TARGET", config.target.unwrap_or_default())
            .variable("CCGO_UPSTREAM_NAME", ctx.lib_name())
            .variable(
                "CCGO_UPSTREAM_INCLUDE",
                config
                    .install_include_dir
                    .unwrap_or_else(|| "include".into()),
            )
            .variable(
                "CCGO_HEADER_STAGE",
                ctx.cmake_build_dir
                    .join("upstream-include")
                    .to_string_lossy(),
            )
            .variable("CCGO_PROJECT_ROOT", ctx.project_root.to_string_lossy())
            .user_cmake_files(ctx.cmake_user_files(&platform));
        cmake.link_settings = link_settings;
        cmake.directory_options = config.directory_options;
        cmake.project_root = ctx.project_root.clone();
        cmake.upstream = true;
        cmake = cmake.variables(dep_vars);
        Ok(cmake)
    }

    /// Create a new CMake configuration
    pub fn new(source_dir: PathBuf, build_dir: PathBuf) -> Self {
        Self {
            source_dir,
            build_dir,
            build_type: BuildType::Release,
            ..Default::default()
        }
    }

    fn directory_options(
        mut self,
        root: PathBuf,
        rules: Vec<crate::config::DirectoryOptions>,
    ) -> Self {
        self.project_root = root;
        self.directory_options = rules;
        self
    }

    fn prepare_target_settings(&self, cmd: &mut Command) -> Result<()> {
        let hook = self.build_dir.join("ccgo-directory-options.cmake");
        let shared_flags =
            cmake_command_definition(cmd, "CMAKE_SHARED_LINKER_FLAGS").unwrap_or_default();
        let has_settings = !self.directory_options.is_empty()
            || !self.link_settings.is_empty()
            || !shared_flags.is_empty();
        if !has_settings && !hook.exists() {
            return Ok(());
        }
        // Keep writing an empty hook after rules are removed, including on reconfigure.
        let mut script = String::new();
        if has_settings {
            script.push_str("include_guard(GLOBAL)\nif(CMAKE_VERSION VERSION_LESS 3.19)\n message(FATAL_ERROR \"ccgo directory/link settings require CMake 3.19+\")\nendif()\n");
            script.push_str(include_str!("directory_options.cmake"));
        }
        for (index, rule) in self.directory_options.iter().enumerate() {
            self.append_directory_rule(&mut script, index, rule)?;
        }
        if !self.directory_options.is_empty() {
            script.push_str(&format!("set(_ccgo_rule_count {})\ncmake_language(DEFER DIRECTORY \"${{CMAKE_SOURCE_DIR}}\" CALL _ccgo_apply_directory_options)\n", self.directory_options.len()));
        }
        self.link_settings
            .append_script(&mut script, &shared_flags)?;
        // Wrap existing includes rather than passing a list (older CMake expects one file).
        let mut includes = String::new();
        for arg in cmd.get_args() {
            if let Some((key, value)) = arg.to_str().and_then(|s| s.split_once('=')) {
                if key.split(':').next() == Some("-DCMAKE_PROJECT_INCLUDE") {
                    includes.clear();
                    for file in value.split(';').filter(|s| !s.is_empty()) {
                        if std::path::Path::new(file) != hook {
                            includes.push_str(&format!("include({})\n", cmake_literal(file)));
                        }
                    }
                }
            }
        }
        std::fs::write(&hook, format!("{includes}{script}"))?;
        cmd.arg(format!(
            "-DCMAKE_PROJECT_INCLUDE:FILEPATH={}",
            hook.display()
        ));
        Ok(())
    }

    fn append_directory_rule(
        &self,
        script: &mut String,
        index: usize,
        rule: &crate::config::DirectoryOptions,
    ) -> Result<()> {
        let relative = std::path::Path::new(&rule.path);
        if rule.path.is_empty()
            || relative.is_absolute()
            || relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            bail!(
                "directory_options.path must be a nonempty project-relative path without '..': {}",
                rule.path
            );
        }
        let path = self.project_root.join(relative);
        if !path.is_dir() {
            bail!(
                "directory_options directory does not exist: {}",
                path.display()
            );
        }
        let path = path.canonicalize()?;
        script.push_str(&format!(
            "set(_ccgo_rule_{index}_path {})\nset(_ccgo_rule_{index}_recursive {})\n",
            cmake_literal(&path.to_string_lossy().replace('\\', "/")),
            if rule.recursive { "TRUE" } else { "FALSE" }
        ));
        for (language, flags) in [("C", &rule.c_flags), ("CXX", &rule.cpp_flags)] {
            script.push_str(&format!("set(_ccgo_rule_{index}_{language})\n"));
            for flag in flags {
                if flag.contains(';') || flag.contains("$<") || flag.contains('>') {
                    bail!(
                        "directory_options flags cannot contain ';', '>' or generator expressions"
                    );
                }
                script.push_str(&format!(
                    "list(APPEND _ccgo_rule_{index}_{language} {})\n",
                    cmake_literal(flag)
                ));
            }
        }
        Ok(())
    }

    /// Set the build type
    pub fn build_type(mut self, build_type: BuildType) -> Self {
        self.build_type = build_type;
        self
    }

    /// Set the install prefix
    pub fn install_prefix(mut self, prefix: PathBuf) -> Self {
        self.install_prefix = Some(prefix);
        self
    }

    /// Set a CMake variable
    pub fn variable(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.variables.push((name.into(), value.into()));
        self
    }

    /// Set multiple CMake variables
    pub fn variables(mut self, vars: Vec<(String, String)>) -> Self {
        self.variables.extend(vars);
        self
    }

    /// Set a cache variable with type
    pub fn cache_variable(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
        var_type: impl Into<String>,
    ) -> Self {
        self.cache_variables
            .push((name.into(), value.into(), var_type.into()));
        self
    }

    /// Set the generator
    pub fn generator(mut self, generator: impl Into<String>) -> Self {
        self.generator = Some(generator.into());
        self
    }

    /// Set the toolchain file
    pub fn toolchain_file(mut self, path: PathBuf) -> Self {
        self.toolchain_file = Some(path);
        self
    }

    /// Set number of parallel jobs
    pub fn jobs(mut self, jobs: usize) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// Enable verbose output
    pub fn verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    /// Add a compile definition
    pub fn compile_definition(mut self, definition: impl Into<String>) -> Self {
        self.compile_definitions.push(definition.into());
        self
    }

    /// Add multiple compile definitions
    pub fn compile_definitions(mut self, definitions: Vec<String>) -> Self {
        self.compile_definitions.extend(definitions);
        self
    }

    /// Add feature-based compile definitions from a semicolon-separated string
    ///
    /// This is used to pass feature flags from BuildContext to CMake.
    /// Example input: "CCGO_FEATURE_NETWORKING;CCGO_FEATURE_ADVANCED"
    pub fn feature_definitions(mut self, features_str: &str) -> Self {
        if !features_str.is_empty() {
            for def in features_str.split(';') {
                if !def.is_empty() {
                    self.compile_definitions.push(def.to_string());
                }
            }
        }
        self
    }

    /// Apply resolved project feature definitions without changing other settings.
    pub fn project_features(mut self, ctx: &super::BuildContext) -> Self {
        if let Ok(definitions) = ctx.cmake_feature_defines() {
            if !definitions.is_empty() {
                self = self.feature_definitions(&definitions);
                if ctx.options.verbose {
                    eprintln!("    Enabled features: {}", definitions.replace(';', ", "));
                }
            }
        }
        self
    }

    /// Set compiler cache configuration (ccache, sccache)
    pub fn compiler_cache(mut self, cache: super::cache::CacheConfig) -> Self {
        self.compiler_cache = Some(cache);
        self
    }

    /// Append user-specified raw cmake arguments (from CCGO.toml `[build.cmake].arguments`).
    pub fn user_arguments(mut self, args: Vec<String>) -> Self {
        self.user_arguments.extend(args);
        self
    }

    /// Append user-specified C compiler flags (from CCGO.toml `[build.cmake].c_flags`).
    pub fn user_c_flags(mut self, flags: Vec<String>) -> Self {
        self.user_c_flags.extend(flags);
        self
    }

    /// Append user-specified C++ compiler flags (from CCGO.toml `[build.cmake].cpp_flags`).
    pub fn user_cpp_flags(mut self, flags: Vec<String>) -> Self {
        self.user_cpp_flags.extend(flags);
        self
    }

    /// Set explicit cmake file list from CCGO.toml `[build].cmake_file`.
    /// `None` = auto-discover; `Some(vec![])` = suppress; `Some(paths)` = use these files.
    pub fn user_cmake_files(mut self, files: Option<Vec<PathBuf>>) -> Self {
        self.user_cmake_files = files;
        self
    }

    /// Find CMake executable
    fn find_cmake() -> Result<PathBuf> {
        which::which("cmake").context("CMake not found. Please install CMake and add it to PATH.")
    }

    fn prepare_upstream_adapter(&self) -> Result<()> {
        if self.upstream {
            std::fs::create_dir_all(&self.source_dir)?;
            for (name, contents) in [
                ("CMakeLists.txt", include_str!("upstream/CMakeLists.txt")),
                ("merge.cmake", include_str!("upstream/merge.cmake")),
                (
                    "headers.cmake.in",
                    include_str!("upstream/headers.cmake.in"),
                ),
            ] {
                let path = self.source_dir.join(name);
                if std::fs::read_to_string(&path).ok().as_deref() != Some(contents) {
                    std::fs::write(path, contents)?;
                }
            }
        }

        Ok(())
    }

    fn has_user_settings(&self) -> bool {
        !self.user_arguments.is_empty()
            || !self.user_c_flags.is_empty()
            || !self.user_cpp_flags.is_empty()
            || self.user_cmake_files.is_some()
            || !self.directory_options.is_empty()
            || !self.link_settings.is_empty()
    }

    fn print_user_settings(&self) {
        if self.has_user_settings() {
            println!("   📋 Custom CMake settings from CCGO.toml:");
            if !self.user_arguments.is_empty() {
                println!("      arguments : [{}]", self.user_arguments.join(", "));
            }
            if !self.user_c_flags.is_empty() {
                println!("      c_flags   : [{}]", self.user_c_flags.join(", "));
            }
            if !self.user_cpp_flags.is_empty() {
                println!("      cpp_flags : [{}]", self.user_cpp_flags.join(", "));
            }
            if !self.link_settings.is_empty() {
                println!("      link_libraries: {:?}", self.link_settings.libraries);
                println!("      link_options: {:?}", self.link_settings.options);
                println!("      frameworks: {:?}", self.link_settings.frameworks);
            }
            for rule in &self.directory_options {
                println!(
                    "      directory : {} (recursive={}), c_flags={:?}, cpp_flags={:?}",
                    rule.path, rule.recursive, rule.c_flags, rule.cpp_flags
                );
            }
            if let Some(files) = &self.user_cmake_files {
                if files.is_empty() {
                    println!("      cmake_file: (suppressed)");
                } else {
                    for f in files {
                        println!("      cmake_file: {}", f.display());
                    }
                }
            }
        }
    }

    fn apply_user_settings(&self, cmd: &mut Command) {
        for arg in &self.user_arguments {
            cmd.arg(arg);
        }
        if !self.user_c_flags.is_empty() {
            cmd.arg(format!(
                "-DCMAKE_C_FLAGS:STRING={}",
                self.user_c_flags.join(" ")
            ));
        }
        if !self.user_cpp_flags.is_empty() {
            cmd.arg(format!(
                "-DCMAKE_CXX_FLAGS:STRING={}",
                self.user_cpp_flags.join(" ")
            ));
        }
        if let Some(files) = &self.user_cmake_files {
            let list = files
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(";");
            cmd.arg(format!("-DCCGO_USER_CMAKE_FILES={}", list));
        }
    }

    fn apply_build_settings(&self, cmd: &mut Command) {
        // Install prefix
        if let Some(prefix) = &self.install_prefix {
            cmd.arg(format!("-DCMAKE_INSTALL_PREFIX={}", prefix.display()));
        }

        // Generator
        if let Some(generator) = &self.generator {
            cmd.arg("-G").arg(generator);
        }

        // Toolchain file
        if let Some(toolchain) = &self.toolchain_file {
            cmd.arg(format!("-DCMAKE_TOOLCHAIN_FILE={}", toolchain.display()));
        }

        // Variables
        for (name, value) in &self.variables {
            cmd.arg(format!("-D{}={}", name, value));
        }

        // Cache variables with type
        for (name, value, var_type) in &self.cache_variables {
            cmd.arg(format!("-D{}:{}={}", name, var_type, value));
        }

        // Compiler cache (ccache/sccache)
        if let Some(cache) = &self.compiler_cache {
            if cache.is_enabled() {
                // Print cache info
                println!(
                    "   🚀 Using {} for compilation caching",
                    cache.cache_type().name()
                );
            }
            // Include empty values to clear launchers retained by CMakeCache.
            for (name, value) in cache.cmake_variables() {
                cmd.arg(format!("-D{}={}", name, value));
            }
        }

        // Add compile definitions (for features)
        if !self.compile_definitions.is_empty() {
            // Pass as CCGO_FEATURE_DEFINITIONS which CMake can use
            let definitions = self.compile_definitions.join(";");
            cmd.arg(format!("-DCCGO_FEATURE_DEFINITIONS={}", definitions));
        }
    }

    /// Run CMake configure step
    pub fn configure(&self) -> Result<()> {
        let _timing = self.timings.stage(format!("{} / configure", self.timing_label));
        let cmake = Self::find_cmake()?;

        self.prepare_upstream_adapter()?;

        // Create build directory if it doesn't exist
        std::fs::create_dir_all(&self.build_dir)
            .context("Failed to create CMake build directory")?;

        let mut cmd = Command::new(&cmake);
        cmd.current_dir(&self.build_dir);

        // Source directory
        cmd.arg("-S").arg(&self.source_dir);
        cmd.arg("-B").arg(&self.build_dir);

        // Build type
        cmd.arg(format!("-DCMAKE_BUILD_TYPE={}", self.build_type));

        self.apply_build_settings(&mut cmd);

        // User-specified flags from [build.cmake] / [platforms.X.build.cmake].
        // Emitted last so they can override earlier -D settings.
        //
        // Print a visible summary so the user can confirm their CCGO.toml
        // cmake settings were picked up.
        self.print_user_settings();
        self.apply_user_settings(&mut cmd);
        self.prepare_target_settings(&mut cmd)?;

        if self.verbose {
            eprintln!("Running: {:?}", cmd);
        }

        let status = cmd
            .stdin(Stdio::null())
            .status()
            .context("Failed to run CMake configure")?;

        if !status.success() {
            bail!("CMake configure failed with exit code: {:?}", status.code());
        }

        Ok(())
    }

    /// Run CMake build step
    pub fn build(&self) -> Result<()> {
        let _timing = self.timings.stage(format!("{} / build", self.timing_label));
        let cmake = Self::find_cmake()?;

        let mut cmd = Command::new(&cmake);
        cmd.arg("--build").arg(&self.build_dir);
        if self.upstream {
            cmd.arg("--target").arg("ccgo_upstream");
        }

        // Add config for multi-config generators (Windows).
        // Visual Studio ignores CMAKE_BUILD_TYPE, so without this MSBuild builds the
        // default config (Debug) while the generated cmake_install.cmake defaults its
        // install config to CMAKE_BUILD_TYPE (Release) -- install then fails with
        // "file INSTALL cannot find .../Release/<lib>". Same pattern as tests.rs/benches.rs.
        if cfg!(target_os = "windows") {
            cmd.arg("--config").arg(self.build_type.to_string());
        }

        // Parallel jobs
        if let Some(jobs) = self.jobs {
            cmd.arg("-j").arg(jobs.to_string());
        } else {
            cmd.arg("-j");
        }

        // Verbose
        if self.verbose {
            cmd.arg("--verbose");
        }

        if self.verbose {
            eprintln!("Running: {:?}", cmd);
        }

        let status = cmd
            .stdin(Stdio::null())
            .status()
            .context("Failed to run CMake build")?;

        if !status.success() {
            bail!("CMake build failed with exit code: {:?}", status.code());
        }

        Ok(())
    }

    /// Run CMake install step
    pub fn install(&self) -> Result<()> {
        let _timing = self.timings.stage(format!("{} / install", self.timing_label));
        let cmake = Self::find_cmake()?;

        let mut cmd = Command::new(&cmake);
        cmd.arg("--install").arg(&self.build_dir);

        // Keep the install config pinned to the same one we just built, instead of
        // relying on cmake_install.cmake's CMAKE_BUILD_TYPE fallback.
        if cfg!(target_os = "windows") {
            cmd.arg("--config").arg(self.build_type.to_string());
        }

        if self.verbose {
            eprintln!("Running: {:?}", cmd);
        }

        let status = cmd
            .stdin(Stdio::null())
            .status()
            .context("Failed to run CMake install")?;

        if !status.success() {
            bail!("CMake install failed with exit code: {:?}", status.code());
        }

        Ok(())
    }

    /// Run configure, build, and install in sequence
    pub fn configure_build_install(&self) -> Result<()> {
        self.configure()?;
        self.build()?;
        self.install()?;
        Ok(())
    }
}

/// Check if CMake is available
pub fn is_cmake_available() -> bool {
    which::which("cmake").is_ok()
}

/// Get CMake version
pub fn cmake_version() -> Option<String> {
    let output = Command::new("cmake").arg("--version").output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Parse "cmake version X.Y.Z"
    stdout
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("cmake version "))
        .map(|v| v.to_string())
}

/// Read the last -D definition before the toolchain can shadow its cache value.
fn cmake_command_definition(cmd: &Command, name: &str) -> Option<String> {
    let mut result = None;
    let mut standalone = false;
    for arg in cmd.get_args().filter_map(|arg| arg.to_str()) {
        let definition = if standalone {
            Some(arg)
        } else {
            arg.strip_prefix("-D")
        };
        standalone = arg == "-D";
        if let Some((key, value)) = definition.and_then(|value| value.split_once('=')) {
            if key.split(':').next() == Some(name) {
                result = Some(value.to_owned());
            }
        }
    }
    result
}

fn cmake_literal(value: &str) -> String {
    let mut equals = String::new();
    while value.contains(&format!("]{equals}]")) {
        equals.push('=');
    }
    format!("[{equals}[{value}]{equals}]")
}

#[cfg(test)]
mod target_settings_tests {
    use super::*;

    #[test]
    fn disabling_cache_clears_launchers_from_previous_configure() {
        let root = tempfile::tempdir().unwrap();
        let build = root.path().join("build");
        std::fs::write(root.path().join("CMakeLists.txt"), r#"
cmake_minimum_required(VERSION 3.18)
project(cache_probe NONE)
file(WRITE "${CMAKE_BINARY_DIR}/launchers.txt" "${CMAKE_C_COMPILER_LAUNCHER}|${CMAKE_CXX_COMPILER_LAUNCHER}")
"#).unwrap();
        let config = CMakeConfig::new(root.path().into(), build.clone())
            .variable("CMAKE_C_COMPILER_LAUNCHER", "previous-cache")
            .variable("CMAKE_CXX_COMPILER_LAUNCHER", "previous-cache");
        config.configure().unwrap();
        assert_eq!(
            std::fs::read_to_string(build.join("launchers.txt")).unwrap(),
            "previous-cache|previous-cache"
        );
        let config = CMakeConfig::new(root.path().into(), build.clone()).compiler_cache(
            crate::builder::cache::CacheConfig::resolve(Some("none"))
                .unwrap()
                .unwrap(),
        );
        config.configure().unwrap();
        assert_eq!(
            std::fs::read_to_string(build.join("launchers.txt")).unwrap(),
            "|"
        );
    }

    #[test]
    #[cfg(unix)]
    fn standard_shared_flags_are_restored_without_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.19)
project(probe C)
add_library(probe SHARED probe.c)
add_library(probe_static STATIC probe.c)
add_library(unrelated SHARED probe.c)
add_executable(consumer probe.c)
"#,
        )
        .unwrap();
        std::fs::write(root.join("probe.c"), "int main(void) { return 0; }").unwrap();
        let marker = root.join("unique linker directory");
        std::fs::create_dir_all(&marker).unwrap();
        for override_flags in [true, false] {
            let build = temp.path().join(format!("build-{override_flags}"));
            let toolchain = root.join(format!("toolchain-{override_flags}.cmake"));
            std::fs::write(
                &toolchain,
                if override_flags {
                    "set(CMAKE_SHARED_LINKER_FLAGS \"\")\n"
                } else {
                    "# Preserve standard cache flags.\n"
                },
            )
            .unwrap();
            let arguments = format!(
                "-DCMAKE_SHARED_LINKER_FLAGS:STRING=-L\"{}\" -lm",
                marker.display()
            );
            let mut cmake = CMakeConfig::new(root.clone(), build.clone())
                .generator("Unix Makefiles")
                .toolchain_file(toolchain)
                .user_arguments(vec![arguments]);
            cmake.configure().unwrap();
            cmake.build().unwrap();
            let link =
                std::fs::read_to_string(build.join("CMakeFiles/probe.dir/link.txt")).unwrap();
            assert_eq!(link.matches("unique linker directory").count(), 1, "{link}");
            assert_eq!(link.matches("-lm").count(), 1, "{link}");
            for target in ["consumer", "probe_static"] {
                let link = std::fs::read_to_string(
                    build.join(format!("CMakeFiles/{target}.dir/link.txt")),
                )
                .unwrap();
                assert!(!link.contains("unique linker directory"), "{link}");
            }
            let unrelated =
                std::fs::read_to_string(build.join("CMakeFiles/unrelated.dir/link.txt")).unwrap();
            assert_eq!(
                unrelated.contains("unique linker directory"),
                !override_flags
            );
            if override_flags {
                cmake.user_arguments.clear();
                cmake.configure().unwrap();
                let link =
                    std::fs::read_to_string(build.join("CMakeFiles/probe.dir/link.txt")).unwrap();
                assert!(!link.contains("unique linker directory"));
            }
        }
    }

    #[test]
    fn standard_shared_flags_definition_uses_last_value() {
        let mut command = Command::new("cmake");
        command.args([
            "-DCMAKE_SHARED_LINKER_FLAGS=old",
            "-D",
            "CMAKE_SHARED_LINKER_FLAGS:STRING=new",
        ]);
        assert_eq!(
            cmake_command_definition(&command, "CMAKE_SHARED_LINKER_FLAGS").as_deref(),
            Some("new")
        );
    }

    #[test]
    #[cfg(unix)]
    fn link_settings_survive_toolchain_override_and_reconfigure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source space");
        let build = temp.path().join("build space");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.19)
project(probe C)
add_library(provider STATIC provider.c)
set_property(TARGET provider PROPERTY POSITION_INDEPENDENT_CODE ON)
add_library(probe SHARED probe.c)
add_library(wrapped ALIAS probe)
# Exercise upstream projects that use the plain target_link_libraries signature.
target_link_libraries(probe m)
add_library(probe_static STATIC probe.c)
add_library(unrelated SHARED unrelated.c)
add_executable(consumer main.c)
target_link_libraries(consumer PRIVATE probe_static)
"#,
        )
        .unwrap();
        for (file, content) in [
            ("provider.c", "int provided(void) { return 42; }"),
            (
                "probe.c",
                "int provided(void); int probe(void) { return provided(); }",
            ),
            ("unrelated.c", "int unrelated(void) { return 0; }"),
            (
                "main.c",
                "int probe(void); int main(void) { return probe() == 42 ? 0 : 1; }",
            ),
        ] {
            std::fs::write(root.join(file), content).unwrap();
        }
        let toolchain = root.join("override.cmake");
        // Reproduce ios.toolchain.cmake's normal-variable shadowing of -D cache flags.
        std::fs::write(&toolchain, "set(CMAKE_SHARED_LINKER_FLAGS \"\")\n").unwrap();
        let marker = root.join("custom link directory");
        std::fs::create_dir_all(&marker).unwrap();
        let mut cmake = CMakeConfig::new(root.clone(), build.clone())
            .generator("Unix Makefiles")
            .toolchain_file(toolchain);
        cmake.link_settings = LinkSettings {
            libraries: vec!["provider".into()],
            options: vec![format!("-L{}", marker.display())],
            frameworks: if cfg!(target_os = "macos") {
                vec!["CoreFoundation".into()]
            } else {
                vec![]
            },
        };
        cmake.configure().unwrap();
        cmake.build().unwrap();
        assert!(Command::new(build.join("consumer"))
            .status()
            .unwrap()
            .success());
        for target in ["probe", "consumer"] {
            let link =
                std::fs::read_to_string(build.join(format!("CMakeFiles/{target}.dir/link.txt")))
                    .unwrap();
            assert!(link.contains("libprovider.a"), "{link}");
            assert!(link.contains("custom link directory"), "{link}");
            if cfg!(target_os = "macos") {
                assert!(link.contains("-framework CoreFoundation"), "{link}");
            }
        }
        let unrelated =
            std::fs::read_to_string(build.join("CMakeFiles/unrelated.dir/link.txt")).unwrap();
        assert!(!unrelated.contains("libprovider.a"));
        assert!(!unrelated.contains("custom link directory"));
        cmake = cmake.variable("CCGO_UPSTREAM_TARGET", "wrapped");
        cmake.configure().unwrap();
        let link = std::fs::read_to_string(build.join("CMakeFiles/probe.dir/link.txt")).unwrap();
        assert!(link.contains("libprovider.a"));
        let consumer =
            std::fs::read_to_string(build.join("CMakeFiles/consumer.dir/link.txt")).unwrap();
        assert!(!consumer.contains("libprovider.a"));
        cmake.link_settings = LinkSettings::default();
        cmake.configure().unwrap();
        let link = std::fs::read_to_string(build.join("CMakeFiles/probe.dir/link.txt")).unwrap();
        assert!(!link.contains("libprovider.a"));
        assert!(!link.contains("custom link directory"));
    }

    #[test]
    #[cfg(unix)]
    fn directory_options_compile_and_reconfigure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source space");
        let build = temp.path().join("build space");
        for dir in ["vendor/deep", "vendor-other", "module"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.19)
project(directory_options C CXX)
if(NOT USER_HOOK_LOADED)
 message(FATAL_ERROR "User hook was lost")
endif()
add_library(main STATIC vendor/a.cpp vendor/c.c vendor/deep/b.cpp vendor-other/d.cpp)
add_subdirectory(module)
"#,
        )
        .unwrap();
        std::fs::write(
            root.join("module/CMakeLists.txt"),
            "add_library(other STATIC ../vendor/a.cpp)\n",
        )
        .unwrap();
        for (file, contents) in [
            ("vendor/a.cpp", "#if !defined(CPP_RULE) || !defined(DIRECT_RULE) || defined(C_RULE)\n#error bad_cpp_flags\n#endif\nint a;\n"),
            ("vendor/c.c", "#if !defined(C_RULE) || defined(CPP_RULE)\n#error bad_c_flags\n#endif\nint c;\n"),
            ("vendor/deep/b.cpp", "#if !defined(CPP_RULE) || defined(DIRECT_RULE)\n#error bad_recursive_flags\n#endif\nint b;\n"),
            ("vendor-other/d.cpp", "#if defined(CPP_RULE) || defined(DIRECT_RULE) || defined(C_RULE)\n#error bad_boundary\n#endif\nint d;\n"),
        ] { std::fs::write(root.join(file), contents).unwrap(); }
        let config: crate::config::CcgoConfig = crate::config::CcgoConfig::parse(
            r#"
[package]
name = "fixture"
version = "1.0.0"
[[build.cmake.directory_options]]
path = "vendor"
c_flags = ["-DC_RULE"]
cpp_flags = ["-DCPP_RULE"]
[[build.cmake.directory_options]]
path = "vendor"
recursive = false
cpp_flags = ["-DDIRECT_RULE"]
"#,
        )
        .unwrap();
        let user_hook = root.join("user hook.cmake");
        std::fs::write(&user_hook, "set(USER_HOOK_LOADED ON)\n").unwrap();
        let rules = config.build.unwrap().cmake.unwrap().directory_options;
        let mut cmake = CMakeConfig::new(root.clone(), build.clone())
            .directory_options(root, rules)
            .variable("CMAKE_EXPORT_COMPILE_COMMANDS", "ON")
            .variable("CMAKE_PROJECT_INCLUDE", user_hook.to_string_lossy());
        cmake.configure().unwrap();
        cmake.build().unwrap();
        let commands = std::fs::read_to_string(build.join("compile_commands.json")).unwrap();
        assert!(commands.contains("-DCPP_RULE"));
        cmake.directory_options.clear();
        cmake.configure().unwrap();
        let commands = std::fs::read_to_string(build.join("compile_commands.json")).unwrap();
        assert!(!commands.contains("-DCPP_RULE"));
    }

    #[test]
    fn link_settings_reject_empty_and_list_entries() {
        for value in ["", "resolv;other"] {
            let settings = LinkSettings {
                libraries: vec![value.into()],
                ..Default::default()
            };
            assert!(settings.append_script(&mut String::new(), "").is_err());
        }
    }

    #[test]
    fn directory_options_reject_invalid_paths_and_flags() {
        let temp = tempfile::tempdir().unwrap();
        for (path, flags) in [
            ("../escape", vec![]),
            ("/absolute", vec![]),
            ("missing", vec![]),
            (".", vec!["a;b".into()]),
        ] {
            let cmake = CMakeConfig::new(temp.path().into(), temp.path().into()).directory_options(
                temp.path().into(),
                vec![crate::config::DirectoryOptions {
                    path: path.into(),
                    recursive: true,
                    c_flags: flags,
                    cpp_flags: vec![],
                }],
            );
            assert!(cmake
                .prepare_target_settings(&mut Command::new("cmake"))
                .is_err());
        }
    }
}
