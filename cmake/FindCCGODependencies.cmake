# FindCCGODependencies.cmake
#
# Automatically discover and configure dependencies installed via 'ccgo install'
# Dependencies are scanned from multiple directories (in priority order):
#   1. vendor/           - Vendored dependencies (committed to git)
#   2. .ccgo/deps/       - Dependencies from 'ccgo install' (not committed)
#   3. third_party/      - Manual third-party libraries (committed to git)
#
# The vendored and managed dependency roots may be overridden before calling
# find_ccgo_dependencies() so variant overlays can be selected (for example
# vendor/.variants/<slug> and .ccgo/variant-deps/<slug>):
#   CCGO_VENDOR_DIR  - Vendored dependency root (default ${PROJECT_ROOT}/vendor)
#   CCGO_DEPS_DIR    - Installed dependency root (default ${PROJECT_ROOT}/.ccgo/deps)
# third_party/ always resolves under ${PROJECT_ROOT}/third_party.
#
# This module sets:
#   CCGO_DEPENDENCIES_FOUND    - TRUE if any dependencies found
#   CCGO_DEPENDENCY_NAMES      - Discovered names, respecting directory priority
#   CCGO_DEPENDENCY_<NAME>_FOUND - TRUE if specific dependency found
#   CCGO_DEPENDENCY_<NAME>_INCLUDE_DIRS - Include directories
#   CCGO_DEPENDENCY_<NAME>_LIBRARIES - Libraries to link
#   CCGO_DEPENDENCY_<NAME>_STATIC_LIBRARIES - Static libraries
#   CCGO_DEPENDENCY_<NAME>_SHARED_LIBRARIES - Shared libraries
#
# Usage:
#   include(FindCCGODependencies)
#   find_ccgo_dependencies()
#
#   # Link specific dependency
#   target_link_libraries(myapp PRIVATE ${CCGO_DEPENDENCY_libfoo_LIBRARIES})
#   target_include_directories(myapp PRIVATE ${CCGO_DEPENDENCY_libfoo_INCLUDE_DIRS})
#

# Determine current platform
function(ccgo_detect_platform OUT_PLATFORM)
    if(ANDROID)
        set(${OUT_PLATFORM} "android" PARENT_SCOPE)
    elseif(IOS)
        set(${OUT_PLATFORM} "ios" PARENT_SCOPE)
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Darwin")
        if(CMAKE_OSX_SYSROOT MATCHES "appletvos")
            set(${OUT_PLATFORM} "tvos" PARENT_SCOPE)
        elseif(CMAKE_OSX_SYSROOT MATCHES "watchos")
            set(${OUT_PLATFORM} "watchos" PARENT_SCOPE)
        else()
            set(${OUT_PLATFORM} "macos" PARENT_SCOPE)
        endif()
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Windows")
        set(${OUT_PLATFORM} "windows" PARENT_SCOPE)
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Linux")
        set(${OUT_PLATFORM} "linux" PARENT_SCOPE)
    elseif(OHOS)
        set(${OUT_PLATFORM} "ohos" PARENT_SCOPE)
    else()
        set(${OUT_PLATFORM} "unknown" PARENT_SCOPE)
    endif()
endfunction()

# Windows DLLs are runtime files; link against the compiler's import libraries.
function(ccgo_find_windows_libraries LIB_DIR LINK_TYPE OUT_LIBRARIES OUT_RUNTIME_FILES)
    set(RUNTIME_FILES "")
    if(MINGW AND LINK_TYPE STREQUAL "static")
        file(GLOB LIB_FILES "${LIB_DIR}/*.a")
    elseif(MINGW)
        file(GLOB LIB_FILES "${LIB_DIR}/*.dll.a")
        file(GLOB RUNTIME_FILES "${LIB_DIR}/*.dll")
    elseif(LINK_TYPE STREQUAL "static")
        file(GLOB LIB_FILES "${LIB_DIR}/*.lib")
    else()
        file(GLOB LIB_FILES "${LIB_DIR}/*.lib")
        file(GLOB RUNTIME_FILES "${LIB_DIR}/*.dll")
    endif()
    if(RUNTIME_FILES AND NOT LIB_FILES)
        message(FATAL_ERROR "Windows shared dependency in ${LIB_DIR} has DLLs but no import library (.lib for MSVC or .dll.a for MinGW)")
    endif()
    set(${OUT_LIBRARIES} "${LIB_FILES}" PARENT_SCOPE)
    set(${OUT_RUNTIME_FILES} "${RUNTIME_FILES}" PARENT_SCOPE)
