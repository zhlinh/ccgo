use std::{fs, process::Command};

#[test]
fn cmake_utils_selects_static_crt_for_all_configurations() {
    check_runtime("MT");
}

#[test]
fn cmake_utils_supports_dynamic_crt_override() {
    check_runtime("MD");
}

fn check_runtime(selected: &str) {
    let temp = tempfile::tempdir().unwrap();
    let mut source = r#"
cmake_minimum_required(VERSION 3.15)
project(runtime_probe LANGUAGES CXX)
# Exercise the MSVC configuration without requiring a Windows compiler.
set(APPLE FALSE)
set(ANDROID FALSE)
set(OHOS FALSE)
set(MSVC TRUE)
foreach(lang C CXX)
    foreach(config DEBUG RELEASE RELWITHDEBINFO MINSIZEREL)
        set(CMAKE_${lang}_FLAGS_${config} "/MD")
    endforeach()
    set(CMAKE_${lang}_FLAGS_DEBUG "/MDd")
endforeach()
include("${CCGO_CMAKE_DIR}/CMakeUtils.cmake")
file(WRITE "${CMAKE_BINARY_DIR}/probe.cpp" "int probe() { return 0; }\n")
add_library(probe STATIC "${CMAKE_BINARY_DIR}/probe.cpp")
get_target_property(runtime probe MSVC_RUNTIME_LIBRARY)
if(NOT runtime STREQUAL "MultiThreaded$<$<CONFIG:Debug>:Debug>")
    message(FATAL_ERROR "Unexpected target runtime: ${runtime}")
endif()
foreach(lang C CXX)
    foreach(config DEBUG RELEASE RELWITHDEBINFO MINSIZEREL)
        set(flags "${CMAKE_${lang}_FLAGS_${config}}")
        if(flags MATCHES "/MD")
            message(FATAL_ERROR "Dynamic CRT remains in ${lang} ${config}: ${flags}")
        endif()
        if(config STREQUAL "DEBUG")
            if(NOT flags MATCHES "/MTd")
                message(FATAL_ERROR "Missing debug static CRT: ${flags}")
            endif()
        elseif(NOT flags MATCHES "/MT")
            message(FATAL_ERROR "Missing static CRT: ${flags}")
        endif()
    endforeach()
endforeach()
"#
    .to_string();
    if selected == "MD" {
        source = source
            .replace(
                "MultiThreaded$<$<CONFIG:Debug>:Debug>",
                "MultiThreaded$<$<CONFIG:Debug>:Debug>DLL",
            )
            .replace("/MD", "/TEMP")
            .replace("/MT", "/MD")
            .replace("/TEMP", "/MT");
    }
    fs::write(temp.path().join("CMakeLists.txt"), source).unwrap();
    let output = Command::new("cmake")
        .arg(format!("-DCCGO_MSVC_RUNTIME_LIBRARY={selected}"))
        .arg("-S")
        .arg(temp.path())
        .arg("-B")
        .arg(temp.path().join("build"))
        .arg(format!(
            "-DCCGO_CMAKE_DIR={}/cmake",
            env!("CARGO_MANIFEST_DIR")
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn windows_dependencies_use_the_selected_architecture_and_compiler() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CMakeLists.txt"), r#"
cmake_minimum_required(VERSION 3.15)
project(dependency_probe NONE)
include("${CCGO_CMAKE_DIR}/FindCCGODependencies.cmake")
set(CMAKE_SYSTEM_NAME Windows)
foreach(layout current legacy)
foreach(compiler msvc mingw)
    set(MSVC FALSE)
    set(MINGW FALSE)
    if(compiler STREQUAL "msvc")
        set(MSVC TRUE)
        set(extension lib)
    else()
        set(MINGW TRUE)
        set(extension a)
    endif()
    foreach(arch x86_64 aarch64)
        set(CMAKE_SYSTEM_PROCESSOR "${arch}")
        ccgo_detect_architecture(detected)
        if(NOT detected STREQUAL arch)
            message(FATAL_ERROR "Expected ${arch}, got ${detected}")
        endif()
        set(dep "${CMAKE_BINARY_DIR}/dep-${layout}")
        if(layout STREQUAL "current")
            set(expected "${dep}/lib/windows/static/${compiler}/${arch}/probe.${extension}")
        else()
            set(expected "${dep}/lib/windows/static/${arch}/${compiler}/probe.${extension}")
        endif()
        file(WRITE "${expected}" "library")
        ccgo_find_dependency_libraries(probe "${dep}" windows "${detected}" static)
        if(NOT CCGO_DEPENDENCY_PROBE_LIBRARIES STREQUAL expected)
            message(FATAL_ERROR "Wrong dependency: ${CCGO_DEPENDENCY_PROBE_LIBRARIES}; expected ${expected}")
        endif()
    endforeach()
endforeach()
endforeach()
"#).unwrap();
    let output = Command::new("cmake")
        .arg("-S")
        .arg(temp.path())
        .arg("-B")
        .arg(temp.path().join("build"))
        .arg(format!(
            "-DCCGO_CMAKE_DIR={}/cmake",
            env!("CARGO_MANIFEST_DIR")
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn configure_windows_probe(source: &str) -> std::process::Output {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("CMakeLists.txt"), source).unwrap();
    Command::new("cmake")
        .arg("-S")
        .arg(temp.path())
        .arg("-B")
        .arg(temp.path().join("build"))
        .arg(format!(
            "-DCCGO_CMAKE_DIR={}/cmake",
            env!("CARGO_MANIFEST_DIR")
        ))
        .output()
        .unwrap()
}

#[test]
fn windows_target_architecture_takes_precedence_over_the_host() {
    let output = configure_windows_probe(
        r#"
cmake_minimum_required(VERSION 3.15)
project(architecture_probe NONE)
include("${CCGO_CMAKE_DIR}/FindCCGODependencies.cmake")
set(CMAKE_SYSTEM_NAME Windows)
function(check expected)
    ccgo_detect_architecture(actual)
    if(NOT actual STREQUAL expected)
        message(FATAL_ERROR "Expected ${expected}, got ${actual}")
    endif()
endfunction()
set(CMAKE_SYSTEM_PROCESSOR AMD64)
set(CMAKE_GENERATOR_PLATFORM Win32)
check(x86)
set(CMAKE_GENERATOR_PLATFORM ARM64)
check(aarch64)
set(CMAKE_SYSTEM_PROCESSOR ARM64)
set(CMAKE_GENERATOR_PLATFORM "x64,version=10.0")
check(x86_64)
set(CMAKE_GENERATOR_PLATFORM "")
set(CMAKE_VS_PLATFORM_NAME Win32)
check(x86)
set(CMAKE_VS_PLATFORM_NAME "")
set(CMAKE_CXX_COMPILER_ARCHITECTURE_ID X86)
check(x86)
set(CMAKE_CXX_COMPILER_ARCHITECTURE_ID "")
set(CMAKE_CXX_COMPILER_TARGET i686-w64-windows-gnu)
check(x86)
set(CMAKE_CXX_COMPILER_TARGET aarch64-pc-windows-msvc)
check(aarch64)
set(CCGO_TARGET_ARCH x86_64)
check(x86_64)
set(CCGO_TARGET_ARCH "")
set(CMAKE_CXX_COMPILER_TARGET "")
set(CMAKE_SYSTEM_PROCESSOR i686)
check(x86)
set(CMAKE_SYSTEM_PROCESSOR aarch64)
check(aarch64)
"#,
    );
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn windows_shared_dependencies_link_import_libraries_and_keep_dlls_separate() {
    let output = configure_windows_probe(
        r#"
cmake_minimum_required(VERSION 3.15)
project(shared_probe LANGUAGES CXX)
include("${CCGO_CMAKE_DIR}/FindCCGODependencies.cmake")
file(WRITE "${CMAKE_BINARY_DIR}/probe.cpp" "int probe() { return 0; }\n")
foreach(layout current legacy)
    foreach(compiler msvc mingw)
        set(MSVC FALSE)
        set(MINGW FALSE)
        if(compiler STREQUAL "msvc")
            set(MSVC TRUE)
            set(import_name probe.lib)
        else()
            set(MINGW TRUE)
            set(import_name libprobe.dll.a)
        endif()
        foreach(arch x86 x86_64 aarch64)
            set(dep "${CMAKE_BINARY_DIR}/${layout}")
            if(layout STREQUAL "current")
                set(lib_dir "${dep}/lib/windows/shared/${compiler}/${arch}")
            else()
                set(lib_dir "${dep}/lib/windows/shared/${arch}/${compiler}")
            endif()
            file(WRITE "${lib_dir}/probe.dll" "runtime")
            file(WRITE "${lib_dir}/${import_name}" "import")
            ccgo_find_dependency_libraries(probe "${dep}" windows "${arch}" shared)
            if(NOT CCGO_DEPENDENCY_PROBE_SHARED_LIBRARIES STREQUAL "${lib_dir}/${import_name}")
                message(FATAL_ERROR "Wrong import library: ${CCGO_DEPENDENCY_PROBE_SHARED_LIBRARIES}")
            endif()
            if(NOT CCGO_DEPENDENCY_PROBE_RUNTIME_FILES STREQUAL "${lib_dir}/probe.dll")
                message(FATAL_ERROR "Wrong runtime: ${CCGO_DEPENDENCY_PROBE_RUNTIME_FILES}")
            endif()
            set(target "consumer_${layout}_${compiler}_${arch}")
            add_library(${target} STATIC "${CMAKE_BINARY_DIR}/probe.cpp")
            ccgo_link_dependency(${target} probe)
            get_target_property(links ${target} LINK_LIBRARIES)
            if(NOT links STREQUAL "${lib_dir}/${import_name}")
                message(FATAL_ERROR "DLL passed to linker: ${links}")
            endif()
        endforeach()
    endforeach()
endforeach()
"#,
    );
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn combined_output(output: &std::process::Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    // CMake wraps long paths, so collapse whitespace before matching messages.
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn windows_dll_without_an_import_library_reports_the_missing_file() {
    let output = configure_windows_probe(
        r#"
cmake_minimum_required(VERSION 3.15)
project(missing_import NONE)
include("${CCGO_CMAKE_DIR}/FindCCGODependencies.cmake")
set(MSVC TRUE)
file(WRITE "${CMAKE_BINARY_DIR}/dep/lib/windows/shared/msvc/x86/probe.dll" "runtime")
ccgo_find_dependency_libraries(probe "${CMAKE_BINARY_DIR}/dep" windows x86 shared)
"#,
    );
    assert!(!output.status.success());
    let output = combined_output(&output);
    assert!(output.contains("no import library"), "{output}");
}
