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

// Precise edits keep cached user customizations while updating the old test link path.
const REGISTRY_TEST_LINK_EDITS: &[(&str, &[(&str, &str)])] = &[
    ("template/Root.CMakeLists.txt.in", &[
        ("            ${GOOGLETEST_NAME}\n            ${TARGET_SRC_LINKS}",
         "            ${GOOGLETEST_NAME}\n            PRIVATE\n            ${TARGET_SRC_LINKS}"),
        ("    set_property(TARGET ${GOOGLETEST_NAME} PROPERTY LINKER_LANGUAGE \"CXX\")",
         "    # Use the discovered dependencies, including binary SDKs in .ccgo/deps/.\n    foreach(CCGO_TEST_DEPENDENCY IN LISTS CCGO_DEPENDENCY_NAMES)\n        ccgo_link_dependency(${GOOGLETEST_NAME} \"${CCGO_TEST_DEPENDENCY}\")\n    endforeach()\n    set_property(TARGET ${GOOGLETEST_NAME} PROPERTY LINKER_LANGUAGE \"CXX\")"),
    ]),
    ("FindCCGODependencies.cmake", &[
        ("    # Parse CCGO_DEPENDENCY_LINKAGES (passed by ccgo build) into per-dep variables.",
         "    set(CCGO_DEPENDENCY_NAMES \"${FOUND_DEP_NAMES}\" PARENT_SCOPE)\n\n    # Parse CCGO_DEPENDENCY_LINKAGES (passed by ccgo build) into per-dep variables."),
        ("                    endif()\n\n                    # Export both static and shared libraries",
         "                    elseif(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES)\n                        set(CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES} PARENT_SCOPE)\n                        message(STATUS \"  - Libraries (shared fallback): ${CCGO_DEPENDENCY_${DEP_NAME_UPPER}_SHARED_LIBRARIES}\")\n                    endif()\n\n                    # Export both static and shared libraries"),
        ("    message(STATUS \"CCGO Dependencies: Linked ${DEP_NAME} to ${TARGET_NAME}\")",
         "    # Tests run from the install directory, where CMake strips the build RPATH.\n    if(UNIX)\n        foreach(_library IN LISTS CCGO_DEPENDENCY_${DEP_NAME_UPPER}_LIBRARIES)\n            if(_library MATCHES \"\\\\.(so(\\\\.[0-9.]+)?|dylib|framework|xcframework)$\")\n                get_filename_component(_runtime_dir \"${_library}\" DIRECTORY)\n                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY BUILD_RPATH \"${_runtime_dir}\")\n                set_property(TARGET ${TARGET_NAME} APPEND PROPERTY INSTALL_RPATH \"${_runtime_dir}\")\n            endif()\n        endforeach()\n    endif()\n\n    message(STATUS \"CCGO Dependencies: Linked ${DEP_NAME} to ${TARGET_NAME}\")"),
    ]),
];

fn migrate_registry_test_links(cmake_dir: &Path) -> Result<()> {
    for (name, edits) in REGISTRY_TEST_LINK_EDITS {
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
    migrate_registry_test_links(&cmake_dir)?;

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
    let legacy = "set(CMAKE_CONFIGURATION_TYPES \"Debug;Release\" CACHE STRING \"\" FORCE)";
    let updated = content.replace(
        legacy,
        "set(CMAKE_CONFIGURATION_TYPES \"Debug;Release;RelWithDebInfo;MinSizeRel\" CACHE STRING \"\" FORCE)",
    );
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
fn write_file(dir: &Path, filename: &str, content: &str) -> Result<()> {
    let path = dir.join(filename);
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
    fn cached_registry_test_links_are_migrated_idempotently() {
        for crlf in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            write_templates(dir.path()).unwrap();
            for (name, edits) in REGISTRY_TEST_LINK_EDITS {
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
                migrate_registry_test_links(dir.path()).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), expected);
                migrate_registry_test_links(dir.path()).unwrap();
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
}