endfunction()

# Detect the target architecture rather than the Windows host architecture.
function(ccgo_detect_windows_architecture OUT_ARCH)
    if(CCGO_TARGET_ARCH)
        set(_arch "${CCGO_TARGET_ARCH}")
    elseif(CMAKE_GENERATOR_PLATFORM)
        string(REGEX REPLACE ",.*$" "" _arch "${CMAKE_GENERATOR_PLATFORM}")
    elseif(CMAKE_VS_PLATFORM_NAME)
        set(_arch "${CMAKE_VS_PLATFORM_NAME}")
    elseif(CMAKE_CXX_COMPILER_ARCHITECTURE_ID)
        set(_arch "${CMAKE_CXX_COMPILER_ARCHITECTURE_ID}")
    elseif(CMAKE_C_COMPILER_ARCHITECTURE_ID)
        set(_arch "${CMAKE_C_COMPILER_ARCHITECTURE_ID}")
    elseif(CMAKE_CXX_COMPILER_TARGET)
        string(REGEX REPLACE "-.*$" "" _arch "${CMAKE_CXX_COMPILER_TARGET}")
    elseif(CMAKE_C_COMPILER_TARGET)
        string(REGEX REPLACE "-.*$" "" _arch "${CMAKE_C_COMPILER_TARGET}")
    else()
        set(_arch "${CMAKE_SYSTEM_PROCESSOR}")
    endif()
    string(TOLOWER "${_arch}" _arch)
    if(_arch MATCHES "^(x86_64|x64|amd64)$")
        set(_arch "x86_64")
    elseif(_arch MATCHES "^(aarch64|arm64)$")
        set(_arch "aarch64")
    elseif(_arch MATCHES "^(x86|win32|i[3-6]86)$")
        set(_arch "x86")
    elseif(_arch MATCHES "^(arm|armv7.*)$")
        set(_arch "arm")
    else()
        message(FATAL_ERROR "Cannot determine Windows target architecture from '${_arch}'")
    endif()
    set(${OUT_ARCH} "${_arch}" PARENT_SCOPE)
endfunction()

# Detect architecture
function(ccgo_detect_architecture OUT_ARCH)
    if(ANDROID)
        if(ANDROID_ABI STREQUAL "arm64-v8a")
            set(${OUT_ARCH} "arm64-v8a" PARENT_SCOPE)
        elseif(ANDROID_ABI STREQUAL "armeabi-v7a")
            set(${OUT_ARCH} "armeabi-v7a" PARENT_SCOPE)
        elseif(ANDROID_ABI STREQUAL "x86_64")
            set(${OUT_ARCH} "x86_64" PARENT_SCOPE)
        else()
            set(${OUT_ARCH} "${ANDROID_ABI}" PARENT_SCOPE)
        endif()
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Windows")
        ccgo_detect_windows_architecture(_windows_arch)
        set(${OUT_ARCH} "${_windows_arch}" PARENT_SCOPE)
    elseif(OHOS)
        if(OHOS_ARCH STREQUAL "arm64-v8a")
            set(${OUT_ARCH} "arm64-v8a" PARENT_SCOPE)
        elseif(OHOS_ARCH STREQUAL "armeabi-v7a")
            set(${OUT_ARCH} "armeabi-v7a" PARENT_SCOPE)
        elseif(OHOS_ARCH STREQUAL "x86_64")
            set(${OUT_ARCH} "x86_64" PARENT_SCOPE)
        else()
            set(${OUT_ARCH} "${OHOS_ARCH}" PARENT_SCOPE)
        endif()
    else()
        # For Apple platforms and Linux, architecture is not used in path
        set(${OUT_ARCH} "" PARENT_SCOPE)
    endif()
endfunction()

