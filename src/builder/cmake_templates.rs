//! Embedded CMake template files
//!
//! This module embeds CMake templates into the Rust binary for zero Python dependency.
//! Templates are extracted from Python ccgo's build_scripts/cmake/ directory.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};

// Embed main CMake utility files
const CMAKE_UTILS: &str = include_str!("../../cmake/CMakeUtils.cmake");
const CMAKE_CONFIG: &str = include_str!("../../cmake/CMakeConfig.cmake");
const CMAKE_FUNCTIONS: &str = include_str!("../../cmake/CMakeFunctions.cmake");
const CMAKE_EXTRA_FLAGS: &str = include_str!("../../cmake/CMakeExtraFlags.cmake");
const CCGO_DEPENDENCIES: &str = include_str!("../../cmake/CCGODependencies.cmake");
const FIND_CCGO_DEPENDENCIES: &str = include_str!("../../cmake/FindCCGODependencies.cmake");

// Embed toolchain files
const IOS_TOOLCHAIN: &str = include_str!("../../cmake/ios.toolchain.cmake");
const TVOS_TOOLCHAIN: &str = include_str!("../../cmake/tvos.toolchain.cmake");
const WATCHOS_TOOLCHAIN: &str = include_str!("../../cmake/watchos.toolchain.cmake");
const WINDOWS_MSVC_TOOLCHAIN: &str = include_str!("../../cmake/windows-msvc.toolchain.cmake");

// Embed template files
const TEMPLATE_ROOT_CMAKELISTS: &str = include_str!("../../cmake/template/Root.CMakeLists.txt.in");
const TEMPLATE_SRC_CMAKELISTS: &str = include_str!("../../cmake/template/Src.CMakeLists.txt.in");
const TEMPLATE_TESTS_CMAKELISTS: &str =
    include_str!("../../cmake/template/Tests.CMakeLists.txt.in");
const TEMPLATE_BENCHES_CMAKELISTS: &str =
    include_str!("../../cmake/template/Benches.CMakeLists.txt.in");
const TEMPLATE_THIRD_PARTY_CMAKELISTS: &str =
    include_str!("../../cmake/template/ThirdParty.CMakeLists.txt.in");
const TEMPLATE_EXTERNAL_CMAKELISTS: &str =
    include_str!("../../cmake/template/External.CMakeLists.txt.in");
const TEMPLATE_EXTERNAL_DOWNLOAD: &str =
    include_str!("../../cmake/template/External.Download.txt.in");
const TEMPLATE_SRC_SUBDIR_CMAKELISTS: &str =
    include_str!("../../cmake/template/Src.SubDir.CMakeLists.txt.in");

// Explicit dependency discovery roots. Older cached copies hardcoded the
// dependency scan directories; patch them in place so variant overlays can be
// selected via CCGO_VENDOR_DIR / CCGO_DEPS_DIR without overwriting user edits.
const FIND_DEPS_EXPLICIT_ROOTS_OLD: &str = r#"    set(CCGO_DEP_DIRS
        "${PROJECT_ROOT}/vendor"        # Vendored dependencies (highest priority)
        "${PROJECT_ROOT}/.ccgo/deps"    # Dependencies from 'ccgo install'
        "${PROJECT_ROOT}/third_party"   # Manual third-party libraries (lowest priority)
    )"#;
const FIND_DEPS_EXPLICIT_ROOTS_NEW: &str = r#"    if(NOT DEFINED CCGO_VENDOR_DIR)
        set(CCGO_VENDOR_DIR "${PROJECT_ROOT}/vendor")
    endif()
    if(NOT DEFINED CCGO_DEPS_DIR)
        set(CCGO_DEPS_DIR "${PROJECT_ROOT}/.ccgo/deps")
    endif()
    set(CCGO_DEP_DIRS
        "${CCGO_VENDOR_DIR}"    # Vendored dependencies (highest priority)
        "${CCGO_DEPS_DIR}"      # Dependencies from 'ccgo install'
        "${PROJECT_ROOT}/third_party"   # Manual third-party libraries (lowest priority)
    )"#;

