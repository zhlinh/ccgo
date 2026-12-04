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