# Find libraries for a specific dependency
function(ccgo_find_dependency_libraries DEP_NAME DEP_PATH PLATFORM ARCH LINK_TYPE)
    set(LIBRARIES "")
    set(RUNTIME_FILES "")
    set(INCLUDE_DIRS "")

    # Find include directory
    if(EXISTS "${DEP_PATH}/include")
        list(APPEND INCLUDE_DIRS "${DEP_PATH}/include")
    endif()

    # Determine library directory based on platform and architecture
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
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "x86" AND EXISTS "${LIB_DIR}/i686")
        set(LIB_DIR "${LIB_DIR}/i686")
    elseif(PLATFORM STREQUAL "windows" AND ARCH STREQUAL "x86" AND EXISTS "${LIB_DIR}/i386")
        set(LIB_DIR "${LIB_DIR}/i386")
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

    # Find libraries based on platform
    if(PLATFORM STREQUAL "android" OR PLATFORM STREQUAL "ohos")
        if(LINK_TYPE STREQUAL "static")
            file(GLOB LIB_FILES "${LIB_DIR}/*.a")
        else()
            file(GLOB LIB_FILES "${LIB_DIR}/*.so")
        endif()
    elseif(PLATFORM STREQUAL "ios" OR PLATFORM STREQUAL "macos" OR PLATFORM STREQUAL "tvos" OR PLATFORM STREQUAL "watchos")
        # Check for plain .framework bundles
        file(GLOB FRAMEWORKS "${LIB_DIR}/*.framework")
        if(FRAMEWORKS)
            list(APPEND LIBRARIES ${FRAMEWORKS})
        endif()

        # Handle .xcframework: resolve inner library slice for cmake < 3.28 compatibility
        file(GLOB XCFRAMEWORKS "${LIB_DIR}/*.xcframework")
        foreach(_xcfw ${XCFRAMEWORKS})
            # Select the platform slice directory
            if(PLATFORM STREQUAL "macos")
                file(GLOB _slices LIST_DIRECTORIES true "${_xcfw}/macos-*")
            elseif(PLATFORM STREQUAL "ios")
                if(CMAKE_OSX_SYSROOT MATCHES "[Ss]imulator")
                    file(GLOB _slices LIST_DIRECTORIES true "${_xcfw}/*-simulator")
                else()
                    file(GLOB _slices LIST_DIRECTORIES true "${_xcfw}/ios-*")
                    list(FILTER _slices EXCLUDE REGEX ".*-simulator$")
                endif()
            else()
                file(GLOB _slices LIST_DIRECTORIES true "${_xcfw}/*")
                list(FILTER _slices EXCLUDE REGEX ".*-simulator$")
            endif()

            if(NOT _slices)
                list(APPEND LIBRARIES "${_xcfw}")
                continue()
            endif()

            list(GET _slices 0 _slice_dir)

            # If slice contains a .framework bundle it is a framework xcframework
            file(GLOB _inner_fw LIST_DIRECTORIES true "${_slice_dir}/*.framework")
            if(_inner_fw)
                list(APPEND LIBRARIES "${_xcfw}")
            else()
                # Static/shared xcframework - link inner library directly
                if(LINK_TYPE STREQUAL "static")
                    file(GLOB _inner_libs "${_slice_dir}/*.a")
                else()
                    file(GLOB _inner_libs "${_slice_dir}/*.dylib")
                    if(NOT _inner_libs)
                        file(GLOB _inner_libs "${_slice_dir}/*.a")
                    endif()
                endif()
                if(_inner_libs)
                    list(APPEND LIBRARIES ${_inner_libs})
                else()
                    list(APPEND LIBRARIES "${_xcfw}")
                endif()
            endif()
        endforeach()

        if(NOT FRAMEWORKS AND NOT XCFRAMEWORKS)
            if(LINK_TYPE STREQUAL "static")
                file(GLOB LIB_FILES "${LIB_DIR}/*.a")
            else()
                file(GLOB LIB_FILES "${LIB_DIR}/*.dylib")
            endif()
        endif()
    elseif(PLATFORM STREQUAL "windows")
        ccgo_find_windows_libraries("${LIB_DIR}" "${LINK_TYPE}" LIB_FILES RUNTIME_FILES)
    elseif(PLATFORM STREQUAL "linux")
        if(LINK_TYPE STREQUAL "static")
            file(GLOB LIB_FILES "${LIB_DIR}/*.a")
        else()
            file(GLOB LIB_FILES "${LIB_DIR}/*.so*")
        endif()
    endif()

    if(LIB_FILES)
        list(APPEND LIBRARIES ${LIB_FILES})
    endif()

    # Export to parent scope
    string(TOUPPER ${DEP_NAME} DEP_NAME_UPPER)
    if(LINK_TYPE STREQUAL "static")
        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES ${LIBRARIES} PARENT_SCOPE)
    else()
        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES ${LIBRARIES} PARENT_SCOPE)
        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES ${RUNTIME_FILES} PARENT_SCOPE)
    endif()
    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS ${INCLUDE_DIRS} PARENT_SCOPE)
    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${LIBRARIES} PARENT_SCOPE)
    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_FOUND TRUE PARENT_SCOPE)
