use std::{fs, process::Command};

#[test]
fn explicit_missing_cache_fails_before_android_toolchain_detection() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("CCGO.toml"),
        "[package]\nname='demo'\nversion='1.0.0'\n",
    )
    .unwrap();
    let empty_path = root.path().join("empty-path");
    fs::create_dir(&empty_path).unwrap();
    for cache in ["ccache", "sccache"] {
        let output = Command::new(env!("CARGO_BIN_EXE_ccgo"))
            .current_dir(root.path())
            .env("PATH", &empty_path)
            .args([
                "build",
                "android",
                "--cache",
                cache,
                "--no-fetch",
                "--native-only",
            ])
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("Requested --cache {cache} is unavailable")),
            "{stderr}"
        );
        assert!(!stderr.contains("Android NDK is required"), "{stderr}");
        assert!(stderr.contains("ccgo build total (wall time)"), "{stderr}");
        assert!(
            stderr.contains("Build machine resources (snapshot,"),
            "{stderr}"
        );
        assert!(
            stderr.contains("CPU logical processors available to this process"),
            "{stderr}"
        );
        assert!(stderr.contains("Project disk"), "{stderr}");
    }
}

#[test]
fn abi_jobs_must_be_positive() {
    let output = Command::new(env!("CARGO_BIN_EXE_ccgo"))
        .args(["build", "android", "--abi-jobs", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--abi-jobs"));
}

#[test]
fn android_parallel_build_produces_all_abi_and_linkage_artifacts() {
    let Some(ndk) = std::env::var_os("ANDROID_NDK_HOME").map(std::path::PathBuf::from) else {
        eprintln!("Skipping Android compilation: ANDROID_NDK_HOME is unset");
        return;
    };
    if !ndk.join("build/cmake/android.toolchain.cmake").is_file() {
        eprintln!("Skipping Android compilation: ANDROID_NDK_HOME has no CMake toolchain");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("include/abi_probe")).unwrap();
    fs::write(
        root.path().join("include/abi_probe/probe.h"),
        "int probe(void);\n",
    )
    .unwrap();
    fs::write(
        root.path().join("probe.cpp"),
        "extern \"C\" int probe(void) { return 42; }\n",
    )
    .unwrap();
    fs::write(
        root.path().join("CCGO.toml"),
        "[package]\nname='abi_probe'\nversion='1.0.0'\n",
    )
    .unwrap();
    fs::write(
        root.path().join("CMakeLists.txt"),
        r#"
cmake_minimum_required(VERSION 3.19)
project(abi_probe C CXX)
if(CCGO_BUILD_SHARED)
    add_library(abi_probe SHARED probe.cpp)
    install(TARGETS abi_probe LIBRARY DESTINATION lib)
else()
    add_library(abi_probe_static STATIC probe.cpp)
    set_target_properties(abi_probe_static PROPERTIES OUTPUT_NAME abi_probe)
    install(TARGETS abi_probe_static ARCHIVE DESTINATION lib)
endif()
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ccgo"))
        .current_dir(root.path())
        .args([
            "build",
            "android",
            "--arch",
            "arm64-v8a,armeabi-v7a,x86_64",
            "--release",
            "--abi-jobs",
            "2",
            "-j",
            "4",
            "--cache",
            "none",
            "--no-fetch",
            "--native-only",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let budget = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(4);
    let workers = budget.min(2);
    if workers > 1 {
        let max_jobs = budget / workers + usize::from(budget % workers > 0);
        for linkage in ["static", "shared"] {
            assert!(stderr.contains(&format!(
                "Android {linkage}: {workers} ABI workers, up to {max_jobs} compile jobs each (total budget {budget})"
            )), "{stderr}");
        }
    }
    assert!(stderr.contains("Slowest stages (Top 5)"), "{stderr}");
    assert!(
        stderr.contains("Android native total (wall time)"),
        "{stderr}"
    );
    assert!(stderr.contains("ccgo build total (wall time)"), "{stderr}");
    for abi in ["arm64-v8a", "armeabi-v7a", "x86_64"] {
        for linkage in ["static", "shared"] {
            assert!(
                stderr.contains(&format!("Android {linkage}/{abi} native elapsed")),
                "{stderr}"
            );
        }
    }
    for (abi, machine) in [("arm64-v8a", 183u16), ("armeabi-v7a", 40), ("x86_64", 62)] {
        let static_lib = root.path().join(format!(
            "ccgo_build/release/android/static/{abi}/install/lib/libabi_probe.a"
        ));
        assert!(fs::read(static_lib).unwrap().starts_with(b"!<arch>\n"));
        let shared_lib = root.path().join(format!(
            "ccgo_build/release/android/shared/{abi}/install/lib/libabi_probe.so"
        ));
        let elf = fs::read(shared_lib).unwrap();
        assert!(elf.starts_with(b"\x7fELF"));
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), machine);
    }
    let archive_path = root
        .path()
        .join("target/release/android/ABI_PROBE_ANDROID_SDK-1.0.0.zip");
    let mut archive = zip::ZipArchive::new(fs::File::open(archive_path).unwrap()).unwrap();
    let info: serde_json::Value =
        serde_json::from_reader(archive.by_name("meta/android/build_info.json").unwrap()).unwrap();
    assert_eq!(info["performance"]["finalized"], false);
    assert!(info["performance"]["machine"]["available_logical_cpus"].is_number());
    assert!(info["performance"]["stages"].as_array().unwrap().len() >= 18);
    let report_path = fs::read_dir(root.path().join("ccgo_build/meta"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .unwrap();
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["finalized"], true);
    assert_eq!(report["success"], true);
    assert_eq!(report["slowest_stages"].as_array().unwrap().len(), 5);
}