// Root.CMakeLists.txt.in used to re-glob the raw dependency directories and
// link every directory it found. That bypassed CCGO_DEPS_DIR / CCGO_VENDOR_DIR,
// so variant-only deps were discovered (by find_ccgo_dependencies) but never
// linked, and base deps were re-linked even when a variant overlay removed
// them. The linking loops now iterate CCGO_DEPENDENCY_NAMES (the effective
// discovered set), so the cached template must be migrated in place.
const ROOT_LINK_STATIC_OLD: &str = r#"            file(GLOB CCGO_DEP_DIRS "${CMAKE_SOURCE_DIR}/.ccgo/deps/*" "${CMAKE_SOURCE_DIR}/vendor/*" "${CMAKE_SOURCE_DIR}/third_party/*")
            foreach(CCGO_DEP_DIR ${CCGO_DEP_DIRS})
                if(IS_DIRECTORY "${CCGO_DEP_DIR}")
                    get_filename_component(CCGO_DEP_NAME ${CCGO_DEP_DIR} NAME)
                    string(TOUPPER ${CCGO_DEP_NAME} CCGO_DEP_NAME_UPPER)

                    if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS)
                        target_include_directories(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS})
                    endif()

                    if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                        target_link_libraries(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                    elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                        target_link_libraries(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                    endif()
                endif()
            endforeach()"#;
const ROOT_LINK_STATIC_NEW: &str = r#"            foreach(CCGO_DEP_NAME IN LISTS CCGO_DEPENDENCY_NAMES)
                string(TOUPPER ${CCGO_DEP_NAME} CCGO_DEP_NAME_UPPER)

                if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS)
                    target_include_directories(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS})
                endif()

                if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                    target_link_libraries(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                    target_link_libraries(${STATIC_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                endif()
            endforeach()"#;
const ROOT_LINK_SHARED_OLD: &str = r#"            file(GLOB CCGO_DEP_DIRS "${CMAKE_SOURCE_DIR}/.ccgo/deps/*" "${CMAKE_SOURCE_DIR}/vendor/*" "${CMAKE_SOURCE_DIR}/third_party/*")
            foreach(CCGO_DEP_DIR ${CCGO_DEP_DIRS})
                if(IS_DIRECTORY "${CCGO_DEP_DIR}")
                    get_filename_component(CCGO_DEP_NAME ${CCGO_DEP_DIR} NAME)
                    string(TOUPPER ${CCGO_DEP_NAME} CCGO_DEP_NAME_UPPER)

                    if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS)
                        target_include_directories(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS})
                    endif()

                    # Per-dep linkage: ccgo build passes a hint via
                    # CCGO_DEPENDENCY_<NAME>_LINKAGE. Honor it when the
                    # requested form is available; fall back with a STATUS
                    # message when it's not.
                    set(_linkage "${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_LINKAGE}")
                    if(_linkage STREQUAL "static-embedded" AND CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                        target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                        message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=static-embedded (.a archived into target)")
                    elseif(_linkage STREQUAL "shared-external" AND CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                        target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                        message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=shared-external (DT_NEEDED to dep.so)")
                    elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                        target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                        message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=shared-external (auto, no hint)")
                    elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                        target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                        message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=static-embedded (auto, no .so available)")
                    endif()
                endif()
            endforeach()"#;
const ROOT_LINK_SHARED_NEW: &str = r#"            foreach(CCGO_DEP_NAME IN LISTS CCGO_DEPENDENCY_NAMES)
                string(TOUPPER ${CCGO_DEP_NAME} CCGO_DEP_NAME_UPPER)

                if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS)
                    target_include_directories(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_INCLUDE_DIRS})
                endif()

                # Per-dep linkage: ccgo build passes a hint via
                # CCGO_DEPENDENCY_<NAME>_LINKAGE. Honor it when the
                # requested form is available; fall back with a STATUS
                # message when it's not.
                set(_linkage "${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_LINKAGE}")
                if(_linkage STREQUAL "static-embedded" AND CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                    target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                    message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=static-embedded (.a archived into target)")
                elseif(_linkage STREQUAL "shared-external" AND CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                    target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                    message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=shared-external (DT_NEEDED to dep.so)")
                elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
                    target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
                    message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=shared-external (auto, no hint)")
                elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
                    target_link_libraries(${SHARED_TARGET} PRIVATE ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
                    message(STATUS "[ccgo] ${CCGO_DEP_NAME}: linkage=static-embedded (auto, no .so available)")
                endif()
            endforeach()"#;

// Precise edits update built-in behavior without replacing cached user customizations.
const TEMPLATE_COMPATIBILITY_EDITS: &[(&str, &[(&str, &str)])] = &[
    ("template/Root.CMakeLists.txt.in", &[
        ("            ${GOOGLETEST_NAME}\n            ${TARGET_SRC_LINKS}",
         "            ${GOOGLETEST_NAME}\n            PRIVATE\n            ${TARGET_SRC_LINKS}"),
        ("    set_property(TARGET ${GOOGLETEST_NAME} PROPERTY LINKER_LANGUAGE \"CXX\")",
         "    # Use the discovered dependencies, including binary SDKs in .ccgo/deps/.\n    foreach(CCGO_TEST_DEPENDENCY IN LISTS CCGO_DEPENDENCY_NAMES)\n        ccgo_link_dependency(${GOOGLETEST_NAME} \"${CCGO_TEST_DEPENDENCY}\")\n    endforeach()\n    set_property(TARGET ${GOOGLETEST_NAME} PROPERTY LINKER_LANGUAGE \"CXX\")"),
        (ROOT_LINK_STATIC_OLD, ROOT_LINK_STATIC_NEW),
        (ROOT_LINK_SHARED_OLD, ROOT_LINK_SHARED_NEW),
    ]),
    ("FindCCGODependencies.cmake", &[
        ("    # Parse CCGO_DEPENDENCY_LINKAGES (passed by ccgo build) into per-dep variables.",
         "    set(CCGO_DEPENDENCY_NAMES \"${FOUND_DEP_NAMES}\" PARENT_SCOPE)\n\n    # Parse CCGO_DEPENDENCY_LINKAGES (passed by ccgo build) into per-dep variables."),
        ("                    endif()\n\n                    # Export both static and shared libraries",
         "                    elseif(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES)\n                        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)\n                        message(STATUS \"  - Libraries (shared fallback): ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES}\")\n                    endif()\n\n                    # Export both static and shared libraries"),
        ("    message(STATUS \"CCGO Dependencies: Linked ${DEP_NAME} to ${TARGET_NAME}\")",
         "    # Tests run from the install directory, where CMake strips the build RPATH.\n    if(UNIX)\n        foreach(_library IN LISTS CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES)\n            if(_library MATCHES \"\\\\.(so(\\\\.[0-9.]+)?|dylib|framework|xcframework)$\")\n                get_filename_component(_runtime_dir \"${_library}\" DIRECTORY)\n                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY BUILD_RPATH \"${_runtime_dir}\")\n                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY INSTALL_RPATH \"${_runtime_dir}\")\n            endif()\n        endforeach()\n    endif()\n\n    message(STATUS \"CCGO Dependencies: Linked ${DEP_NAME} to ${TARGET_NAME}\")"),
        (FIND_DEPS_EXPLICIT_ROOTS_OLD, FIND_DEPS_EXPLICIT_ROOTS_NEW),
    ]),
    ("CMakeFunctions.cmake", &[
        ("function(add_subdirectories_recursively out_dir_list root_dir)",
         "# Shared by recursive collection and top-level module discovery.\nfunction(ccgo_source_directory_enabled output directory_name)\n    set(enabled FALSE)\n    if((${directory_name} STREQUAL \"android\") OR(${directory_name} STREQUAL \"jni\"))\n        if(ANDROID)\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"ohos\") OR(${directory_name} STREQUAL \"napi\"))\n        if(OHOS)\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"ios\"))\n        if(APPLE AND IOS)\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"macos\") OR(${directory_name} STREQUAL \"osx\"))\n        if(APPLE AND(NOT IOS))\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"oni\") OR(${directory_name} STREQUAL \"apple\"))\n        # oni is macOS and iOS\n        if(APPLE)\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"windows\") OR(${directory_name} STREQUAL \"win\"))\n        if(WIN32 OR MSVC OR MINGW OR CCGO_MSVC_COMPATIBLE OR CMAKE_SYSTEM_NAME STREQUAL \"Windows\")\n            set(enabled TRUE)\n        endif()\n    elseif(directory_name STREQUAL \"mingw\")\n        if(MINGW)\n            set(enabled TRUE)\n        endif()\n    elseif(directory_name STREQUAL \"msvc\")\n        if((MSVC OR CCGO_MSVC_COMPATIBLE) AND NOT MINGW)\n            set(enabled TRUE)\n        endif()\n    elseif((${directory_name} STREQUAL \"linux\"))\n        # linux\n        if(UNIX AND(NOT APPLE) AND(NOT ANDROID))\n            set(enabled TRUE)\n        endif()\n    else()\n        set(enabled TRUE)\n    endif()\n    set(${output} \"${enabled}\" PARENT_SCOPE)\nendfunction()\n\nfunction(add_subdirectories_recursively out_dir_list root_dir)"),
        ("                if((${base_subdirectory} STREQUAL \"android\") OR(${base_subdirectory} STREQUAL \"jni\"))\n                    if(ANDROID)\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"ohos\") OR(${base_subdirectory} STREQUAL \"napi\"))\n                    if(OHOS)\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"ios\"))\n                    if(APPLE AND IOS)\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"macos\") OR(${base_subdirectory} STREQUAL \"osx\"))\n                    if(APPLE AND(NOT IOS))\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"oni\") OR(${base_subdirectory} STREQUAL \"apple\"))\n                    # oni is macOS and iOS\n                    if(APPLE)\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"windows\") OR(${base_subdirectory} STREQUAL \"win\"))\n                    if(MSVC)\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                elseif((${base_subdirectory} STREQUAL \"linux\"))\n                    # linux\n                    if(UNIX AND(NOT APPLE) AND(NOT ANDROID))\n                        set(temp_subdirectory_valid TRUE)\n                    endif()\n                else()\n                    set(temp_subdirectory_valid TRUE)\n                endif()\n",
         "                ccgo_source_directory_enabled(temp_subdirectory_valid \"${base_subdirectory}\")\n"),
        ("list(APPEND dir_stack ${cur_dir}/${subdirectory})",
         "list(APPEND dir_stack ${root_dir}/${subdirectory})"),
        ("function(add_sub_layer_sources_recursively output_src_files input_source_dir)\n",
         "function(add_sub_layer_sources_recursively output_src_files input_source_dir)\n    get_filename_component(_root_name \"${input_source_dir}\" NAME)\n    ccgo_source_directory_enabled(_root_enabled \"${_root_name}\")\n    if(NOT _root_enabled)\n        set(${output_src_files} \"\" PARENT_SCOPE)\n        return()\n    endif()\n"),
        ("            file(GLOB_RECURSE TARGET_FILES\n                \"${TEMP_CHILD_PATH}/*.cc\"\n                \"${TEMP_CHILD_PATH}/*.c\"\n                \"${TEMP_CHILD_PATH}/*.cpp\"\n                \"${TEMP_CHILD_PATH}/*.mm\"\n                \"${TEMP_CHILD_PATH}/*.m\"\n            )\n\n            if(TARGET_FILES)\n                list(APPEND DIR_LIST ${child})\n            endif()",
         "            file(GLOB_RECURSE TARGET_FILES RELATIVE \"${dir_path}\"\n                \"${TEMP_CHILD_PATH}/*.cc\"\n                \"${TEMP_CHILD_PATH}/*.c\"\n                \"${TEMP_CHILD_PATH}/*.cpp\"\n                \"${TEMP_CHILD_PATH}/*.mm\"\n                \"${TEMP_CHILD_PATH}/*.m\"\n            )\n            foreach(_source IN LISTS TARGET_FILES)\n                string(REPLACE \"/\" \";\" _parts \"${_source}\")\n                set(_source_enabled TRUE)\n                foreach(_part IN LISTS _parts)\n                    ccgo_source_directory_enabled(_part_enabled \"${_part}\")\n                    if(NOT _part_enabled)\n                        set(_source_enabled FALSE)\n                        break()\n                    endif()\n                endforeach()\n                if(_source_enabled)\n                    list(APPEND DIR_LIST ${child})\n                    break()\n                endif()\n            endforeach()"),
        ("# - windows, win: Only included when building for Windows (MSVC)",
         "# - windows, win: Shared Windows sources (MSVC, MSVC-compatible Clang, MinGW)\n# - mingw: Only included with MINGW\n# - msvc: Only included with MSVC/MSVC-compatible Clang, excluding MinGW"),
    ]),

];

const WINDOWS_LEGACY_SECTION_0: &[&str] = &[
    r#"    elseif(CMAKE_SYSTEM_NAME STREQUAL "Windows")
        set(${OUT_ARCH} "x64" PARENT_SCOPE)
"#,
    r#"    elseif(CMAKE_SYSTEM_NAME STREQUAL "Windows")
        if(CMAKE_GENERATOR_PLATFORM STREQUAL "ARM64" OR CMAKE_SYSTEM_PROCESSOR MATCHES "^(aarch64|arm64|ARM64)$")
            set(${OUT_ARCH} "aarch64" PARENT_SCOPE)
        elseif(CMAKE_GENERATOR_PLATFORM STREQUAL "Win32")
            set(${OUT_ARCH} "x86" PARENT_SCOPE)
        else()
            set(${OUT_ARCH} "x86_64" PARENT_SCOPE)
        endif()
"#,
];

const WINDOWS_LEGACY_SECTION_1: &[&str] = &[
    r#"    # Determine library directory based on platform and architecture
    set(LIB_DIR "${DEP_PATH}/lib/${PLATFORM}")

    # Check for link type subdirectory (static or shared)
    if(EXISTS "${LIB_DIR}/${LINK_TYPE}")
        set(LIB_DIR "${LIB_DIR}/${LINK_TYPE}")
    endif()

    # Add architecture subdirectory for platforms that use it
    if(ARCH AND EXISTS "${LIB_DIR}/${ARCH}")
        set(LIB_DIR "${LIB_DIR}/${ARCH}")
    endif()

    if(NOT EXISTS "${LIB_DIR}")
        message(WARNING "Library directory not found for ${DEP_NAME}: ${LIB_DIR}")
        return()
    endif()

"#,
    r#"    # Determine library directory based on platform and architecture
    set(LIB_DIR "${DEP_PATH}/lib/${PLATFORM}")

    # Check for link type subdirectory (static or shared)
    if(EXISTS "${LIB_DIR}/${LINK_TYPE}")
        set(LIB_DIR "${LIB_DIR}/${LINK_TYPE}")
    endif()

    # Add architecture subdirectory for platforms that use it
    if(ARCH AND EXISTS "${LIB_DIR}/${ARCH}")
        set(LIB_DIR "${LIB_DIR}/${ARCH}")
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "x86_64" AND EXISTS "${LIB_DIR}/x64")
        set(LIB_DIR "${LIB_DIR}/x64")
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "aarch64" AND EXISTS "${LIB_DIR}/arm64")
        set(LIB_DIR "${LIB_DIR}/arm64")
    endif()

    if(PLATFORM STREQUAL "windows")
        if(MSVC AND EXISTS "${LIB_DIR}/msvc")
            set(LIB_DIR "${LIB_DIR}/msvc")
        elseif(MINGW AND EXISTS "${LIB_DIR}/mingw")
            set(LIB_DIR "${LIB_DIR}/mingw")
        endif()
    endif()

    if(NOT EXISTS "${LIB_DIR}")
        message(WARNING "Library directory not found for ${DEP_NAME}: ${LIB_DIR}")
        return()
    endif()

"#,
    r#"    # Determine library directory based on platform and architecture
    set(LIB_DIR "${DEP_PATH}/lib/${PLATFORM}")

    # Check for link type subdirectory (static or shared)
    if(EXISTS "${LIB_DIR}/${LINK_TYPE}")
        set(LIB_DIR "${LIB_DIR}/${LINK_TYPE}")
    endif()

    # Current Windows SDKs group architectures under the compiler directory.
    # Keep the compiler lookup after architecture selection for older SDKs.
    if(PLATFORM STREQUAL "windows")
        if(MSVC AND EXISTS "${LIB_DIR}/msvc")
            set(LIB_DIR "${LIB_DIR}/msvc")
        elseif(MINGW AND EXISTS "${LIB_DIR}/mingw")
            set(LIB_DIR "${LIB_DIR}/mingw")
        endif()
    endif()

    # Add architecture subdirectory for platforms that use it
    if(ARCH AND EXISTS "${LIB_DIR}/${ARCH}")
        set(LIB_DIR "${LIB_DIR}/${ARCH}")
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "x86_64" AND EXISTS "${LIB_DIR}/x64")
        set(LIB_DIR "${LIB_DIR}/x64")
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "aarch64" AND EXISTS "${LIB_DIR}/arm64")
        set(LIB_DIR "${LIB_DIR}/arm64")
    endif()

    if(PLATFORM STREQUAL "windows")
        if(MSVC AND EXISTS "${LIB_DIR}/msvc")
            set(LIB_DIR "${LIB_DIR}/msvc")
        elseif(MINGW AND EXISTS "${LIB_DIR}/mingw")
            set(LIB_DIR "${LIB_DIR}/mingw")
        endif()
    endif()

    if(NOT EXISTS "${LIB_DIR}")
        message(WARNING "Library directory not found for ${DEP_NAME}: ${LIB_DIR}")
        return()
    endif()

"#,
];