endfunction()

# Main function to discover all dependencies
function(find_ccgo_dependencies)
    # Detect platform and architecture
    ccgo_detect_platform(PLATFORM)
    ccgo_detect_architecture(ARCH)

    message(STATUS "CCGO Dependencies: Scanning for platform=${PLATFORM}, arch=${ARCH}")

    # Find project root
    set(PROJECT_ROOT "${CMAKE_SOURCE_DIR}")

    # Define dependency directories in priority order
    # Higher priority directories are scanned first, and their dependencies take precedence
    # The builder may select variant overlay roots by passing CCGO_VENDOR_DIR
    # (vendored deps) and CCGO_DEPS_DIR (installed deps); both default to the
    # base roots below.
    if(NOT DEFINED CCGO_VENDOR_DIR)
        set(CCGO_VENDOR_DIR "${PROJECT_ROOT}/vendor")
    endif()
    if(NOT DEFINED CCGO_DEPS_DIR)
        set(CCGO_DEPS_DIR "${PROJECT_ROOT}/.ccgo/deps")
    endif()
    set(CCGO_DEP_DIRS
        "${CCGO_VENDOR_DIR}"    # Vendored dependencies (highest priority)
        "${CCGO_DEPS_DIR}"      # Dependencies from 'ccgo install'
        "${PROJECT_ROOT}/third_party"   # Manual third-party libraries (lowest priority)
    )

    # Determine link type preference (for backward compatibility)
    if(NOT DEFINED CCGO_DEPENDENCY_LINK_TYPE)
        # Default to static
        set(CCGO_DEPENDENCY_LINK_TYPE "static")
    endif()

    set(FOUND_COUNT 0)
    set(FOUND_DEP_NAMES "")  # Track found dependencies to avoid duplicates

    # Scan each dependency directory
    foreach(DEP_SEARCH_DIR ${CCGO_DEP_DIRS})
        if(NOT EXISTS "${DEP_SEARCH_DIR}")
            continue()
        endif()

        message(STATUS "CCGO Dependencies: Scanning ${DEP_SEARCH_DIR}")

        file(GLOB DEPENDENCY_DIRS "${DEP_SEARCH_DIR}/*")

        foreach(DEP_DIR ${DEPENDENCY_DIRS})
            if(IS_DIRECTORY "${DEP_DIR}")
                get_filename_component(DEP_NAME ${DEP_DIR} NAME)
                string(TOUPPER ${DEP_NAME} DEP_NAME_UPPER)

                # Skip if already found in a higher priority directory
                list(FIND FOUND_DEP_NAMES ${DEP_NAME} DEP_FOUND_INDEX)
                if(NOT DEP_FOUND_INDEX EQUAL -1)
                    message(STATUS "CCGO Dependencies: Skipping ${DEP_NAME} (already found in higher priority dir)")
                    continue()
                endif()

                message(STATUS "CCGO Dependencies: Found ${DEP_NAME} in ${DEP_SEARCH_DIR}")

                # Try to find both static and shared libraries
                ccgo_find_dependency_libraries(
                    "${DEP_NAME}"
                    "${DEP_DIR}"
                    "${PLATFORM}"
                    "${ARCH}"
                    "static"
                )

                ccgo_find_dependency_libraries(
                    "${DEP_NAME}"
                    "${DEP_DIR}"
                    "${PLATFORM}"
                    "${ARCH}"
                    "shared"
                )

                # Check if found and set default LIBRARIES based on preference
                if(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_FOUND)
                    math(EXPR FOUND_COUNT "${FOUND_COUNT} + 1")
                    list(APPEND FOUND_DEP_NAMES ${DEP_NAME})

                    # Set default LIBRARIES based on preference
                    if(CCGO_DEPENDENCY_LINK_TYPE STREQUAL "shared" AND CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES)
                        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)
                        message(STATUS "  - Include: ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS}")
                        message(STATUS "  - Libraries (shared): ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES}")
                    elseif(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES)
                        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES} PARENT_SCOPE)
                        message(STATUS "  - Include: ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS}")
                        message(STATUS "  - Libraries (static): ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES}")
                    elseif(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES)
                        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)
                        message(STATUS "  - Libraries (shared fallback): ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES}")
                    endif()

                    # Export both static and shared libraries
                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_STATIC_LIBRARIES} PARENT_SCOPE)
                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)
                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_RUNTIME_FILES} PARENT_SCOPE)
                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS} PARENT_SCOPE)
                    set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_FOUND ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_FOUND} PARENT_SCOPE)
                endif()
            endif()
        endforeach()
    endforeach()

    if(FOUND_COUNT GREATER 0)
        set(CCGO_DEPENDENCIES_FOUND TRUE PARENT_SCOPE)
        message(STATUS "CCGO Dependencies: Found ${FOUND_COUNT} dependency(ies) total")
    else()
        set(CCGO_DEPENDENCIES_FOUND FALSE PARENT_SCOPE)
        message(STATUS "CCGO Dependencies: No dependencies found for current platform")
    endif()

    set(CCGO_DEPENDENCY_NAMES "${FOUND_DEP_NAMES}" PARENT_SCOPE)

    # Parse CCGO_DEPENDENCY_LINKAGES (passed by ccgo build) into per-dep variables.
    # Format: "name1=value1;name2=value2"
    if(DEFINED CCGO_DEPENDENCY_LINKAGES)
        foreach(_pair IN LISTS CCGO_DEPENDENCY_LINKAGES)
            string(REGEX MATCH "^([^=]+)=(.+)$" _ "${_pair}")
            set(_name "${CMAKE_MATCH_1}")
            set(_value "${CMAKE_MATCH_2}")
            string(TOUPPER "${_name}" _name_upper)
            set(CCGO_DEPENDENCY_${_name_upper}_LINKAGE "${_value}" PARENT_SCOPE)
        endforeach()
    endif()
