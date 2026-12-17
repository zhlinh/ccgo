//! End-to-end coverage of variant-scoped dependency overlays.
//!
//! A consumer declares base deps (`common`, `shared`) plus two overlays:
//! `alpha` (replaces `shared` with `../shared-alpha`) and `oversea` (removes
//! `common`, replaces `shared` with `../shared-oversea`, and merges the
//! `oversea` feature). `flavor` is a pure archive-naming variant with no
//! `[variants.flavor]` block.
//!
//! These tests exercise the full CLI path — `ccgo fetch`, lockfile v2, the
//! isolated `.ccgo/variant-deps/<slug>` / `vendor/.variants/<slug>` roots, and
//! `ccgo check` — rather than the unit-level resolver.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

/// Shared `version.h` markers, one per dependency source.
const BASE_MARKER: &str = "SHARED_BASE_MARKER";
const ALPHA_MARKER: &str = "SHARED_ALPHA_MARKER";
const OVERSEA_MARKER: &str = "OVERSEA_MARKER";

fn write_dependency(root: &Path, dir: &str, version_header: &str) {
    let dep = root.join(dir);
    fs::create_dir_all(dep.join("include/shared")).unwrap();
    fs::write(
        dep.join("CCGO.toml"),
        format!("[package]\nname = \"shared\"\nversion = \"1.0.0\"\n"),
    )
    .unwrap();
    fs::write(dep.join("include/shared/version.h"), version_header).unwrap();
}

/// Build the fixture tree under `root` and return the consumer project dir.
fn fixture(root: &Path) -> std::path::PathBuf {
    // `common` — a base-only dependency, removed by the `oversea` overlay.
    let common = root.join("common");
    fs::create_dir_all(common.join("include/common")).unwrap();
    fs::write(
        common.join("CCGO.toml"),
        "[package]\nname = \"common\"\nversion = \"1.0.0\"\n",
    )
    .unwrap();
    fs::write(
        common.join("include/common/common.h"),
        "#ifndef COMMON_MARKER\n#define COMMON_MARKER\ninline int common_probe() { return 1; }\n#endif\n",
    )
    .unwrap();

    // Three flavours of the same-named `shared` dependency.
    write_dependency(
        root,
        "shared-base",
        &format!(
            "#ifndef SHARED_VERSION_H\n#define SHARED_VERSION_H\n#define {BASE_MARKER} 1\n\
             inline int shared_version() {{ return 1; }}\n#endif\n"
        ),
    );
    write_dependency(
        root,
        "shared-alpha",
        &format!(
            "#ifndef SHARED_VERSION_H\n#define SHARED_VERSION_H\n#define {ALPHA_MARKER} 1\n\
             inline int shared_version() {{ return 2; }}\n#endif\n"
        ),
    );
    write_dependency(
        root,
        "shared-oversea",
        &format!(
            "#ifndef SHARED_VERSION_H\n#define SHARED_VERSION_H\n#define {OVERSEA_MARKER} 1\n\
             inline int shared_version() {{ return 3; }}\n#endif\n"
        ),
    );

    let project = root.join("consumer");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("CCGO.toml"),
        r#"
[package]
name = "variant_probe"
version = "1.0.0"

[[dependencies]]
name = "common"
version = "1.0.0"
path = "../common"

[[dependencies]]
name = "shared"
version = "1.0.0"
path = "../shared-base"

[features]
oversea = []

[variants.alpha]

[[variants.alpha.dependencies]]
name = "shared"
version = "1.0.0"
path = "../shared-alpha"

[variants.oversea]
remove = ["common"]
features = ["oversea"]

[[variants.oversea.dependencies]]
name = "shared"
version = "1.0.0"
path = "../shared-oversea"
"#,
    )
    .unwrap();

    project
}

/// Run the ccgo binary in `project` with an isolated `CCGO_HOME`.
fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ccgo"))
        .current_dir(project)
        .env(
            "CCGO_HOME",
            project.parent().unwrap().join("isolated-ccgo-home"),
        )
        .args(args)
        .output()
        .unwrap()
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn read(project: &Path, relative: &str) -> String {
    fs::read_to_string(project.join(relative)).unwrap_or_default()
}

#[test]
fn base_fetch_installs_deps_and_writes_v2_lockfile() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());

    success(&run(&project, &["fetch"]));

    // Both base deps land under `.ccgo/deps`.
    assert!(project.join(".ccgo/deps/common").exists());
    assert!(
        read(&project, ".ccgo/deps/shared/include/shared/version.h").contains(BASE_MARKER),
        "base shared dep should carry the base marker"
    );

    // No variant overlay was selected, so no variant isolation dir.
    assert!(!project.join(".ccgo/variant-deps").exists());

    // Lockfile is version 2 and records the base entries (no `variants` line).
    let lock = read(&project, "CCGO.lock");
    assert!(lock.contains("version = 2"), "got:\n{lock}");
    assert!(lock.contains("name = \"common\""), "got:\n{lock}");
    assert!(
        lock.contains("source = \"path+../shared-base\""),
        "got:\n{lock}"
    );
    assert!(!lock.contains("variants ="), "got:\n{lock}");
}

