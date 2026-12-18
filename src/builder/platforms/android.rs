//! Android platform builder
//!
//! Builds native libraries and AAR packages for Android using CMake with NDK.
//! Supports three ABIs (arm64-v8a, armeabi-v7a, x86_64) — same set as OHOS.
//!
//! Archive structure matches Python pyccgo output:
//! - lib/{static|shared}/{arch}/ - stripped libraries
//! - symbols/android/obj/{arch}/ - unstripped libraries (in symbols archive)
//! - include/{lib_name}/ - header files

use rayon::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{bail, Context, Result};

use crate::builder::archive::{get_unified_include_path, ArchiveBuilder};
use crate::builder::cmake::{BuildType, CMakeConfig};
use crate::builder::toolchains::android_ndk::{AndroidAbi, AndroidNdkToolchain, DEFAULT_API_LEVEL};
use crate::builder::toolchains::Toolchain;
use crate::builder::{BuildContext, BuildResult, PlatformBuilder};
use crate::commands::build::LinkType;

/// A single budget covers every concurrently running ABI build.
struct AbiBuildSchedule {
    total_jobs: usize,
    workers: usize,
    configure_lock: Mutex<()>,
}

impl AbiBuildSchedule {
    /// `requested_workers == 0` selects the number of ABI workers automatically.
    fn new(total_jobs: usize, requested_workers: usize, abi_count: usize) -> Result<Self> {
        if total_jobs == 0 {
            bail!("jobs must be positive");
        }
        let abi_count = abi_count.max(1);
        let workers = if requested_workers == 0 {
            abi_count.min(total_jobs)
        } else {
            requested_workers.min(total_jobs).min(abi_count)
        };
        Ok(Self {
            total_jobs,
            workers,
            configure_lock: Mutex::new(()),
        })
    }

    /// Split the whole job budget across a wave of `len` concurrent ABI builds.
    /// Spreading the remainder keeps cores busy instead of leaving them idle.
    fn wave_split(&self, len: usize) -> (usize, usize) {
        (self.total_jobs / len, self.total_jobs % len)
    }

    /// Run ABIs in waves of at most `workers`. ABIs that do not fit in a full
    /// wave run afterwards with the whole budget, so a lone tail build uses
    /// every core.
    fn run<T: Send>(
        &self,
        abis: &[AndroidAbi],
        build: impl Fn(AndroidAbi, usize) -> Result<T> + Sync,
    ) -> Result<Vec<T>> {
        let mut results = Vec::with_capacity(abis.len());
        let mut start = 0;
        while start < abis.len() {
            let end = (start + self.workers).min(abis.len());
            let wave = &abis[start..end];
            let (base_jobs, extra_jobs) = self.wave_split(wave.len());
            let wave_results: Vec<Result<T>> = if wave.len() == 1 {
                vec![build(wave[0], base_jobs)]
            } else {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(wave.len())
                    .build()
                    .context("Failed to create Android ABI build workers")?;
                pool.install(|| {
                    wave
                        .par_iter()
                        .enumerate()
                        .map(|(index, abi)| {
                            build(*abi, base_jobs + usize::from(index < extra_jobs))
                        })
                        .collect()
                })
            };
            // Keep going through later waves so every ABI still runs before the
            // first error is reported.
            results.extend(wave_results);
            start = end;
        }
        results.into_iter().collect()
    }
}

/// Android platform builder
pub struct AndroidBuilder;

impl AndroidBuilder {
    pub fn new() -> Self {
        Self
    }

    /// Parse ABI string to AndroidAbi enum
    fn parse_abi(s: &str) -> Result<AndroidAbi> {
        AndroidAbi::from_str(s).ok_or_else(|| {
            anyhow::anyhow!(
                "Invalid Android ABI: {}.\n\
                 Valid options: arm64-v8a, armeabi-v7a, x86_64\n\
                 Aliases: v8/a64/arm64/armv8/aarch64 → arm64-v8a;  \
                 v7/a32/arm32/armv7/aarch32 → armeabi-v7a;  x64 → x86_64",
                s
            )
        })
    }

    /// Configure CMake with common variables
    fn configure_cmake(
        &self,
        ctx: &BuildContext,
        cmake: CMakeConfig,
        build_shared: bool,
        cmake_vars: Vec<(String, String)>,
    ) -> Result<CMakeConfig> {
        let mut cmake = cmake
            .variable("CCGO_BUILD_STATIC", if build_shared { "OFF" } else { "ON" })
            .variable("CCGO_BUILD_SHARED", if build_shared { "ON" } else { "OFF" })
            .variable(
                "CCGO_BUILD_SHARED_LIBS",
                if build_shared { "ON" } else { "OFF" },
            )
            .variable("CCGO_LIB_NAME", ctx.lib_name())
            .variable(
                "CCGO_CONFIG_PRESET_VISIBILITY",
                ctx.symbol_visibility().to_string(),
            );

        if let Some(cmake_dir) = ctx.ccgo_cmake_dir() {
            cmake = cmake.variable("CCGO_CMAKE_DIR", cmake_dir.display().to_string());
        }

        for (name, value) in cmake_vars {
            cmake = cmake.variable(&name, &value);
        }

        if ctx.options.release {
            cmake = cmake
                .variable("CMAKE_SKIP_INSTALL_RPATH", "ON")
                .variable("CMAKE_BUILD_WITH_INSTALL_RPATH", "OFF")
                .variable("CMAKE_STRIP", "");
        }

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

        let user = ctx.cmake_user_config("android");
        Ok(cmake
            .user_arguments(user.arguments)
            .user_c_flags(user.c_flags)
            .user_cpp_flags(user.cpp_flags)
            .user_cmake_files(ctx.cmake_user_files("android")))
    }

    /// Build for a single ABI
    #[allow(clippy::too_many_arguments)]
    fn build_abi(
        &self,
        ctx: &BuildContext,
        ndk: &AndroidNdkToolchain,
        abi: AndroidAbi,
        link_type: &str,
        api_level: u32,
        schedule: &AbiBuildSchedule,
        jobs: usize,
    ) -> Result<PathBuf> {
        let _timing = ctx
            .timings
            .stage(format!("Android {link_type}/{} native", abi.abi_string()));
        let build_dir = ctx
            .cmake_build_dir
            .join(format!("{}/{}", link_type, abi.abi_string()));
        let install_dir = build_dir.join("install");

        let build_shared = link_type == "shared";
        let stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );
        let cmake_vars = ndk.cmake_variables_for_abi(abi, api_level, &stl);

