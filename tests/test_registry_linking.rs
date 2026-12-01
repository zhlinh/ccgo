#![cfg(unix)]

use std::{fs, path::Path, process::Command};

fn run(command: &mut Command) -> std::process::Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn copy_directory(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let output = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_directory(&entry.path(), &output);
        } else {
            fs::copy(entry.path(), output).unwrap();
        }
    }
}

#[test]
fn googletest_template_links_registry_sdk_static_and_shared_fallback() {
    for shared_only in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dependency = root.join("mbedtlscomm");
        fs::create_dir_all(dependency.join("include/mbedtlscomm")).unwrap();
        fs::write(
            dependency.join("CCGO.toml"),
            "[package]\nname='mbedtlscomm'\nversion='1.0.0'\n",
        )
        .unwrap();
        fs::write(
            dependency.join("include/mbedtlscomm/api.h"),
            "extern \"C\" int mbedtlscomm_probe();\n",
        )
        .unwrap();
        fs::write(
            dependency.join("probe.c"),
            "int mbedtlscomm_probe(void) { return PROBE_VALUE; }\n",
        )
        .unwrap();
        fs::write(
            dependency.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.18)
project(mbedtlscomm C)
if(NOT SHARED_ONLY)
    add_library(mbedtlscomm_static STATIC probe.c)
    target_compile_definitions(mbedtlscomm_static PRIVATE PROBE_VALUE=42)
    set_target_properties(mbedtlscomm_static PROPERTIES OUTPUT_NAME mbedtlscomm)
    install(TARGETS mbedtlscomm_static ARCHIVE DESTINATION lib/${SDK_PLATFORM}/static)
endif()
add_library(mbedtlscomm_shared SHARED probe.c)
if(SHARED_ONLY)
    target_compile_definitions(mbedtlscomm_shared PRIVATE PROBE_VALUE=42)
else()
    # Choosing shared when static is available must fail the consumer's test.
    target_compile_definitions(mbedtlscomm_shared PRIVATE PROBE_VALUE=17)
endif()
set_target_properties(mbedtlscomm_shared PROPERTIES OUTPUT_NAME mbedtlscomm)
install(TARGETS mbedtlscomm_shared LIBRARY DESTINATION lib/${SDK_PLATFORM}/shared)
"#,
        )
        .unwrap();
        run(Command::new("cmake")
            .arg("-S")
            .arg(&dependency)
            .arg("-B")
            .arg(root.join("dependency-build"))
            .arg(format!("-DCMAKE_INSTALL_PREFIX={}", dependency.display()))
            .arg(format!("-DSDK_PLATFORM={}", std::env::consts::OS))
            .arg(format!(
                "-DSHARED_ONLY={}",
                if shared_only { "ON" } else { "OFF" }
            )));
        run(Command::new("cmake")
            .arg("--build")
            .arg(root.join("dependency-build"))
            .args(["--target", "install", "-j", "2"]));

        let templates = root.join("templates");
        copy_directory(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("cmake"),
            &templates,
        );
        // Keep the real root template, dependency discovery, and test linker path.
        // Stub only the GoogleTest download so the regression runs offline.
        fs::write(templates.join("template/External.CMakeLists.txt.in"),
            "if(CCGO_EXTERNAL_NAME STREQUAL \"googletest\")\nadd_library(gtest_main INTERFACE)\nendif()\n").unwrap();
        let consumer = root.join("consumer");
        fs::create_dir_all(consumer.join("src")).unwrap();
        fs::create_dir_all(consumer.join("tests")).unwrap();
        fs::write(
            consumer.join("CCGO.toml"),
            r#"
[package]
name = "registry_probe"
version = "1.0.0"
[[dependencies]]
name = "mbedtlscomm"
version = "1.0.0"
path = "../mbedtlscomm"
"#,
        )
        .unwrap();
        fs::copy(
            templates.join("template/Root.CMakeLists.txt.in"),
            consumer.join("CMakeLists.txt"),
        )
        .unwrap();
        fs::write(
            consumer.join("src/CMakeLists.txt"),
            "add_library(registry_probe-src INTERFACE)\n",
        )
        .unwrap();
        fs::write(
            consumer.join("tests/CMakeLists.txt"),
            "add_library(registry_probe-tests INTERFACE)\n",
        )
        .unwrap();
        fs::write(consumer.join("tests/probe.cc"),
            "#include <mbedtlscomm/api.h>\nint main() { return mbedtlscomm_probe() == 42 ? 0 : 1; }\n").unwrap();
        let output = run(Command::new(env!("CARGO_BIN_EXE_ccgo"))
            .current_dir(&consumer)
            .env("CCGO_CMAKE_DIR", &templates)
            .env("CCGO_HOME", root.join("isolated-home"))
            .args(["test", "-j", "2"]));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("Linked mbedtlscomm to registry_probe_googletest"),
            "{stdout}"
        );
        let link = fs::read_to_string(
            consumer
                .join("ccgo_build/debug/tests/CMakeFiles/registry_probe_googletest.dir/link.txt"),
        )
        .unwrap();
        let expected = if shared_only {
            "/shared/libmbedtlscomm"
        } else {
            "/static/libmbedtlscomm"
        };
        assert!(link.contains(expected), "{link}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Test passed:"));
    }
}