const WINDOWS_LEGACY_SECTION_2: &[&str] = &[
    r#"    elseif(PLATFORM STREQUAL "windows")
        if(LINK_TYPE STREQUAL "static")
            file(GLOB LIB_FILES "${LIB_DIR}/*.lib")
        else()
            file(GLOB LIB_FILES "${LIB_DIR}/*.dll" "${LIB_DIR}/*.lib")
        endif()
"#,
    r#"    elseif(PLATFORM STREQUAL "windows")
        if(MINGW AND LINK_TYPE STREQUAL "static")
            file(GLOB LIB_FILES "${LIB_DIR}/*.a")
        elseif(MINGW)
            file(GLOB LIB_FILES "${LIB_DIR}/*.dll" "${LIB_DIR}/*.dll.a")
        elseif(LINK_TYPE STREQUAL "static")
            file(GLOB LIB_FILES "${LIB_DIR}/*.lib")
        else()
            file(GLOB LIB_FILES "${LIB_DIR}/*.dll" "${LIB_DIR}/*.lib")
        endif()
"#,
];

fn template_section<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let offset = source.find(start).expect("built-in CMake section start");
    let tail = &source[offset..];
    &tail[..tail.find(end).expect("built-in CMake section end")]
}

/// Normalize line endings so LF-based markers match on Windows checkouts.
fn normalize_line_endings(content: &str) -> String {
    content.replace("\r\n", "\n")
}

