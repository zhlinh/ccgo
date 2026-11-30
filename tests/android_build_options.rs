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
    assert!(stderr.contains("Android static: 2 ABI workers, 2 compile jobs each (total budget 4)"));
    assert!(stderr.contains("Android shared: 2 ABI workers, 2 compile jobs each (total budget 4)"));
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
    assert!(root
        .path()
        .join("target/release/android/ABI_PROBE_ANDROID_SDK-1.0.0.zip")
        .is_file());
}