#[test]
fn variant_fetch_isolates_overlay_deps_and_lockfile() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());

    // Seed the base install first so base `shared` is in the lockfile.
    success(&run(&project, &["fetch"]));

    success(&run(&project, &["fetch", "--variant", "oversea"]));

    // The overlay `shared` carries the oversea marker…
    let oversea_header = read(
        &project,
        ".ccgo/variant-deps/oversea/shared/include/shared/version.h",
    );
    assert!(
        oversea_header.contains(OVERSEA_MARKER),
        "got:\n{oversea_header}"
    );

    // …and `common` was removed from the overlay.
    assert!(!project.join(".ccgo/variant-deps/oversea/common").exists());

    // The base install is untouched.
    assert!(read(&project, ".ccgo/deps/shared/include/shared/version.h").contains(BASE_MARKER));
    assert!(project.join(".ccgo/deps/common").exists());

    // The lockfile records both the base and the variant-scoped `shared`.
    let lock = read(&project, "CCGO.lock");
    assert!(
        lock.contains("source = \"path+../shared-base\""),
        "got:\n{lock}"
    );
    assert!(
        lock.contains("source = \"path+../shared-oversea\""),
        "got:\n{lock}"
    );
    assert!(lock.contains("variants = [\"oversea\"]"), "got:\n{lock}");

    // A locked re-fetch of the same selection succeeds.
    success(&run(
        &project,
        &["fetch", "--locked", "--variant", "oversea"],
    ));
}

#[test]
fn naming_only_variant_leaves_base_untouched() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());

    success(&run(&project, &["fetch"]));
    success(&run(&project, &["fetch", "--variant", "flavor"]));

    // `flavor` has no overlay block, so base deps are unchanged and there is
    // no variant isolation dir.
    assert!(!project.join(".ccgo/variant-deps/flavor").exists());
    assert!(read(&project, ".ccgo/deps/shared/include/shared/version.h").contains(BASE_MARKER));
    let lock = read(&project, "CCGO.lock");
    assert!(!lock.contains("variants ="), "got:\n{lock}");
}

#[test]
fn overlay_order_is_independent_of_cli_order() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());

    // alpha,oversea and oversea,alpha resolve to the same lexicographic slug
    // `alpha+oversea`, where `oversea` (applied after `alpha`) wins `shared`
    // and `common` is removed.
    success(&run(&project, &["fetch", "--variant", "alpha,oversea"]));
    let header = read(
        &project,
        ".ccgo/variant-deps/alpha+oversea/shared/include/shared/version.h",
    );
    assert!(header.contains(OVERSEA_MARKER), "got:\n{header}");
    assert!(!project
        .join(".ccgo/variant-deps/alpha+oversea/common")
        .exists());

    success(&run(&project, &["fetch", "--variant", "oversea,alpha"]));
    let header = read(
        &project,
        ".ccgo/variant-deps/alpha+oversea/shared/include/shared/version.h",
    );
    assert!(header.contains(OVERSEA_MARKER), "got:\n{header}");
    assert!(!project
        .join(".ccgo/variant-deps/alpha+oversea/common")
        .exists());

    // Duplicate selection dedupes to the same slug/deps as `oversea` alone.
    success(&run(&project, &["fetch", "--variant", "oversea,oversea"]));
    assert!(project.join(".ccgo/variant-deps/oversea").exists());
    assert!(!project.join(".ccgo/variant-deps/oversea,oversea").exists());
}

/// `ccgo check --variant oversea` must compile against the overlay header and
/// see `CCGO_FEATURE_OVERSEA`. Requires a working CMake + host compiler.
#[cfg(target_os = "macos")]
#[test]
fn check_variant_uses_overlay_deps_and_merged_feature() {
    let root = tempfile::tempdir().unwrap();
    let project = fixture(root.path());

    fs::write(
        project.join("CMakeLists.txt"),
        r#"
cmake_minimum_required(VERSION 3.18)
project(variant_probe CXX)
if(NOT CCGO_FEATURE_DEFINITIONS MATCHES "CCGO_FEATURE_OVERSEA")
    message(FATAL_ERROR "CCGO_FEATURE_OVERSEA not enabled")
endif()
add_library(variant_probe STATIC probe.cc)
target_compile_definitions(variant_probe PRIVATE ${CCGO_FEATURE_DEFINITIONS})
target_include_directories(variant_probe PRIVATE "${CCGO_DEPS_DIR}/shared/include")
"#,
    )
    .unwrap();
    fs::write(
        project.join("probe.cc"),
        r#"
#include <shared/version.h>
#ifndef OVERSEA_MARKER
#error "variant dependency overlay not selected"
#endif
#ifndef CCGO_FEATURE_OVERSEA
#error "variant feature not merged into compile definitions"
#endif
int variant_probe() { return shared_version(); }
"#,
    )
    .unwrap();

    // `check` does not auto-fetch (pre-existing behaviour): fetch first.
    success(&run(&project, &["fetch", "--variant", "oversea"]));
    success(&run(&project, &["check", "--variant", "oversea"]));
}