/// Append a line (plus its line ending) without embedding `\n` inside a longer literal.
fn push_line(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

/// The embedded template may be checked out with CRLF line endings on Windows.
fn builtin_find_dependencies() -> String {
    normalize_line_endings(FIND_CCGO_DEPENDENCIES)
}

fn migrate_windows_dependencies(content: &str) -> String {
    let mut updated = content.to_string();
    let builtin = builtin_find_dependencies();
    let sections = [
        (
            WINDOWS_LEGACY_SECTION_0,
            template_section(
                &builtin[builtin
                    .find("function(ccgo_detect_architecture ")
                    .expect("built-in ccgo_detect_architecture")..],
                "    elseif(CMAKE_SYSTEM_NAME STREQUAL \"Windows\")\n",
                "    elseif(OHOS)",
            ),
        ),
        (
            WINDOWS_LEGACY_SECTION_1,
            template_section(
                &builtin,
                "    # Determine library directory based on platform and architecture\n",
                "    # Find libraries based on platform",
            ),
        ),
        (
            WINDOWS_LEGACY_SECTION_2,
            template_section(
                &builtin,
                "    elseif(PLATFORM STREQUAL \"windows\")\n",
                "    elseif(PLATFORM STREQUAL \"linux\")",
            ),
        ),
    ];
    for (legacy, current) in sections {
        for old in legacy {
            updated = updated.replace(old, current);
        }
    }
    for name in [
        "ccgo_find_windows_libraries",
        "ccgo_detect_windows_architecture",
    ] {
        let marker = format!("function({name} ");
        if !updated.contains(&marker) {
            let function = template_section(&builtin, &marker, "\nendfunction()");
            updated.push('\n');
            push_line(&mut updated, function);
            push_line(&mut updated, "endfunction()");
        }
    }
    let libraries_init = "    set(LIBRARIES \"\")";
    let mut initialize = String::new();
    push_line(&mut initialize, libraries_init);
    initialize.push_str("    set(RUNTIME_FILES \"\")");
    if !updated.contains(&initialize) {
        updated = updated.replace(libraries_init, &initialize);
    }
    // DLL locations are kept separate from the import libraries passed to the linker.
    for (shared, export) in [
        (
            "        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES ${LIBRARIES} PARENT_SCOPE)",
            "        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES ${RUNTIME_FILES} PARENT_SCOPE)",
        ),
        (
            "                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)",
            "                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES} PARENT_SCOPE)",
        ),
    ] {
        if !updated.contains(export) {
            let mut replacement = String::new();
            push_line(&mut replacement, shared);
            replacement.push_str(export);
            updated = updated.replace(shared, &replacement);
        }
    }
    updated
}

fn migrate_cached_templates(cmake_dir: &Path) -> Result<()> {
    for (name, edits) in TEMPLATE_COMPATIBILITY_EDITS {
        let path = cmake_dir.join(name);
        if !path.is_file() {
            continue;
        }
        let original = fs::read_to_string(&path)?;
        let mut content = original.replace("\r\n", "\n");
        for (old, new) in *edits {
            if !content.contains(new) {
                content = content.replace(old, new);
            }
        }
        if *name == "FindCCGODependencies.cmake" {
            content = migrate_windows_dependencies(&content);
        }
        if original.contains("\r\n") {
            content = content.replace("\n", "\r\n");
        }
        if content != original {
            fs::write(&path, content)?;
        }
    }
    Ok(())
}

/// Get or create the CMake templates directory
///
/// Templates are written to: ~/.ccgo/cmake/ for persistent caching
/// This avoids recreating files on every build while keeping them user-accessible
pub fn get_cmake_dir() -> Result<PathBuf> {
    // Use user's home directory for persistent storage
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .context("Failed to get home directory from HOME or USERPROFILE env var")?;
    let home = PathBuf::from(home);

    let cmake_dir = home.join(".ccgo/cmake");

    migrate_configuration_types(&cmake_dir)?;
    migrate_cached_templates(&cmake_dir)?;

    // Check if templates are already extracted and up-to-date
    if cmake_dir.exists() && is_templates_current(&cmake_dir) {
        return Ok(cmake_dir);
    }

    // Create directory
    fs::create_dir_all(&cmake_dir)
        .with_context(|| format!("Failed to create CMake directory: {}", cmake_dir.display()))?;

    // Write all template files
    write_templates(&cmake_dir)?;

    Ok(cmake_dir)
}

/// Update the legacy configuration list without replacing user-edited templates.
fn migrate_configuration_types(cmake_dir: &Path) -> Result<()> {
    let path = cmake_dir.join("CMakeUtils.cmake");
    if !path.is_file() {
        return Ok(());
    }
    let content =
        fs::read_to_string(&path).with_context(|| format!("Failed to read {}", path.display()))?;
    let crlf = content.contains("\r\n");
    let mut updated = normalize_line_endings(&content);
    let legacy = "set(CMAKE_CONFIGURATION_TYPES \"Debug;Release\" CACHE STRING \"\" FORCE)";
    updated = updated.replace(
        legacy,
        "set(CMAKE_CONFIGURATION_TYPES \"Debug;Release;RelWithDebInfo;MinSizeRel\" CACHE STRING \"\" FORCE)",
    );
    if crlf {
        updated = updated.replace('\n', "\r\n");
    }
    if updated != content {
        fs::write(&path, updated)
            .with_context(|| format!("Failed to update {}", path.display()))?;
    }
    Ok(())
}

/// Check if extracted templates are current (not stale)
fn is_templates_current(cmake_dir: &Path) -> bool {
    // Check if key files exist
    let key_files = [
        "CMakeUtils.cmake",
        "CMakeFunctions.cmake",
        "ios.toolchain.cmake",
        "template/Root.CMakeLists.txt.in",
    ];

    for file in &key_files {
        if !cmake_dir.join(file).exists() {
            return false;
        }
    }

    // The dependency discovery module gained explicit roots. A cached copy that
    // predates them must be refreshed (normally patched in place by
    // migrate_cached_templates, so this only rewrites when that cannot apply).
    // Match the functional defaults, not the variable name alone, since the
    // header comment also mentions the names.
    if let Ok(content) = fs::read_to_string(cmake_dir.join("FindCCGODependencies.cmake")) {
        if !normalize_line_endings(&content).contains(FIND_DEPS_EXPLICIT_ROOTS_NEW) {
            return false;
        }
    }

    // The root template's dependency-linking loops must iterate the discovered
    // CCGO_DEPENDENCY_NAMES so variant overlays (CCGO_DEPS_DIR / CCGO_VENDOR_DIR)
    // are honored. A cached copy that still re-globs the base directories must
    // be refreshed (normally patched in place by migrate_cached_templates).
    if let Ok(content) = fs::read_to_string(cmake_dir.join("template/Root.CMakeLists.txt.in")) {
        let content = normalize_line_endings(&content);
        if content.contains(ROOT_LINK_STATIC_OLD) || content.contains(ROOT_LINK_SHARED_OLD) {
            return false;
        }
    }

    true
}

/// Write all embedded templates to the target directory
fn write_templates(cmake_dir: &Path) -> Result<()> {
    // Write main CMake files
    write_file(cmake_dir, "CMakeUtils.cmake", CMAKE_UTILS)?;
    write_file(cmake_dir, "CMakeConfig.cmake", CMAKE_CONFIG)?;
    write_file(cmake_dir, "CMakeFunctions.cmake", CMAKE_FUNCTIONS)?;
    write_file(cmake_dir, "CMakeExtraFlags.cmake", CMAKE_EXTRA_FLAGS)?;
    write_file(cmake_dir, "CCGODependencies.cmake", CCGO_DEPENDENCIES)?;
    write_file(
        cmake_dir,
        "FindCCGODependencies.cmake",
        FIND_CCGO_DEPENDENCIES,
    )?;

    // Write toolchain files
    write_file(cmake_dir, "ios.toolchain.cmake", IOS_TOOLCHAIN)?;
    write_file(cmake_dir, "tvos.toolchain.cmake", TVOS_TOOLCHAIN)?;
    write_file(cmake_dir, "watchos.toolchain.cmake", WATCHOS_TOOLCHAIN)?;
    write_file(
        cmake_dir,
        "windows-msvc.toolchain.cmake",
        WINDOWS_MSVC_TOOLCHAIN,
    )?;

    // Create template subdirectory
    let template_dir = cmake_dir.join("template");
    fs::create_dir_all(&template_dir)?;

    // Write template files
    write_file(
        &template_dir,
        "Root.CMakeLists.txt.in",
        TEMPLATE_ROOT_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "Src.CMakeLists.txt.in",
        TEMPLATE_SRC_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "Tests.CMakeLists.txt.in",
        TEMPLATE_TESTS_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "Benches.CMakeLists.txt.in",
        TEMPLATE_BENCHES_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "ThirdParty.CMakeLists.txt.in",
        TEMPLATE_THIRD_PARTY_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "External.CMakeLists.txt.in",
        TEMPLATE_EXTERNAL_CMAKELISTS,
    )?;
    write_file(
        &template_dir,
        "External.Download.txt.in",
        TEMPLATE_EXTERNAL_DOWNLOAD,
    )?;
    write_file(
        &template_dir,
        "Src.SubDir.CMakeLists.txt.in",
        TEMPLATE_SRC_SUBDIR_CMAKELISTS,
    )?;

    Ok(())
}

/// Write a single file to the filesystem
///
/// Line endings are normalized to LF so Windows checkouts do not leak CRLF into
/// the cached templates (the migration helpers below match LF-based markers).
fn write_file(dir: &Path, filename: &str, content: &str) -> Result<()> {
    let path = dir.join(filename);
    let content = normalize_line_endings(content);
    fs::write(&path, content).with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

/// Clean up the CMake templates directory (for troubleshooting)
#[allow(dead_code)]
pub fn clean_cmake_dir() -> Result<()> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .context("Failed to get home directory from HOME or USERPROFILE env var")?;
    let home = PathBuf::from(home);
    let cmake_dir = home.join(".ccgo/cmake");

    if cmake_dir.exists() {
        fs::remove_dir_all(&cmake_dir)
            .with_context(|| format!("Failed to remove {}", cmake_dir.display()))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_embedded_template_does_not_break_section_lookup() {
        let crlf = FIND_CCGO_DEPENDENCIES.replace('\n', "\r\n");
        let normalized = normalize_line_endings(&crlf);
        assert!(!normalized.contains('\r'));
        for (start, end) in [
            (
                "    elseif(CMAKE_SYSTEM_NAME STREQUAL \"Windows\")\n",
                "    elseif(OHOS)",
            ),
            (
                "    # Determine library directory based on platform and architecture\n",
                "    # Find libraries based on platform",
            ),
            (
                "    elseif(PLATFORM STREQUAL \"windows\")\n",
                "    elseif(PLATFORM STREQUAL \"linux\")",
            ),
        ] {
            assert!(!template_section(&normalized, start, end).is_empty());
        }
    }

    #[test]
    fn cached_windows_architecture_and_dll_lookup_are_upgraded() {
        for version in 0..3 {
            let dir = tempfile::tempdir().unwrap();
            let current = builtin_find_dependencies();
            let arch = template_section(
                &current[current.find("function(ccgo_detect_architecture ").unwrap()..],
                "    elseif(CMAKE_SYSTEM_NAME STREQUAL \"Windows\")\n",
                "    elseif(OHOS)",
            );
            let directories = template_section(
                &current,
                "    # Determine library directory based on platform and architecture\n",
                "    # Find libraries based on platform",
            );
            let libraries = template_section(
                &current,
                "    elseif(PLATFORM STREQUAL \"windows\")\n",
                "    elseif(PLATFORM STREQUAL \"linux\")",
            );
            let mut legacy = current.clone();
            for (section, old) in [
                (arch, WINDOWS_LEGACY_SECTION_0),
                (directories, WINDOWS_LEGACY_SECTION_1),
                (libraries, WINDOWS_LEGACY_SECTION_2),
            ] {
                legacy = legacy.replace(section, old[version.min(old.len() - 1)]);
            }
            for name in [
                "ccgo_find_windows_libraries",
                "ccgo_detect_windows_architecture",
            ] {
                let function =
                    template_section(&current, &format!("function({name} "), "\nendfunction()");
                legacy = legacy.replace(&format!("{function}\nendfunction()"), "");
            }
            legacy.push_str("\n# local Windows customization\n");
            if version == 1 {
                legacy = legacy.replace('\n', "\r\n");
            }
            let path = dir.path().join("FindCCGODependencies.cmake");
            fs::write(&path, legacy).unwrap();
            migrate_cached_templates(dir.path()).unwrap();
            let migrated = fs::read_to_string(&path).unwrap();
            assert!(migrated.contains("# local Windows customization"));
            migrate_cached_templates(dir.path()).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), migrated);
            fs::write(dir.path().join("CMakeLists.txt"), r#"
cmake_minimum_required(VERSION 3.15)
project(cached_windows_probe NONE)
include("${CMAKE_SOURCE_DIR}/FindCCGODependencies.cmake")
set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR AMD64)
set(CMAKE_GENERATOR_PLATFORM Win32)
set(MSVC TRUE)
ccgo_detect_architecture(arch)
set(CMAKE_GENERATOR_PLATFORM "")
if(NOT arch STREQUAL "x86")
    message(FATAL_ERROR "Cached template still uses host architecture: ${arch}")
endif()
set(lib_dir "${CMAKE_BINARY_DIR}/dep/lib/windows/shared/msvc/x86")
file(WRITE "${lib_dir}/probe.dll" "runtime")
file(WRITE "${lib_dir}/probe.lib" "import")
ccgo_find_dependency_libraries(probe "${CMAKE_BINARY_DIR}/dep" windows "${arch}" shared)
if(NOT CCGO_DEPENDENCY_PROBE_SHARED_LIBRARIES STREQUAL "${lib_dir}/probe.lib")
    message(FATAL_ERROR "Cached template still passes DLL to linker: ${CCGO_DEPENDENCY_PROBE_SHARED_LIBRARIES}")
endif()
"#).unwrap();
            let output = std::process::Command::new("cmake")
                .arg("-S")
                .arg(dir.path())
                .arg("-B")
                .arg(dir.path().join("build"))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    #[test]
    fn cached_registry_test_links_are_migrated_idempotently() {
        for crlf in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            write_templates(dir.path()).unwrap();
            for (name, edits) in TEMPLATE_COMPATIBILITY_EDITS {
                let path = dir.path().join(name);
                let current = fs::read_to_string(&path).unwrap();
                let mut legacy = current.clone();
                for (old, new) in *edits {
                    assert!(legacy.contains(new), "migration does not match {name}");
                    legacy = legacy.replace(new, old);
                }
                legacy.push_str("\n# local customization\n");
                if crlf {
                    legacy = legacy.replace("\n", "\r\n");
                }
                fs::write(&path, legacy).unwrap();
                let mut expected = current + "\n# local customization\n";
                if crlf {
                    expected = expected.replace("\n", "\r\n");
                }
                migrate_cached_templates(dir.path()).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), expected);
                migrate_cached_templates(dir.path()).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), expected);
            }
        }
    }

    #[test]
    fn fresh_templates_support_windows_release_configuration() {
        let dir = tempfile::tempdir().unwrap();
        migrate_configuration_types(dir.path()).unwrap();
        write_templates(dir.path()).unwrap();
        let content = fs::read_to_string(dir.path().join("CMakeUtils.cmake")).unwrap();
        assert!(content.contains("Debug;Release;RelWithDebInfo;MinSizeRel"));
        assert!(is_templates_current(dir.path()));
    }

    #[test]
    fn cached_legacy_template_is_migrated_without_losing_customizations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CMakeUtils.cmake");
        fs::write(
            &path,
            "# custom\r\nset(CMAKE_CONFIGURATION_TYPES \"Debug;Release\" CACHE STRING \"\" FORCE)\r\n",
        )
        .unwrap();
        migrate_configuration_types(dir.path()).unwrap();
        let migrated = fs::read_to_string(&path).unwrap();
        assert_eq!(
            migrated,
            "# custom\r\nset(CMAKE_CONFIGURATION_TYPES \"Debug;Release;RelWithDebInfo;MinSizeRel\" CACHE STRING \"\" FORCE)\r\n"
        );
        migrate_configuration_types(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), migrated);
    }

    #[test]
    fn custom_configuration_list_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CMakeUtils.cmake");
        let content = "set(CMAKE_CONFIGURATION_TYPES \"Debug;Release;Custom\")\n";
        fs::write(&path, content).unwrap();
        migrate_configuration_types(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
    }

    #[test]
    fn find_dependencies_honors_explicit_roots() {
        // Dependency discovery must scan the variant overlay roots when the
        // builder passes CCGO_DEPS_DIR / CCGO_VENDOR_DIR, and fall back to the
        // base roots (.ccgo/deps and vendor) otherwise. third_party is always
        // scanned under PROJECT_ROOT.
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();

        // Probe the exact embedded module, so the test exercises the shipped file.
        fs::write(
            project.join("FindCCGODependencies.cmake"),
            FIND_CCGO_DEPENDENCIES,
        )
        .unwrap();

        for dep in ["base-only", "variant-only", "base-v", "manual"] {
            let root = match dep {
                "base-only" => project.join(".ccgo/deps/base-only"),
                "variant-only" => project.join(".ccgo/variant-deps/oversea/variant-only"),
                "base-v" => project.join("vendor/base-v"),
                _ => project.join("third_party/manual"),
            };
            fs::create_dir_all(root.join("include")).unwrap();
            fs::create_dir_all(root.join("lib/linux")).unwrap();
        }

        fs::write(
            project.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.15)
project(variant_probe NONE)
set(CMAKE_SYSTEM_NAME Linux)
include("${CMAKE_CURRENT_LIST_DIR}/FindCCGODependencies.cmake")
find_ccgo_dependencies()
message(STATUS "NAMES=${CCGO_DEPENDENCY_NAMES}")
"#,
        )
        .unwrap();

        let run = |build: &str, extra: &[String]| {
            let mut cmd = std::process::Command::new("cmake");
            cmd.arg("-S")
                .arg(project)
                .arg("-B")
                .arg(project.join(build));
            cmd.args(extra);
            let output = cmd.output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        };

        // Explicit roots select the variant overlay; base roots are not scanned.
        let variant = run(
            "build-variant",
            &[
                format!(
                    "-DCCGO_DEPS_DIR={}",
                    project.join(".ccgo/variant-deps/oversea").display()
                ),
                format!(
                    "-DCCGO_VENDOR_DIR={}",
                    project.join("vendor/.variants/oversea").display()
                ),
            ],
        );
        assert!(variant.contains("variant-only"), "{variant}");
        assert!(variant.contains("manual"), "{variant}");
        assert!(!variant.contains("base-only"), "{variant}");
        assert!(!variant.contains("base-v"), "{variant}");

        // Defaults scan the base managed and vendored roots.
        let base = run("build-base", &[]);
        assert!(base.contains("base-only"), "{base}");
        assert!(base.contains("base-v"), "{base}");
        assert!(base.contains("manual"), "{base}");
        assert!(!base.contains("variant-only"), "{base}");
    }

    #[test]
    fn stale_find_dependencies_cache_is_refreshed_with_explicit_roots() {
        // Simulate a cached FindCCGODependencies.cmake predating explicit roots
        // by restoring the hardcoded CCGO_DEP_DIRS block, then verify the
        // migration pass reintroduces CCGO_DEPS_DIR / CCGO_VENDOR_DIR.
        let dir = tempfile::tempdir().unwrap();
        let current = builtin_find_dependencies();
        assert!(current.contains(FIND_DEPS_EXPLICIT_ROOTS_NEW));
        let legacy = current.replace(FIND_DEPS_EXPLICIT_ROOTS_NEW, FIND_DEPS_EXPLICIT_ROOTS_OLD);
        assert!(legacy.contains(FIND_DEPS_EXPLICIT_ROOTS_OLD));
        assert!(!legacy.contains(FIND_DEPS_EXPLICIT_ROOTS_NEW));

        let path = dir.path().join("FindCCGODependencies.cmake");
        fs::write(&path, &legacy).unwrap();
        migrate_cached_templates(dir.path()).unwrap();

        let refreshed = fs::read_to_string(&path).unwrap();
        assert!(
            refreshed.contains(FIND_DEPS_EXPLICIT_ROOTS_NEW),
            "{refreshed}"
        );
        migrate_cached_templates(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), refreshed);
    }

    #[test]
    fn is_templates_current_detects_stale_find_dependencies() {
        // A cached module missing the explicit roots must be treated as stale so
        // get_cmake_dir() rewrites it (as a fallback to the in-place migration).
        let dir = tempfile::tempdir().unwrap();
        write_templates(dir.path()).unwrap();
        assert!(is_templates_current(dir.path()));

        let path = dir.path().join("FindCCGODependencies.cmake");
        let current = fs::read_to_string(&path).unwrap();

        // CRLF line endings (Windows checkouts) must still count as current.
        let crlf = current.replace('\n', "\r\n");
        fs::write(&path, &crlf).unwrap();
        assert!(is_templates_current(dir.path()));

        let stale = current.replace(FIND_DEPS_EXPLICIT_ROOTS_NEW, FIND_DEPS_EXPLICIT_ROOTS_OLD);
        fs::write(&path, &stale).unwrap();
        assert!(!is_templates_current(dir.path()));
    }

    #[test]
    fn root_template_links_discovered_dependency_names() {
        // All 10 dependency-linking loops (5 static, 5 shared) must iterate the
        // discovered CCGO_DEPENDENCY_NAMES rather than re-glob the base
        // dependency directories. Re-globbing would bypass CCGO_DEPS_DIR /
        // CCGO_VENDOR_DIR and re-link base deps a variant overlay removed.
        let template = normalize_line_endings(TEMPLATE_ROOT_CMAKELISTS);
        assert_eq!(
            template
                .matches("foreach(CCGO_DEP_NAME IN LISTS CCGO_DEPENDENCY_NAMES)")
                .count(),
            10,
            "expected all 10 dependency-linking loops to iterate CCGO_DEPENDENCY_NAMES"
        );
        assert!(
            !template.contains("file(GLOB CCGO_DEP_DIRS"),
            "root template must not re-glob the base dependency directories"
        );
        assert!(!template.contains(ROOT_LINK_STATIC_OLD));
        assert!(!template.contains(ROOT_LINK_SHARED_OLD));
    }

    #[test]
    fn root_template_link_loop_links_variant_not_base() {
        // Reproduce the root template's dependency-linking loop against the
        // shipped FindCCGODependencies.cmake and prove that with an explicit
        // CCGO_DEPS_DIR / CCGO_VENDOR_DIR a variant-only dep is linked while a
        // base-only dep is not, and third_party stays linked.
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path();

        for (name, rel) in [
            ("base-only", ".ccgo/deps/base-only"),
            ("variant-only", ".ccgo/variant-deps/oversea/variant-only"),
            ("manual", "third_party/manual"),
        ] {
            let root = project.join(rel);
            fs::create_dir_all(root.join("include")).unwrap();
            fs::create_dir_all(root.join("lib/linux/static")).unwrap();
            fs::write(root.join(format!("lib/linux/static/lib{name}.a")), b"!<arch>\n").unwrap();
        }

        fs::write(
            project.join("FindCCGODependencies.cmake"),
            FIND_CCGO_DEPENDENCIES,
        )
        .unwrap();

        // Same loop body as Root.CMakeLists.txt.in, writing the resolved static
        // libraries for each discovered dep at configure time.
        fs::write(
            project.join("CMakeLists.txt"),
            r#"
cmake_minimum_required(VERSION 3.15)
project(variant_link_probe NONE)
set(CMAKE_SYSTEM_NAME Linux)
include("${CMAKE_CURRENT_LIST_DIR}/FindCCGODependencies.cmake")
find_ccgo_dependencies()
set(LINKED "")
foreach(CCGO_DEP_NAME IN LISTS CCGO_DEPENDENCY_NAMES)
    string(TOUPPER ${CCGO_DEP_NAME} CCGO_DEP_NAME_UPPER)
    if(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES)
        list(APPEND LINKED ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_STATIC_LIBRARIES})
    elseif(CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES)
        list(APPEND LINKED ${CCGO_DEPENDENCY_${CCGO_DEP_NAME_UPPER}_SHARED_LIBRARIES})
    endif()
endforeach()
file(WRITE "${CMAKE_BINARY_DIR}/linked.txt" "${LINKED}")
"#,
        )
        .unwrap();

        let variant = std::process::Command::new("cmake")
            .arg("-S")
            .arg(project)
            .arg("-B")
            .arg(project.join("build"))
            .arg(format!(
                "-DCCGO_DEPS_DIR={}",
                project.join(".ccgo/variant-deps/oversea").display()
            ))
            .arg(format!(
                "-DCCGO_VENDOR_DIR={}",
                project.join("vendor/.variants/oversea").display()
            ))
            .output()
            .unwrap();
        assert!(
            variant.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&variant.stdout),
            String::from_utf8_lossy(&variant.stderr)
        );
        let linked = fs::read_to_string(project.join("build/linked.txt")).unwrap();
        assert!(linked.contains("variant-only"), "{linked}");
        assert!(linked.contains("manual"), "third_party must stay linked: {linked}");
        assert!(!linked.contains("base-only"), "base-only must not be linked: {linked}");
    }

    #[test]
    fn stale_root_template_cache_is_refreshed() {
        let dir = tempfile::tempdir().unwrap();
        let current = normalize_line_endings(TEMPLATE_ROOT_CMAKELISTS);
        assert!(current.contains(ROOT_LINK_STATIC_NEW));
        assert!(current.contains(ROOT_LINK_SHARED_NEW));
        let mut legacy = current.clone();
        legacy = legacy.replace(ROOT_LINK_STATIC_NEW, ROOT_LINK_STATIC_OLD);
        legacy = legacy.replace(ROOT_LINK_SHARED_NEW, ROOT_LINK_SHARED_OLD);
        assert!(legacy.contains(ROOT_LINK_STATIC_OLD));
        assert!(legacy.contains(ROOT_LINK_SHARED_OLD));

        let template_dir = dir.path().join("template");
        fs::create_dir_all(&template_dir).unwrap();
        let path = template_dir.join("Root.CMakeLists.txt.in");
        fs::write(&path, &legacy).unwrap();

        migrate_cached_templates(dir.path()).unwrap();
        assert_eq!(
            normalize_line_endings(&fs::read_to_string(&path).unwrap()),
            current
        );
        migrate_cached_templates(dir.path()).unwrap();
        assert_eq!(
            normalize_line_endings(&fs::read_to_string(&path).unwrap()),
            current
        );
    }
}