        let build_type = if ctx.options.release {
            BuildType::RelWithDebInfo
        } else {
            BuildType::Debug
        };

        let cmake = CMakeConfig::for_project(ctx, build_dir.clone())?
            .build_type(build_type)
            .install_prefix(install_dir.clone())
            .jobs(jobs)
            .verbose(ctx.options.verbose);

        // Resolve and pass per-dep linkage as a semicolon-separated list of
        // <NAME>=<VALUE> pairs. CMake parses this in FindCCGODependencies.cmake
        // to populate CCGO_DEPENDENCY_<NAME>_LINKAGE for each dep, which then
        // drives the choice between target_link_libraries(... shared) and
        // target_link_libraries(... static) per dep.
        let consumer = if build_shared {
            LinkType::Shared
        } else {
            LinkType::Static
        };
        let linkages = ctx.resolved_dep_linkages(self.platform_name(), consumer)?;
        let linkages_var = if linkages.is_empty() {
            None
        } else {
            Some(
                linkages
                    .iter()
                    .map(|(name, l)| format!("{name}={l}"))
                    .collect::<Vec<_>>()
                    .join(";"),
            )
        };

        let cmake = self.configure_cmake(ctx, cmake, build_shared, cmake_vars)?;

        let cmake = if let Some(v) = linkages_var {
            cmake.variable("CCGO_DEPENDENCY_LINKAGES", v)
        } else {
            cmake
        };

        {
            // Generated source-tree CMakeLists are shared across ABI build directories.
            let _guard = schedule
                .configure_lock
                .lock()
                .map_err(|_| anyhow::anyhow!("Android configure lock poisoned"))?;
            cmake.configure()?;
        }
        cmake.build()?;
        cmake.install()?;

