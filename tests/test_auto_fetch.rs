use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn fixture(root: &Path) -> std::path::PathBuf {
    let dependency = root.join("logcomm");
    fs::create_dir_all(dependency.join("include/logcomm")).unwrap();
    fs::write(
        dependency.join("CCGO.toml"),
        "[package]\nname='logcomm'\nversion='1.0.0'\n",
    )
    .unwrap();
    fs::write(
        dependency.join("include/logcomm/mna_logcomm_appender.h"),
        "inline int logcomm_probe() { return 42; }\n",
    )
    .unwrap();
    let project = root.join("consumer");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("CCGO.toml"),
        r#"
[package]
name = "consumer"
version = "1.0.0"
[[dependencies]]
name = "logcomm"
version = "1.0.0"
path = "../logcomm"
"#,
    )
    .unwrap();
    fs::write(
        project.join("CMakeLists.txt"),
        r#"
cmake_minimum_required(VERSION 3.18)
project(consumer CXX)
set(CMAKE_INSTALL_PREFIX "${CMAKE_BINARY_DIR}" CACHE PATH "" FORCE)
file(WRITE "${CMAKE_SOURCE_DIR}/configure-started" "yes")
if(NOT EXISTS "${CMAKE_SOURCE_DIR}/.ccgo/deps/logcomm/include/logcomm/mna_logcomm_appender.h")
    message(FATAL_ERROR "project dependency missing")
endif()
add_executable(auto_fetch_test test.cc)
target_compile_features(auto_fetch_test PRIVATE cxx_std_14)
target_include_directories(auto_fetch_test PRIVATE "${CMAKE_SOURCE_DIR}/.ccgo/deps/logcomm/include")
install(TARGETS auto_fetch_test RUNTIME DESTINATION out)
"#,
    )
    .unwrap();
    fs::write(
        project.join("test.cc"),
        r#"
#include <logcomm/mna_logcomm_appender.h>
#include <shared_mutex>
int main() {
    std::shared_timed_mutex mutex;
    std::shared_lock<std::shared_timed_mutex> lock(mutex);
    return logcomm_probe() == 42 ? 0 : 1;
}
"#,
    )
    .unwrap();
    project
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ccgo"))
        .current_dir(project)
        .env(
            "CCGO_HOME",
            project.parent().unwrap().join("isolated-ccgo-home"),
        )
        .arg("test")
        .args(args)
        .output()
        .unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tests_fetch_missing_project_headers_before_configure() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let first = run(&project, &["-j", "2"]);
    success(&first);
    assert!(String::from_utf8_lossy(&first.stderr).contains("Test passed:"));
    assert!(String::from_utf8_lossy(&first.stderr).contains("Missing dependencies: logcomm"));
    assert!(project
        .join(".ccgo/deps/logcomm/include/logcomm/mna_logcomm_appender.h")
        .is_file());
    assert!(project.join("CCGO.lock").is_file());
    #[cfg(target_os = "macos")]
    {
        let cache =
            fs::read_to_string(project.join("ccgo_build/debug/tests/CMakeCache.txt")).unwrap();
        assert!(cache.contains("CMAKE_OSX_DEPLOYMENT_TARGET:STRING=10.15"));
    }
    // An installed dependency must not be fetched again on the next build.
    let second = run(&project, &["--build-only", "-j", "2"]);
    success(&second);
    assert!(!String::from_utf8_lossy(&second.stderr).contains("Missing dependencies:"));
}

#[test]
fn no_fetch_leaves_missing_dependencies_for_the_build_to_report() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let output = run(&project, &["--build-only", "--no-fetch"]);
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Missing dependencies:"));
    assert!(!project.join(".ccgo/deps/logcomm").exists());
    assert!(project.join("configure-started").exists());
}

#[test]
fn fetch_failure_stops_before_configuring_tests() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let config = fs::read_to_string(project.join("CCGO.toml"))
        .unwrap()
        .replace("../logcomm", "../missing");
    fs::write(project.join("CCGO.toml"), config).unwrap();
    let output = run(&project, &["--build-only"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Missing dependencies: logcomm"));
    assert!(!project.join("configure-started").exists());
}

#[test]
fn listing_and_running_existing_tests_do_not_fetch() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    for flag in ["--list", "--run-only"] {
        let output = run(&project, &[flag]);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Missing dependencies:"));
        assert!(!project.join(".ccgo/deps/logcomm").exists());
        assert!(!project.join("configure-started").exists());
    }
}

#[test]
#[cfg(target_os = "macos")]
fn tests_honor_explicit_macos_minimum_version() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());
    let config = fs::read_to_string(project.join("CCGO.toml")).unwrap();
    fs::write(
        project.join("CCGO.toml"),
        format!("{config}\n[platforms.macos]\nmin_version = '12.0'\n"),
    )
    .unwrap();
    success(&run(&project, &["--build-only", "-j", "2"]));
    let cache = fs::read_to_string(project.join("ccgo_build/debug/tests/CMakeCache.txt")).unwrap();
    assert!(cache.contains("CMAKE_OSX_DEPLOYMENT_TARGET:STRING=12.0"));
}