endfunction()

# Helper function to link a dependency to a target
function(ccgo_link_dependency TARGET_NAME DEP_NAME)
    string(TOUPPER ${DEP_NAME} DEP_NAME_UPPER)

    if(NOT CCGO_DEPENDENCY_${DEP_NAME_UPPER}_FOUND)
        message(WARNING "CCGO dependency '${DEP_NAME}' not found, skipping link")
        return()
    endif()

    # Add include directories
    if(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS)
        target_include_directories(${TARGET_NAME} PRIVATE
            ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_INCLUDE_DIRS}
        )
    endif()

    # Link libraries
    if(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES)
        target_link_libraries(${TARGET_NAME} PRIVATE
            ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES}
        )
    endif()

    # Tests run from the install directory, where CMake strips the build RPATH.
    if(UNIX)
        foreach(_library IN LISTS CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES)
            if(_library MATCHES "\\.(so(\\.[0-9.]+)?|dylib|framework|xcframework)$")
                get_filename_component(_runtime_dir "${_library}" DIRECTORY)
                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY BUILD_RPATH "${_runtime_dir}")
                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY INSTALL_RPATH "${_runtime_dir}")
            endif()
        endforeach()
    endif()

    message(STATUS "CCGO Dependencies: Linked ${DEP_NAME} to ${TARGET_NAME}")
endfunction()