        Ok(build_dir)
    }

    /// Find library files in install directory
    /// Checks multiple possible locations including combined library output
    fn find_libraries(
        &self,
        build_dir: &Path,
        is_shared: bool,
        link_type: &str,
        abi: AndroidAbi,
    ) -> Result<Vec<PathBuf>> {
        let extension = if is_shared { "so" } else { "a" };
        let mut libs = Vec::new();

        // CCGO cmake puts the combined library in {link_type}/{arch}/out/
        // e.g., shared/arm64-v8a/out/libccgonow.so
        let combined_lib_dir = build_dir.join(format!("{}/{}/out", link_type, abi.abi_string()));

        // Check multiple possible directories
        let possible_dirs = vec![
            combined_lib_dir, // Combined library (libccgonow.so) - PRIORITY
            build_dir.join("install/lib"),
            build_dir.join("out"),
            build_dir.join("lib"),
        ];

        for lib_dir in possible_dirs {
            if !lib_dir.exists() {
                continue;
            }

            for entry in std::fs::read_dir(&lib_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    if let Some(ext) = path.extension() {
                        if ext == extension {
                            // Avoid duplicates
                            if !libs
                                .iter()
                                .any(|p: &PathBuf| p.file_name() == path.file_name())
                            {
                                libs.push(path);
                            }
                        }
                    }
                }
            }

            // If we found libraries, stop searching
            if !libs.is_empty() {
                break;
            }
        }

        Ok(libs)
    }

    /// Build a specific link type for all ABIs
    fn build_link_type(
        &self,
        ctx: &BuildContext,
        ndk: &AndroidNdkToolchain,
        link_type: &str,
        abis: &[AndroidAbi],
        api_level: u32,
    ) -> Result<Vec<(AndroidAbi, PathBuf)>> {
        if ctx.options.verbose {
            eprintln!("Building {} library for Android...", link_type);
        }

        for abi in abis {
            AndroidNdkToolchain::validate_api_level(*abi, api_level)?;
        }
        let schedule = AbiBuildSchedule::new(ctx.jobs(), ctx.options.abi_jobs, abis.len())?;
        if schedule.workers > 1 {
            let wave_len = schedule.workers.min(abis.len());
            let (base_jobs, extra_jobs) = schedule.wave_split(wave_len);
            let max_jobs = base_jobs + usize::from(extra_jobs > 0);
            eprintln!(
                "Android {link_type}: {} ABI workers, up to {} compile jobs each (total budget {})",
                schedule.workers,
                max_jobs,
                ctx.jobs()
            );
        }
        schedule.run(abis, |abi, jobs| {
            if ctx.options.verbose {
                eprintln!("  Building for {}...", abi.abi_string());
            }
            let install_dir = self
                .build_abi(ctx, ndk, abi, link_type, api_level, &schedule, jobs)
                .with_context(|| {
                    format!("Android {link_type}/{} build failed", abi.abi_string())
                })?;
            Ok((abi, install_dir))
        })
    }

    /// Copy libraries to archive structure (per-ABI directories)
    ///
    /// Archive path: lib/android/{static|shared}/{arch}/{lib_name}
    fn add_libraries_to_archive(
        &self,
        archive: &ArchiveBuilder,
        abi_results: &[(AndroidAbi, PathBuf)],
        link_type: &str,
        is_shared: bool,
    ) -> Result<()> {
        for (abi, install_dir) in abi_results {
            let libs = self.find_libraries(install_dir, is_shared, link_type, *abi)?;

            for lib in &libs {
                let lib_name = lib.file_name().unwrap().to_str().unwrap();
                // Use lowercase "android" for archive paths to match Python ccgo
                let dest = format!(
                    "lib/android/{}/{}/{}",
                    link_type,
                    abi.abi_string(),
                    lib_name
                );
                archive.add_file(lib, &dest)?;
            }
        }

        Ok(())
    }

    /// Strip shared libraries for release builds and copy unstripped to symbols dir
    ///
    /// This method:
    /// 1. Copies unstripped libraries to symbols staging directory (symbols/android/obj/{arch}/)
    /// 2. Strips the original libraries in place using llvm-strip
    /// 3. Copies STL library (libc++_shared.so) to each architecture's lib directory
    fn strip_shared_libraries(
        &self,
        ctx: &BuildContext,
        ndk: &AndroidNdkToolchain,
        abi_results: &[(AndroidAbi, PathBuf)],
        symbols_staging: &Path,
    ) -> Result<()> {
        if ctx.options.verbose {
            eprintln!("Stripping shared libraries...");
        }

        for (abi, build_dir) in abi_results {
            let libs = self.find_libraries(build_dir, true, "shared", *abi)?;

            // Create symbols directory for this ABI (symbols/android/obj/{arch}/)
            let symbols_abi_dir = symbols_staging
                .join("symbols")
                .join("android")
                .join("obj")
                .join(abi.abi_string());
            std::fs::create_dir_all(&symbols_abi_dir)?;

            for lib in libs {
                // Only strip .so files
                if let Some(ext) = lib.extension() {
                    if ext == "so" {
                        // Copy unstripped library to symbols staging
                        let lib_name = lib.file_name().unwrap().to_str().unwrap();
                        let symbols_lib = symbols_abi_dir.join(lib_name);
                        std::fs::copy(&lib, &symbols_lib).with_context(|| {
                            format!("Failed to copy {} to symbols", lib.display())
                        })?;

                        // Strip the library in place
                        ndk.strip_library(&lib, ctx.options.verbose)?;
                    }
                }
            }

            // Copy STL library to the build output directory
            if let Some(lib_dir) = self.find_lib_dir(build_dir) {
                if ctx.options.verbose {
                    eprintln!("  Copying libc++_shared.so for {}...", abi.abi_string());
                }
                ndk.copy_stl_library(*abi, &lib_dir)?;
            }
        }

        Ok(())
    }

    /// Copy unstripped libraries to android/main_android_sdk/obj/local/{arch}/
    ///
    /// This must be called BEFORE stripping. It saves the unstripped version
    /// to obj/local/ so that symbols can be archived later.
    ///
    /// Matches Python ccgo's flow: copy unstripped → strip → use stripped for AAR
    fn copy_unstripped_to_obj_local(
        &self,
        ctx: &BuildContext,
        abi_results: &[(AndroidAbi, PathBuf)],
    ) -> Result<()> {
        if ctx.options.verbose {
            eprintln!("Saving unstripped libraries to obj/local/ before stripping...");
        }

        let android_project = ctx.project_root.join("android").join("main_android_sdk");
        let obj_local = android_project.join("obj").join("local");

        for (abi, build_dir) in abi_results {
            let libs = self.find_libraries(build_dir, true, "shared", *abi)?;

            // Create obj/local/{arch}/ directory
            let obj_abi_dir = obj_local.join(abi.abi_string());
            std::fs::create_dir_all(&obj_abi_dir)?;

            for lib in libs {
                if let Some(ext) = lib.extension() {
                    if ext == "so" {
                        let lib_name = lib.file_name().unwrap();
                        let dest = obj_abi_dir.join(lib_name);
                        std::fs::copy(&lib, &dest).with_context(|| {
                            format!("Failed to copy {} to obj/local", lib.display())
                        })?;

                        if ctx.options.verbose {
                            eprintln!("  Saved {} to obj/local", lib_name.to_string_lossy());
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Get merged_native_libs path for Gradle project
    fn get_merged_libs_path(ctx: &BuildContext) -> PathBuf {
        let android_project = ctx.project_root.join("android").join("main_android_sdk");
        let flavor = if ctx.options.release {
            "prodRelease"
        } else {
            "prodDebug"
        };
        let flavor_cap = if ctx.options.release {
            "ProdRelease"
        } else {
            "ProdDebug"
        };

        android_project
            .join("build/intermediates/merged_native_libs")
            .join(flavor)
            .join(format!("merge{}NativeLibs/out/lib", flavor_cap))
    }

    /// Copy .so files from a directory to symbols staging
    fn copy_so_files_to_symbols(
        abi_dir: &Path,
        symbols_abi_dir: &Path,
        verbose: bool,
    ) -> Result<()> {
        for entry in std::fs::read_dir(abi_dir)? {
            let entry = entry?;
            let path = entry.path();

            if path.is_file() && path.extension().map(|e| e == "so").unwrap_or(false) {
                let lib_name = path.file_name().unwrap();
                let dest = symbols_abi_dir.join(lib_name);
                std::fs::copy(&path, &dest)
                    .with_context(|| format!("Failed to copy {} to symbols", path.display()))?;

                if verbose {
                    eprintln!("  Copied {} to symbols", lib_name.to_string_lossy());
                }
            }
        }
        Ok(())
    }

    /// Copy unstripped libraries from Gradle's obj/local/ directory to symbols staging
    fn copy_obj_local_to_symbols(
        &self,
        ctx: &BuildContext,
        abis: &[AndroidAbi],
        symbols_staging: &Path,
    ) -> Result<()> {
        if ctx.options.verbose {
            eprintln!("Copying unstripped libraries from merged_native_libs to symbols...");
        }

        let merged_libs = Self::get_merged_libs_path(ctx);

        if !merged_libs.exists() {
            if ctx.options.verbose {
                eprintln!(
                    "  Warning: merged_native_libs not found - Gradle may not have created it yet"
                );
            }
            return Ok(());
        }

        for abi in abis {
            let abi_dir = merged_libs.join(abi.abi_string());
            if !abi_dir.exists() {
                if ctx.options.verbose {
                    eprintln!(
                        "  Skipping {} - merged_native_libs directory not found",
                        abi.abi_string()
                    );
                }
                continue;
            }

            let symbols_abi_dir = symbols_staging
                .join("symbols")
                .join("android")
                .join("obj")
                .join(abi.abi_string());
            std::fs::create_dir_all(&symbols_abi_dir)?;

            Self::copy_so_files_to_symbols(&abi_dir, &symbols_abi_dir, ctx.options.verbose)?;
        }

        Ok(())
    }

    /// Find library directory, checking multiple possible locations
    fn find_lib_dir(&self, build_dir: &Path) -> Option<PathBuf> {
        let possible_dirs = vec![
            build_dir.join("out"),
            build_dir.join("install/lib"),
            build_dir.join("lib"),
        ];

        possible_dirs.into_iter().find(|dir| {
            dir.exists()
                && std::fs::read_dir(dir)
                    .map(|d| d.count() > 0)
                    .unwrap_or(false)
        })
    }

    /// Copy shared libraries to jniLibs directory for Gradle AAR packaging
    ///
    /// This copies .so files from cmake_build to android/main_android_sdk/src/main/jniLibs/
    /// so that Gradle can package them into the AAR.
    /// Stage one ABI's shared libraries (and optionally the C++ runtime) into
    /// jniLibs for Gradle to package.
    #[allow(clippy::too_many_arguments)]
    fn copy_abi_to_jnilibs(
        &self,
        ctx: &BuildContext,
        jni_libs_dir: &std::path::Path,
        abi: AndroidAbi,
        ndk: &AndroidNdkToolchain,
        export_own_lib: bool,
        distribute_stl: bool,
    ) -> Result<()> {
        let build_dir = ctx
            .cmake_build_dir
            .join(format!("shared/{}", abi.abi_string()));
        let libs = self.find_libraries(&build_dir, true, "shared", abi)?;

        // A project can ship the runtime without producing a shared library of
        // its own, so this guard has to consider both.
        if libs.is_empty() && !distribute_stl {
            return Ok(());
        }

        let abi_dir = jni_libs_dir.join(abi.abi_string());
        std::fs::create_dir_all(&abi_dir)?;

        // A runtime-only package skips its own library; see export_own_lib.
        for lib in if export_own_lib { libs } else { Vec::new() } {
            let lib_name = lib.file_name().unwrap();
            let dest = abi_dir.join(lib_name);
            std::fs::copy(&lib, &dest)
                .with_context(|| format!("Failed to copy {} to jniLibs", lib.display()))?;

            if ctx.options.verbose {
                eprintln!(
                    "  Copied {} to {}",
                    lib_name.to_str().unwrap(),
                    dest.display()
                );
            }
        }

        // Ship the runtime alongside, for the one project that opts in.
        // Mirrors the old build_android.py: copy from the NDK sysroot, then
        // llvm-strip it — the unstripped copy is ~39% larger and does not match
        // what was published before.
        if distribute_stl {
            let stl_dest = ndk.copy_stl_library(abi, &abi_dir)?;
            ndk.strip_stl_library(&stl_dest, ctx.options.verbose)?;
            if ctx.options.verbose {
                eprintln!("  Copied libc++_shared.so to {}", stl_dest.display());
            }
        }

        Ok(())
    }

    fn copy_libraries_to_jnilibs(
        &self,
        ctx: &BuildContext,
        ndk: &AndroidNdkToolchain,
        abis: &[AndroidAbi],
    ) -> Result<()> {
        let android_project = ctx.project_root.join("android");
        if !android_project.exists() {
            if ctx.options.verbose {
                eprintln!("  Android Gradle project not found, skipping jniLibs copy");
            }
            return Ok(());
        }

        let jni_libs_dir = android_project.join("main_android_sdk/src/main/jniLibs");

        let stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );
        // c++_static embeds the runtime, so there is nothing left to ship.
        let distribute_stl = stl == "c++_shared"
            && ctx
                .config
                .android
                .as_ref()
                .and_then(|a| a.distribute_stl)
                .unwrap_or(false);

        let export_own_lib = ctx
            .config
            .android
            .as_ref()
            .and_then(|c| c.export_own_lib)
            .unwrap_or(true);
        let libs_dir = android_project.join("main_android_sdk/libs");

        // Clean jniLibs directory to avoid conflicts with old builds
        if jni_libs_dir.exists() {
            if ctx.options.verbose {
                eprintln!("  Cleaning jniLibs directory...");
            }
            std::fs::remove_dir_all(&jni_libs_dir)?;
        }
        std::fs::create_dir_all(&jni_libs_dir)?;

        // Clean libs directory to avoid duplicate resources with Gradle
        if libs_dir.exists() {
            if ctx.options.verbose {
                eprintln!("  Cleaning libs directory...");
            }
            std::fs::remove_dir_all(&libs_dir)?;
        }

        // Copy .so files to jniLibs
        for abi in abis {
            self.copy_abi_to_jnilibs(
                ctx,
                &jni_libs_dir,
                *abi,
                ndk,
                export_own_lib,
                distribute_stl,
            )?;
        }

        if ctx.options.verbose {
            eprintln!("  Successfully copied libraries to jniLibs for Gradle packaging");
        }

        Ok(())
    }

    /// Run Gradle assemble task to build AAR
    fn run_gradle_assemble(&self, ctx: &BuildContext, android_project: &Path) -> Result<()> {
        let _timing = ctx.timings.stage("Gradle assemble");
        let init_script = ctx.cmake_build_dir.join("gradle/aar-packaging.init.gradle");
        std::fs::create_dir_all(init_script.parent().unwrap())?;
        std::fs::write(
            &init_script,
            include_str!("../gradle/aar-packaging.init.gradle"),
        )?;
        let gradlew = if cfg!(target_os = "windows") {
            "gradlew.bat"
        } else {
            "./gradlew"
        };

        let assemble_task = if ctx.options.release {
            ":main_android_sdk:assembleProdRelease"
        } else {
            ":main_android_sdk:assembleProdDebug"
        };

        eprintln!("  Running Gradle {} task...", assemble_task);

        // Hand the resolved runtime to Gradle. The plugin turns c++_static into the
        // `-stdembed` artifact name, so if it read a different value than the one
        // CMake just built with, the package name would contradict its own .so.
        let stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );

        // Keep packaging mode consistent with the already staged native libraries.
        let build_type = if ctx.options.release {
            "release"
        } else {
            "debug"
        };

        let status = std::process::Command::new(gradlew)
            .arg(assemble_task)
            .arg("--no-daemon")
            .arg("--init-script")
            .arg(&init_script)
            .arg(format!("-PccgoBuildType={build_type}"))
            .env("CCGO_ANDROID_STL", &stl)
            .env("CCGO_BUILD_TYPE", build_type)
            .current_dir(android_project)
            .spawn()
            .with_context(|| format!("Failed to spawn Gradle in {}", android_project.display()))?
            .wait()
            .with_context(|| "Failed to wait for Gradle process")?;

        if !status.success() {
            bail!(
                "Gradle {} failed with exit code: {:?}",
                assemble_task,
                status.code()
            );
        }

        Ok(())
    }

    /// Find built AAR and copy to output directory with versioned naming
    fn find_and_copy_aar_to_output(
        &self,
        ctx: &BuildContext,
        android_project: &Path,
        output_dir: &Path,
    ) -> Result<PathBuf> {
        let flavor = if ctx.options.release {
            "release"
        } else {
            "debug"
        };
        let aar_dir = android_project.join("main_android_sdk/build/outputs/aar");

        let aar_glob_pattern = aar_dir.join(format!("*-prod-{}.aar", flavor));
        let aar_files: Vec<_> = glob::glob(aar_glob_pattern.to_str().unwrap())
            .context("Failed to glob AAR files")?
            .filter_map(|p| p.ok())
            .collect();

        if aar_files.is_empty() {
            bail!(
                "No AAR file found after Gradle assemble in {}",
                aar_dir.display()
            );
        }

        let dest_name = Self::aar_output_name(ctx);
        let dest = output_dir.join(&dest_name);

        if let Some(aar_file) = aar_files.first() {
            std::fs::copy(aar_file, &dest).with_context(|| {
                format!(
                    "Failed to copy AAR from {} to {}",
                    aar_file.display(),
                    dest.display()
                )
            })?;

            if ctx.options.verbose {
                eprintln!("  AAR generated: {}", dest.display());
            }
        }

        Ok(dest)
    }

    /// Clean up the legacy unversioned AAR in the output directory
    ///
    /// Only `{lib}.aar` — the name ccgo used before versioned names. A blanket
    /// sweep of every `*.aar` used to be safe when the versioned name was
    /// constant; now that it carries a variant tail it would delete the other
    /// flavor's AAR, so a `--stl c++_static` run and a plain one can no longer
    /// both leave their package behind. The SDK archives never had such a sweep
    /// and accumulate across versions; the AAR now behaves the same.
    fn cleanup_old_aar_files(
        &self,
        ctx: &BuildContext,
        output_dir: &Path,
        current_aar: &Path,
    ) -> Result<()> {
        let old_aar = output_dir.join(format!("{}.aar", ctx.lib_name()));
        if old_aar.exists() && old_aar != *current_aar {
            let _ = std::fs::remove_file(&old_aar);
        }

        Ok(())
    }

    /// Build AAR package using Gradle buildAAR task
    ///
    /// Steps:
    /// 1. Libraries should already be copied to jniLibs/ by copy_libraries_to_jnilibs()
    /// 2. Run Gradle buildAAR task (uses CCGO Gradle plugin)
    /// 3. Copy AAR from target/{debug|release}/android/ to output_dir
    ///
    /// The buildAAR task (from CCGO Gradle plugin):
    /// - Builds AAR with prod flavor: {project}-prod-release.aar
    /// - Renames to: {PROJECT}_ANDROID_SDK-{version}.aar
    /// - Copies to: target/{debug|release}/android/
    fn build_aar(&self, ctx: &BuildContext, _abis: &[AndroidAbi], output_dir: &Path) -> Result<()> {
        let android_project = ctx.project_root.join("android");
        if !android_project.exists() {
            bail!(
                "Android Gradle project not found at {}",
                android_project.display()
            );
        }

        // Sync CCGO.toml version -> android/gradle/libs.versions.toml
        let catalog = android_project.join("gradle").join("libs.versions.toml");
        crate::utils::version_sync::sync_gradle_version_catalog(&catalog, ctx.version());
        let publish_override = ctx.config.effective_publish_config(&ctx.options.variants)?;
        let _catalog_restore = crate::utils::version_sync::RestoreFile::capture(&catalog);
        if let Some(channel_desc) = &publish_override.android.channel_desc {
            crate::utils::version_sync::sync_gradle_publish_channel(&catalog, channel_desc);
        }
        if let Some(coordinates) = publish_override.android_dependency_coordinates()? {
            crate::utils::version_sync::sync_gradle_dependencies(&catalog, &coordinates);
        }

        // Run Gradle assemble
        self.run_gradle_assemble(ctx, &android_project)?;

        // Find and copy AAR to output directory
        let dest = self.find_and_copy_aar_to_output(ctx, &android_project, output_dir)?;

        // Clean up old AAR files
        self.cleanup_old_aar_files(ctx, output_dir, &dest)?;

        Ok(())
    }

    /// Create symbols archive from staging directory
    fn create_symbols_archive_from_staging(
        &self,
        archive: &ArchiveBuilder,
        symbols_staging: &Path,
    ) -> Result<PathBuf> {
        archive.create_symbols_archive(symbols_staging)
    }
}

impl PlatformBuilder for AndroidBuilder {
    fn platform_name(&self) -> &str {
        "Android"
    }

    fn default_architectures(&self) -> Vec<String> {
        vec![
            "arm64-v8a".to_string(),
            "armeabi-v7a".to_string(),
            "x86_64".to_string(),
        ]
    }

    fn validate_prerequisites(&self, ctx: &BuildContext) -> Result<()> {
        // Check for CMake
        if !crate::builder::cmake::is_cmake_available() {
            bail!("CMake is required for Android builds. Please install CMake.");
        }

        // Check for Android NDK
        let ndk = AndroidNdkToolchain::detect().context(
            "Android NDK is required. Please set ANDROID_NDK_HOME environment variable.",
        )?;

        ndk.validate()?;

        if ctx.options.verbose {
            eprintln!(
                "Using Android NDK {} at {}",
                ndk.version(),
                ndk.path().unwrap().display()
            );
        }

        Ok(())
    }

    fn build(&self, ctx: &BuildContext) -> Result<BuildResult> {
        let start = Instant::now();

        self.validate_prerequisites(ctx)?;
        let ndk = AndroidNdkToolchain::detect()?;

        if ctx.options.verbose {
            eprintln!("Building {} for Android...", ctx.lib_name());
        }

        // Source-only deps: ensure they have artifacts before we compose link lines.
        // (Skips deps whose fingerprint matches and whose lib/<platform>/ already
        // has artifacts on disk; spawns `ccgo build` recursively otherwise.)
        {
            let _timing = ctx.timings.stage("Android source dependencies");
            ctx.materialize_source_deps(self.platform_name())?;
        }

        let abis = Self::resolve_abis(ctx)?;
        let api_level = DEFAULT_API_LEVEL;

        std::fs::create_dir_all(&ctx.output_dir)?;

        // A c++_static build is the same commit as the c++_shared one, so
        // publish_suffix (git state) cannot tell them apart -- both would land
        // on the same archive name and the second run would overwrite the first.
        // Mark the static one, matching the `-stdembed` name the Gradle plugin
        // gives the Maven artifact.
        let stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );
        let archive = ctx.archive_builder("Android", &stl)?;

        let symbols_staging = ctx.cmake_build_dir.join("symbols_staging");
        std::fs::create_dir_all(&symbols_staging)?;

        let built_link_types = {
            let _timing = ctx.timings.stage("Android native total (wall time)");
            self.build_static_and_shared(ctx, &ndk, &abis, api_level, &archive, &symbols_staging)?
        };

        self.add_include_files_if_needed(ctx, &archive)?;
        self.build_aar_and_symbols(ctx, &abis, &built_link_types, &symbols_staging)?;
        self.add_aar_to_archive_if_needed(ctx, &archive)?;

        let architectures: Vec<String> = abis.iter().map(|a| a.abi_string().to_string()).collect();
        let link_type_str = ctx.options.link_type.to_string();
        let sdk_archive = archive.create_sdk_archive(&architectures, &link_type_str)?;

        let symbols_archive = self.create_symbols_archive_if_needed(
            ctx,
            &built_link_types,
            &symbols_staging,
            &archive,
        )?;

        std::fs::remove_dir_all(&symbols_staging).ok();

        let aar_archive = Self::get_aar_archive_path(ctx);
        let duration = start.elapsed();

        if ctx.options.verbose {
            eprintln!(
                "Android build completed in {:.2}s: {}",
                duration.as_secs_f64(),
                sdk_archive.display()
            );
        }

        Ok(BuildResult {
            sdk_archive,
            symbols_archive,
            aar_archive,
            duration_secs: duration.as_secs_f64(),
            architectures,
        })
    }

    fn clean(&self, ctx: &BuildContext) -> Result<()> {
        // Clean all profile variants under ccgo_build/
        crate::utils::paths::clean_ccgo_build_platform(&ctx.ccgo_build_root, "android")?;

        // Clean old cmake_build/ structure for backwards compatibility with Python ccgo
        for old_dir in &[
            ctx.project_root.join("cmake_build/Android"),
            ctx.project_root.join("cmake_build/android"),
        ] {
            if old_dir.exists() {
                std::fs::remove_dir_all(old_dir)
                    .with_context(|| format!("Failed to clean {}", old_dir.display()))?;
            }
        }

        // Clean target directories
        for old_dir in &[
            ctx.project_root.join("target/release/android"),
            ctx.project_root.join("target/debug/android"),
            ctx.project_root.join("target/release/Android"),
            ctx.project_root.join("target/debug/Android"),
            ctx.project_root.join("target/android"),
            ctx.project_root.join("target/Android"),
        ] {
            if old_dir.exists() {
                std::fs::remove_dir_all(old_dir)
                    .with_context(|| format!("Failed to clean {}", old_dir.display()))?;
            }
        }

        Ok(())
    }
}

// Non-trait helpers used by the `build` impl above. Kept in an inherent
// impl because `PlatformBuilder` only exposes 5 methods; these are
// internal decomposition.
impl AndroidBuilder {
    /// Resolve ABIs from build options
    fn resolve_abis(ctx: &BuildContext) -> Result<Vec<AndroidAbi>> {
        let mut abis = if ctx.options.architectures.is_empty() {
            vec![
                AndroidAbi::Arm64V8a,
                AndroidAbi::ArmeabiV7a,
                AndroidAbi::X86_64,
            ]
        } else {
            ctx.options
                .architectures
                .iter()
                .map(|s| Self::parse_abi(s))
                .collect::<Result<Vec<_>>>()?
        };
        let mut seen = Vec::new();
        abis.retain(|abi| {
            if seen.contains(abi) {
                return false;
            }
            seen.push(*abi);
            true
        });
        Ok(abis)
    }

    /// Build static and shared libraries, returning built link types
    fn build_static_and_shared(
        &self,
        ctx: &BuildContext,
        ndk: &AndroidNdkToolchain,
        abis: &[AndroidAbi],
        api_level: u32,
        archive: &ArchiveBuilder,
        symbols_staging: &Path,
    ) -> Result<Vec<&'static str>> {
        let mut built_link_types = Vec::new();

        if matches!(ctx.options.link_type, LinkType::Static | LinkType::All) {
            let results = self.build_link_type(ctx, ndk, "static", abis, api_level)?;
            self.add_libraries_to_archive(archive, &results, "static", false)?;
            built_link_types.push("static");
        }

        if matches!(ctx.options.link_type, LinkType::Shared | LinkType::All) {
            let results = self.build_link_type(ctx, ndk, "shared", abis, api_level)?;

            if ctx.options.release {
                self.copy_unstripped_to_obj_local(ctx, &results)?;
                self.strip_shared_libraries(ctx, ndk, &results, symbols_staging)?;
            }

            self.add_libraries_to_archive(archive, &results, "shared", true)?;
            built_link_types.push("shared");

            if ctx.options.verbose {
                eprintln!("Copying libraries to jniLibs for Gradle...");
            }
            self.copy_libraries_to_jnilibs(ctx, ndk, abis)?;
        }

        Ok(built_link_types)
    }

    /// Name the AAR lands under in `target/<mode>/android/`.
    ///
    /// Carries the same variant tail as the SDK archive. Without it a
    /// `--stl c++_static` run and a plain one write the same path and the
    /// second silently overwrites the first.
    fn aar_output_name(ctx: &BuildContext) -> String {
        let stl = crate::builder::resolve_stl(
            ctx.options.stl.as_deref(),
            ctx.config.android.as_ref().and_then(|a| a.stl.as_deref()),
        );
        format!(
            "{}_ANDROID_SDK-{}{}.aar",
            ctx.lib_name().to_uppercase(),
            ctx.version(),
            ctx.variant_tail(&stl)
        )
    }

    /// Add AAR to archive if it exists
    fn add_aar_to_archive_if_needed(
        &self,
        ctx: &BuildContext,
        archive: &ArchiveBuilder,
    ) -> Result<()> {
        if ctx.options.native_only {
            return Ok(());
        }

        let aar_versioned_name = Self::aar_output_name(ctx);
        let aar_path = ctx.output_dir.join(&aar_versioned_name);

        if aar_path.exists() {
            let aar_dest = format!("haars/android/{}", aar_versioned_name);
            archive.add_file(&aar_path, &aar_dest)?;
            if ctx.options.verbose {
                eprintln!("Added AAR to archive: {}", aar_dest);
            }
        }

        Ok(())
    }

    /// Create symbols archive if needed
    fn create_symbols_archive_if_needed(
        &self,
        ctx: &BuildContext,
        built_link_types: &[&str],
        symbols_staging: &Path,
        archive: &ArchiveBuilder,
    ) -> Result<Option<PathBuf>> {
        if !built_link_types.contains(&"shared") {
            return Ok(None);
        }

        let symbols_dir = symbols_staging.join("symbols");
        let has_symbols = symbols_dir.exists()
            && std::fs::read_dir(&symbols_dir)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false);

        if has_symbols {
            let sym_archive = self.create_symbols_archive_from_staging(archive, symbols_staging)?;
            if ctx.options.verbose {
                eprintln!("Created symbols archive: {}", sym_archive.display());
            }
            Ok(Some(sym_archive))
        } else {
            if ctx.options.verbose {
                eprintln!("No symbols to archive (obj directory is empty)");
            }
            Ok(None)
        }
    }

    /// Get AAR archive path if it exists
    fn get_aar_archive_path(ctx: &BuildContext) -> Option<PathBuf> {
        if ctx.options.native_only {
            return None;
        }

        let aar_versioned_name = Self::aar_output_name(ctx);
        let aar_path = ctx.output_dir.join(&aar_versioned_name);

        if aar_path.exists() {
            Some(aar_path)
        } else {
            None
        }
    }

    /// Add include files to archive if they exist
    fn add_include_files_if_needed(
        &self,
        ctx: &BuildContext,
        archive: &ArchiveBuilder,
    ) -> Result<()> {
        let include_source = ctx.include_source_dir();
        if !include_source.exists() {
            return Ok(());
        }

        let include_path = get_unified_include_path(ctx.lib_name(), &include_source);
        archive.add_directory(&include_source, &include_path)?;
        if ctx.options.verbose {
            eprintln!(
                "Added include files from {} to {}",
                include_source.display(),
                include_path
            );
        }
        Ok(())
    }

    /// Build AAR and copy symbols if shared libraries were built
    fn build_aar_and_symbols(
        &self,
        ctx: &BuildContext,
        abis: &[AndroidAbi],
        built_link_types: &[&str],
        symbols_staging: &Path,
    ) -> Result<()> {
        if ctx.options.native_only {
            return Ok(());
        }

        if !built_link_types.contains(&"shared") {
            return Ok(());
        }

        if ctx.options.verbose {
            eprintln!("Building AAR package...");
        }
        self.build_aar(ctx, abis, &ctx.output_dir)?;
        if ctx.options.verbose {
            eprintln!("AAR package built successfully");
        }
        self.copy_obj_local_to_symbols(ctx, abis, symbols_staging)?;
        Ok(())
    }
}

