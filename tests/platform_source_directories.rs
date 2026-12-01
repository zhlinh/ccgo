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

fn write(root: &Path, name: &str, contents: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[test]
fn compiler_directories_are_exclusive_at_every_depth() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for file in [
        "module/common.cc",
        "module/windows/common.cc",
        "module/win/common.cc",
        "module/windows/deep/nested.cc",
        "module/windows/mingw/deep/only.cc",
        "module/windows/msvc/deep/only.cc",
        "mingw/top.cc",
        "msvc/top.cc",
        "mingw_only/mingw/only.cc",
        "msvc_only/msvc/only.cc",
        "module/linux/only.cc",
    ] {
        write(root, &format!("src/{file}"), "// fixture\n");
    }
    write(
        root,
        "CMakeLists.txt",
        r#"
cmake_minimum_required(VERSION 3.18)
project(source_filters NONE)
include("${FUNCTIONS}")
function(check_case mode)
    foreach(flag WIN32 UNIX MSVC MINGW CCGO_MSVC_COMPATIBLE APPLE ANDROID OHOS IOS)
        set(${flag} FALSE)
    endforeach()
    set(CMAKE_SYSTEM_NAME Generic)
    if(mode STREQUAL "linux")
        set(UNIX TRUE)
        set(CMAKE_SYSTEM_NAME Linux)
    else()
        set(WIN32 TRUE)
        set(CMAKE_SYSTEM_NAME Windows)
        if(mode STREQUAL "mingw")
            set(MINGW TRUE)
        elseif(mode STREQUAL "msvc")
            set(MSVC TRUE)
        elseif(mode STREQUAL "clang-cl")
            set(CCGO_MSVC_COMPATIBLE TRUE)
        endif()
    endif()
    add_sub_layer_sources_recursively(sources "${CMAKE_SOURCE_DIR}/src")
    file(WRITE "${CMAKE_BINARY_DIR}/${mode}-sources.txt" "${sources}")
    get_subdirectories(modules "${CMAKE_SOURCE_DIR}/src")
    file(WRITE "${CMAKE_BINARY_DIR}/${mode}-modules.txt" "${modules}")
endfunction()
foreach(mode mingw msvc clang-cl windows linux)
    check_case("${mode}")
endforeach()
"#,
    );
    let build = root.join("build");
    run(Command::new("cmake")
        .arg("-S")
        .arg(root)
        .arg("-B")
        .arg(&build)
        .arg(format!(
            "-DFUNCTIONS={}/cmake/CMakeFunctions.cmake",
            env!("CARGO_MANIFEST_DIR")
        )));
    for mode in ["mingw", "msvc", "clang-cl", "windows", "linux"] {
        let sources = fs::read_to_string(build.join(format!("{mode}-sources.txt"))).unwrap();
        let modules = fs::read_to_string(build.join(format!("{mode}-modules.txt"))).unwrap();
        assert!(sources.contains("module/common.cc"));
        assert_eq!(
            sources.contains("module/windows/deep/nested.cc"),
            mode != "linux",
            "{mode}: {sources}"
        );
        assert_eq!(sources.contains("module/win/common.cc"), mode != "linux");
        assert_eq!(
            sources.contains("/mingw/"),
            mode == "mingw",
            "{mode}: {sources}"
        );
        assert_eq!(
            sources.contains("/msvc/"),
            mode == "msvc" || mode == "clang-cl",
            "{mode}: {sources}"
        );
        assert_eq!(sources.contains("/linux/"), mode == "linux");
        assert_eq!(
            modules.split(';').any(|name| name == "mingw_only"),
            mode == "mingw"
        );
        assert_eq!(
            modules.split(';').any(|name| name == "msvc_only"),
            mode == "msvc" || mode == "clang-cl"
        );
    }
}

#[test]
#[cfg(unix)]
fn mingw_build_uses_windows_and_mingw_sources_and_custom_system_libraries() {
    if which::which("x86_64-w64-mingw32-g++").is_err() {
        eprintln!("Skipping MinGW compilation: cross compiler is unavailable");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "CCGO.toml",
        r#"
[package]
name = "compiler_fixture"
version = "1.0.0"
[platforms.windows.build.cmake]
link_libraries = ["ws2_32", "iphlpapi"]
"#,
    );
    write(
        root,
        "CMakeLists.txt",
        r#"
cmake_minimum_required(VERSION 3.19)
project(compiler_fixture C CXX)
include("${CCGO_CMAKE_DIR}/CMakeFunctions.cmake")
add_sub_layer_sources_recursively(sources "${CMAKE_SOURCE_DIR}/src")
file(WRITE "${CMAKE_BINARY_DIR}/selected-sources.txt" "${sources}")
add_library(compiler_fixture SHARED ${sources})
install(TARGETS compiler_fixture RUNTIME DESTINATION lib ARCHIVE DESTINATION lib)
"#,
    );
    write(
        root,
        "src/api.cc",
        r#"
#include <winsock2.h>
#include <iphlpapi.h>
int windows_common();
int mingw_only();
extern "C" __declspec(dllexport) int probe() {
    WSADATA data;
    int status = WSAStartup(MAKEWORD(2, 2), &data);
    ULONG size = 0;
    GetAdaptersAddresses(AF_UNSPEC, 0, nullptr, nullptr, &size);
    if (status == 0) WSACleanup();
    return windows_common() + mingw_only();
}
"#,
    );
    write(
        root,
        "src/platform/windows/deep/common.cc",
        "int windows_common() { return 7; }\n",
    );
    write(
        root,
        "src/platform/mingw/only.cc",
        "int mingw_only() { return 35; }\n",
    );
    write(
        root,
        "src/platform/msvc/only.cc",
        "#error MSVC-only implementation leaked into MinGW\n",
    );
    write(
        root,
        "src/platform/linux/only.cc",
        "#error Linux implementation leaked into Windows\n",
    );
    run(Command::new(env!("CARGO_BIN_EXE_ccgo"))
        .current_dir(root)
        .env(
            "CCGO_CMAKE_DIR",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("cmake"),
        )
        .args([
            "build",
            "windows",
            "--toolchain",
            "mingw",
            "--arch",
            "x86_64",
            "--build-as",
            "shared",
            "--release",
            "--native-only",
            "--no-fetch",
            "--cache",
            "none",
            "-j",
            "2",
        ]));
    let build = root.join("ccgo_build/release/windows/shared/x86_64/mingw");
    let sources = fs::read_to_string(build.join("selected-sources.txt")).unwrap();
    assert!(sources.contains("/windows/deep/common.cc"));
    assert!(sources.contains("/mingw/only.cc"));
    assert!(!sources.contains("/msvc/"));
    assert!(!sources.contains("/linux/"));
    let mut link =
        fs::read_to_string(build.join("CMakeFiles/compiler_fixture.dir/link.txt")).unwrap();
    let response = build.join("CMakeFiles/compiler_fixture.dir/linklibs.rsp");
    if response.is_file() {
        link.push_str(&fs::read_to_string(response).unwrap());
    }
    assert!(link.contains("ws2_32"), "{link}");
    assert!(link.contains("iphlpapi"), "{link}");
    assert!(root
        .join("target/release/windows/COMPILER_FIXTURE_WINDOWS_SDK-1.0.0.zip")
        .exists());
}