impl Default for AndroidBuilder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::BuildOptions;

    #[test]
    #[cfg(unix)]
    fn gradle_packaging_preserves_mode_and_staged_native_inputs() {
        use std::os::unix::fs::PermissionsExt;
        for release in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let android = root.path().join("android");
            std::fs::create_dir_all(&android).unwrap();
            let wrapper = android.join("gradlew");
            std::fs::write(&wrapper, "#!/bin/sh\nprintf '%s\\n' \"$@\" > arguments.txt\nprintf '%s\\n' \"$CCGO_BUILD_TYPE\" \"$CCGO_ANDROID_STL\" > environment.txt\n").unwrap();
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
            let config = toml::from_str("[package]\nname='demo'\nversion='1.0.0'\n").unwrap();
            let ctx = BuildContext::new(
                root.path().into(),
                config,
                BuildOptions {
                    release,
                    stl: Some("c++_static".into()),
                    ..Default::default()
                },
            );
            AndroidBuilder::new()
                .run_gradle_assemble(&ctx, &android)
                .unwrap();
            let mode = if release { "release" } else { "debug" };
            let arguments = std::fs::read_to_string(android.join("arguments.txt")).unwrap();
            assert!(arguments.contains(if release {
                "assembleProdRelease"
            } else {
                "assembleProdDebug"
            }));
            assert!(arguments.contains("--init-script"));
            assert!(arguments.contains(&format!("-PccgoBuildType={mode}")));
            assert_eq!(
                std::fs::read_to_string(android.join("environment.txt")).unwrap(),
                format!("{mode}\nc++_static\n")
            );
            let script = ctx.cmake_build_dir.join("gradle/aar-packaging.init.gradle");
            assert_eq!(
                std::fs::read_to_string(script).unwrap(),
                include_str!("../gradle/aar-packaging.init.gradle")
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn real_gradle_packages_without_native_callback_or_cleanup() {
        use std::os::unix::fs::PermissionsExt;
        let Some(gradle) = std::env::var_os("CCGO_TEST_GRADLE") else {
            eprintln!("Skipping Gradle graph regression: CCGO_TEST_GRADLE is unset");
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let android = root.path().join("android");
        let module = android.join("main_android_sdk");
        let jni = module.join("src/main/jniLibs/arm64-v8a");
        std::fs::create_dir_all(&jni).unwrap();
        std::fs::write(jni.join("libdemo.so"), "staged native arm64").unwrap();
        std::fs::write(
            android.join("settings.gradle"),
            "rootProject.name='packaging'\ninclude ':main_android_sdk'\n",
        )
        .unwrap();
        std::fs::write(
            android.join("build.gradle"),
            r#"
tasks.register('cleanTheTargetDir') {
    doLast { file('root-clean-ran').text = 'unexpected' }
}
project(':main_android_sdk') { sdk ->
    tasks.register('cleanTheTargetDir') {
        doLast { sdk.file('module-clean-ran').text = 'unexpected' }
    }
    tasks.register('buildLibrariesForMain') {
        dependsOn('cleanTheTargetDir', ':cleanTheTargetDir')
        doLast { sdk.file('native-callback-ran').text = 'unexpected debug / extra ABI builds' }
    }
    ['Release', 'Debug'].each { mode ->
        tasks.register("assembleProd${mode}") {
            dependsOn('buildLibrariesForMain', ':cleanTheTargetDir')
            doLast {
                assert !rootProject.file('root-clean-ran').exists()
                assert !sdk.file('module-clean-ran').exists()
                assert !sdk.file('native-callback-ran').exists()
                assert sdk.property('ccgoBuildType') == mode.toLowerCase()
                assert sdk.file('src/main/jniLibs/arm64-v8a/libdemo.so').text == 'staged native arm64'
                assert sdk.file('src/main/jniLibs').list().toList() == ['arm64-v8a']
                sdk.file("assembled-${mode}").text = 'packaged without recompilation'
            }
        }
    }
}
"#,
        )
        .unwrap();
        let wrapper = android.join("gradlew");
        std::fs::write(
            &wrapper,
            "#!/bin/sh\nexec \"$CCGO_TEST_GRADLE\" --offline --console=plain \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        for release in [true, false] {
            let config = toml::from_str("[package]\nname='demo'\nversion='1.0.0'\n").unwrap();
            let ctx = BuildContext::new(
                root.path().into(),
                config,
                BuildOptions {
                    release,
                    ..Default::default()
                },
            );
            AndroidBuilder::new()
                .run_gradle_assemble(&ctx, &android)
                .unwrap();
            assert!(module
                .join(if release {
                    "assembled-Release"
                } else {
                    "assembled-Debug"
                })
                .is_file());
        }
        // The same project's standalone Gradle callback still executes normally.
        let status = std::process::Command::new(gradle)
            .current_dir(&android)
            .args([
                "--offline",
                "--no-daemon",
                ":main_android_sdk:buildLibrariesForMain",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(module.join("native-callback-ran").is_file());
        assert!(android.join("root-clean-ran").is_file());
    }

    #[test]
    fn abi_schedule_bounds_total_compile_jobs() {
        for (jobs, requested, count) in [(12, 3, 3), (12, 2, 3), (13, 3, 3), (2, 8, 3), (12, 8, 1)]
        {
            let plan = AbiBuildSchedule::new(jobs, requested, count).unwrap();
            assert!(plan.workers <= requested.min(count).min(jobs));
            let wave_len = plan.workers.min(count);
            let (base_jobs, extra_jobs) = plan.wave_split(wave_len);
            assert!(base_jobs > 0);
            assert!(extra_jobs < wave_len);
            let used: usize = (0..wave_len)
                .map(|index| base_jobs + usize::from(index < extra_jobs))
                .sum();
            assert_eq!(used, jobs);
        }
        assert!(AbiBuildSchedule::new(0, 2, 3).is_err());
        // 0 requests automatic concurrency, which should use every ABI.
        let auto = AbiBuildSchedule::new(12, 0, 3).unwrap();
        assert_eq!(auto.workers, 3);
        assert_eq!(auto.wave_split(3), (4, 0));
    }

    #[test]
    fn abi_schedule_runs_concurrently_and_preserves_order() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Barrier,
        };
        let abis = [
            AndroidAbi::Arm64V8a,
            AndroidAbi::ArmeabiV7a,
            AndroidAbi::X86_64,
        ];
        let plan = AbiBuildSchedule::new(12, 2, abis.len()).unwrap();
        let barrier = Barrier::new(2);
        let started = AtomicUsize::new(0);
        let active_jobs = AtomicUsize::new(0);
        let peak_jobs = AtomicUsize::new(0);
        let results = plan
            .run(&abis, |abi, jobs| {
                let ordinal = started.fetch_add(1, Ordering::SeqCst);
                let active = active_jobs.fetch_add(jobs, Ordering::SeqCst) + jobs;
                peak_jobs.fetch_max(active, Ordering::SeqCst);
                if ordinal < 2 {
                    barrier.wait();
                }
                active_jobs.fetch_sub(jobs, Ordering::SeqCst);
                Ok(abi)
            })
            .unwrap();
        assert_eq!(results, abis);
        assert_eq!(peak_jobs.load(Ordering::SeqCst), 12);
        assert_eq!(active_jobs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn abi_schedule_joins_all_builds_before_reporting_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let abis = [
            AndroidAbi::Arm64V8a,
            AndroidAbi::ArmeabiV7a,
            AndroidAbi::X86_64,
        ];
        let finished = AtomicUsize::new(0);
        let plan = AbiBuildSchedule::new(4, 2, abis.len()).unwrap();
        let result = plan.run(&abis, |abi, _jobs| {
            finished.fetch_add(1, Ordering::SeqCst);
            if abi == AndroidAbi::Arm64V8a {
                bail!("simulated ABI failure");
            }
            Ok(abi)
        });
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("simulated ABI failure"));
        assert_eq!(finished.load(Ordering::SeqCst), abis.len());
    }

    #[test]
    fn abi_aliases_do_not_schedule_the_same_build_directory_twice() {
        let root = tempfile::tempdir().unwrap();
        let config = toml::from_str("[package]\nname='demo'\nversion='1.0.0'\n").unwrap();
        let options = BuildOptions {
            architectures: vec!["arm64-v8a".into(), "a64".into(), "x86_64".into()],
            ..Default::default()
        };
        let ctx = BuildContext::new(root.path().into(), config, options);
        assert_eq!(
            AndroidBuilder::resolve_abis(&ctx).unwrap(),
            [AndroidAbi::Arm64V8a, AndroidAbi::X86_64]
        );
    }

    #[test]
    fn native_only_shared_build_skips_gradle_and_aar_symbol_copy() {
        let root = tempfile::tempdir().unwrap();
        let config = toml::from_str("[package]\nname='demo'\nversion='1.2.3'\n").unwrap();
        let options = BuildOptions {
            native_only: true,
            ..BuildOptions::default()
        };
        let ctx = BuildContext::new(root.path().to_path_buf(), config, options);

        // No Gradle project or symbol sources exist; native-only must skip both.
        AndroidBuilder::new()
            .build_aar_and_symbols(&ctx, &[], &["shared"], &root.path().join("symbols"))
            .unwrap();
        assert!(!root.path().join("symbols").exists());
    }
}
