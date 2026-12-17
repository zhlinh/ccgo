//! Materialize source-only dependencies during the build.
//!
//! When `ccgo build` encounters a dependency in `.ccgo/deps/<name>/` that
//! ships source code but no platform artifacts (lib/<platform>/), it
//! recursively spawns `ccgo build` inside the dep so the artifact form
//! that the consumer's resolved linkage needs gets produced. This module
//! is the driver for that step.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::builder::linkage::{detect_dep_artifacts, DepArtifacts};
use crate::commands::build::LinkType;
use crate::config::Linkage;

/// Pick the `--build-as` value for a recursive `ccgo build` invocation.
///
/// The dep's CCGO.toml may declare its own `[build].link_type`, but the
/// consumer's hint takes precedence: the consumer KNOWS what artifact
/// it needs to link against, and we'd otherwise produce the wrong shape.
///
/// * `hint = Some(SharedExternal)` → `--build-as shared` (we need the dep's .so)
/// * `hint = Some(StaticEmbedded)` or `Some(StaticExternal)` → `--build-as static`
/// * `hint = None` → `--build-as all` (consumer hasn't decided; cover both axes)
///
/// `consumer` is currently unused but kept in the signature for symmetry
/// with `resolve_linkage`; future linkage modes (e.g. a pure-shared dep that
/// must remain shared regardless of consumer) may want to consult it.
pub fn build_as_for_hint(_consumer: LinkType, hint: Option<Linkage>) -> LinkType {
    match hint {
        Some(Linkage::SharedExternal) => LinkType::Shared,
        Some(Linkage::StaticEmbedded) | Some(Linkage::StaticExternal) => LinkType::Static,
        None => LinkType::All,
    }
}

/// Compute a stable hash over (sorted src/ tree mtimes + sizes + paths) +
/// CCGO.toml content + the requested build-as. The mtime+size+path combo
/// is much cheaper than re-hashing every file's content while still
/// catching the cases ccgo cares about (file added, edited, removed,
/// renamed). For the build-as field we use the stable hand-written
/// `Display` impl ("static" / "shared" / "all") rather than `Debug`,
/// so future renames of the enum variants don't silently invalidate
/// every cached fingerprint.
///
/// Returns `Err` when `dep_root` does not exist — the materialize step
/// requires `ccgo fetch` to have populated the dep tree first, and a
/// silent fingerprint over an empty path would masquerade as a cache
/// hit on an unfetched dep.
pub fn compute_source_fingerprint(dep_root: &Path, build_as: LinkType) -> Result<String> {
    ensure!(
        dep_root.exists(),
        "dep root does not exist: {} (was `ccgo fetch` run?)",
        dep_root.display()
    );

    let mut hasher = Sha256::new();
    hasher.update(format!("build_as={build_as}\n").as_bytes());

    // CCGO.toml — full content so any TOML edit invalidates.
    let toml_path = dep_root.join("CCGO.toml");
    if toml_path.exists() {
        let content = std::fs::read(&toml_path)
            .with_context(|| format!("failed to read {}", toml_path.display()))?;
        hasher.update(b"toml=");
        hasher.update(&content);
        hasher.update(b"\n");
    }

    // src/ tree — sorted (path, mtime_nanos, size) tuples.
    let src = dep_root.join("src");
    if src.is_dir() {
        let mut entries: Vec<(PathBuf, u128, u64)> = WalkDir::new(&src)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                Some((e.path().to_path_buf(), mtime, meta.len()))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (path, mtime, size) in entries {
            hasher.update(path.to_string_lossy().as_bytes());
            hasher.update(b"\0");
            hasher.update(mtime.to_le_bytes());
            hasher.update(size.to_le_bytes());
            hasher.update(b"\n");
        }
    }

    Ok(format!("{:x}", hasher.finalize()))
}

/// Per-platform, per-build-as fingerprint sidecar path inside the dep root.
///
/// Sidecar name is `.ccgo_materialize_<platform>_<build_as>.fingerprint`.
/// Normalise an absolute project path into a single directory name by
/// replacing every `/`, `\`, and `:` with `-` and stripping a leading dash.
/// Used to bucket fingerprints per-project inside `~/.ccgo/cache/`.
fn normalize_path_for_cache(path: &Path) -> String {
    // Canonicalize resolves symlinks and makes the path absolute; fall back
    // to the raw value if the project root doesn't exist yet.
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    abs.to_string_lossy()
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_start_matches('-')
        .to_string()
}

/// Return the global fingerprint cache root: `~/.ccgo/cache/`.
/// All materialize fingerprints are stored here rather than inside the
/// project tree so that `ccgo build` leaves no generated files in the
/// project directory.
pub fn global_fingerprint_cache() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ccgo")
        .join("cache")
}

/// Return the path where the materialize fingerprint for `dep_name` should
/// be stored.
///
/// Layout: `<cache_base>/<normalised-project-root>/<scope>/<dep_name>/<platform>_<build_as>.fingerprint`
///
/// Splitting by project root prevents two projects that happen to share a
/// dep name from reading each other's fingerprints. `scope` isolates variant
/// overlays (e.g. `"oversea"`) so a same-named dep of a different version under
/// `.ccgo/variant-deps/<slug>` never reuses the base fingerprint; an empty
/// scope is treated as `"default"`. Splitting by build_as is essential when
/// multiple consumers materialise the same path-source dep with different
/// `--build-as` values concurrently.
///
/// `platform` must be lowercase. `cache_base` is typically
/// `global_fingerprint_cache()` in production and a `TempDir` in tests.
pub fn fingerprint_path(
    cache_base: &Path,
    project_root: &Path,
    dep_name: &str,
    platform: &str,
    build_as: LinkType,
    scope: &str,
) -> PathBuf {
    let normalized = normalize_path_for_cache(project_root);
    let scope = if scope.is_empty() { "default" } else { scope };
    cache_base
        .join(normalized)
        .join(scope)
        .join(dep_name)
        .join(format!("{platform}_{build_as}.fingerprint"))
}

/// Read a previously persisted fingerprint. `None` if the sidecar does
/// not exist yet; other I/O errors propagate as `Err`. The content is
/// trimmed so an external edit that adds a trailing newline (e.g. an
/// editor saving the file) doesn't break equality with the in-memory
/// digest.
pub fn read_fingerprint(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s.trim().to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Persist the fingerprint, creating parent directories if needed.
pub fn write_fingerprint(path: &Path, value: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    std::fs::write(path, value).with_context(|| format!("failed to write {}", path.display()))
}

/// For each declared dep that ships source we can rebuild from, spawn
/// `ccgo build` inside the dep when its artifacts are missing OR the
/// source has changed since the last materialize. Skip when both
/// artifacts are present AND the fingerprint matches.
///
/// `dep_hints` is `(name, hint)` for every entry in `[[dependencies]]` —
/// the resolved hint after CLI / toml precedence merging. `None` means
/// "no hint, build both forms".
///
/// `ccgo_bin` is the path to the ccgo binary; tests resolve it manually
/// because `CARGO_BIN_EXE_ccgo` is only injected for integration tests
/// in `tests/`. Production passes `std::env::current_exe()?`.
///
/// `consumer_link_type` is fixed at `LinkType::All` deliberately: we
/// build the worst-case artifact set so that regardless of whether the
/// ultimate consumer links statically or dynamically, the artifacts the
/// resolver needs are present. Threading the consumer's own link_type
/// here would couple `--build-as` for the *dep* to the *consumer*'s
/// preference, which is the wrong direction — the hint already encodes
/// what the consumer wants from the dep.
#[allow(clippy::too_many_arguments)]
pub fn materialize_source_deps_inner(
    project_root: &Path,
    platform: &str,
    archs: &[String],
    release: bool,
    dep_hints: &[(String, Option<Linkage>)],
    ccgo_bin: &str,
    cache_base: &Path,
    deps_root: &Path,
    fingerprint_scope: &str,
) -> Result<()> {
    materialize_source_deps_with_msvc(
        project_root,
        platform,
        archs,
        release,
        dep_hints,
        ccgo_bin,
        cache_base,
        deps_root,
        fingerprint_scope,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn materialize_source_deps_with_msvc(
    project_root: &Path,
    platform: &str,
    archs: &[String],
    release: bool,
    dep_hints: &[(String, Option<Linkage>)],
    ccgo_bin: &str,
    cache_base: &Path,
    deps_root: &Path,
    fingerprint_scope: &str,
    msvc: Option<&crate::config::WindowsMsvcConfig>,
    toolchain: Option<&str>,
) -> Result<()> {
    let platform_lc = platform.to_lowercase();
    let request = MaterializeRequest {
        project_root,
        platform_lc: &platform_lc,
        archs,
        release,
        ccgo_bin,
        cache_base,
        deps_root,
        fingerprint_scope,
        msvc,
        toolchain,
    };
    for (dep_name, hint) in dep_hints {
        request.materialize(dep_name, *hint)?;
    }
    Ok(())
}

struct MaterializeRequest<'a> {
    project_root: &'a Path,
    platform_lc: &'a str,
    archs: &'a [String],
    release: bool,
    ccgo_bin: &'a str,
    cache_base: &'a Path,
    deps_root: &'a Path,
    fingerprint_scope: &'a str,
    msvc: Option<&'a crate::config::WindowsMsvcConfig>,
    toolchain: Option<&'a str>,
}

impl MaterializeRequest<'_> {
    fn materialize(&self, dep_name: &str, hint: Option<Linkage>) -> Result<()> {
        let Some(dep_root) = self.source_dep_root(dep_name) else {
            self.check_prebuilt_msvc(dep_name)?;
            return Ok(());
        };

        let build_as = build_as_for_hint(LinkType::All, hint);
        let fp_path = fingerprint_path(
            self.cache_base,
            self.project_root,
            dep_name,
            self.platform_lc,
            build_as.clone(),
            self.fingerprint_scope,
        );
        let fp_now = self.source_fingerprint(&dep_root, dep_name, &build_as)?;
        if self.artifacts_are_current(&dep_root, &fp_path, &fp_now)? {
            return Ok(());
        }

        eprintln!(
            "📦 Materializing source-only dep '{}' for {} (--build-as {})",
            dep_name, self.platform_lc, build_as
        );
        self.run_dep_build(&dep_root, dep_name, &build_as)?;
        if let Some(msvc) = self.msvc {
            stage_msvc_libraries(&dep_root, msvc, self.release)?;
            write_msvc_artifacts(&dep_root, msvc, self.release)?;
        } else {
            bridge_cmake_build_to_lib(&dep_root, self.platform_lc, self.release)?;
        }
        write_fingerprint(&fp_path, &fp_now)?;
        Ok(())
    }

    fn source_fingerprint(&self, dep_root: &Path, dep_name: &str, build_as: &LinkType) -> Result<String> {
        let mut fp_now = compute_source_fingerprint(dep_root, build_as.clone())?;
        if let Some(msvc) = self.msvc {
            let config = crate::config::CcgoConfig::load_from(dep_root.join("CCGO.toml"))?;
            if let Some(local) = config
                .platforms
                .as_ref()
                .and_then(|p| p.windows.as_ref())
                .and_then(|w| w.msvc.as_ref())
            {
                ensure!(
                    local == msvc,
                    "Dependency '{}' MSVC settings {:?} conflict with consumer {:?}",
                    dep_name,
                    local,
                    msvc
                );
            }
            fp_now.push_str(&format!(
                "\nmsvc={}:{};release={};archs={:?};toolchain={:?}",
                msvc.toolset, msvc.runtime_library, self.release, self.archs, self.toolchain
            ));
        }
        Ok(fp_now)
    }

    fn check_prebuilt_msvc(&self, dep_name: &str) -> Result<()> {
            if let Some(msvc) = self.msvc {
                let root = self.deps_root.join(dep_name);
                let has_msvc = WalkDir::new(root.join("lib/windows"))
                    .into_iter()
                    .flatten()
                    .any(|entry| {
                        entry
                            .path()
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("lib"))
                    });
                if has_msvc {
                    check_msvc_artifacts(&root, msvc, self.release)?;
                }
            }
        Ok(())
    }

    fn source_dep_root(&self, dep_name: &str) -> Option<PathBuf> {
        let dep_root = self.deps_root.join(dep_name);
        if !dep_root.exists() {
            return None;
        }
        if !dep_root.join("src").is_dir() || !dep_root.join("CCGO.toml").is_file() {
            return None;
        }
        Some(dep_root)
    }

    fn artifacts_are_current(&self, dep_root: &Path, fp_path: &Path, fp_now: &str) -> Result<bool> {
        let fp_prev = read_fingerprint(fp_path)?;
        let artifacts_present = matches!(
            detect_dep_artifacts(dep_root, self.platform_lc),
            DepArtifacts::Both | DepArtifacts::OnlyStatic | DepArtifacts::OnlyShared
        );
        let abi_matches = self
            .msvc
            .map_or(true, |msvc| check_msvc_artifacts(dep_root, msvc, self.release).is_ok());
        if artifacts_present && abi_matches && Some(fp_now) == fp_prev.as_deref() {
            return Ok(true);
        }
        if artifacts_present && fp_prev.is_none() && self.msvc.is_none() {
            write_fingerprint(fp_path, fp_now)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn run_dep_build(&self, dep_root: &Path, dep_name: &str, build_as: &LinkType) -> Result<()> {
        let mut command = std::process::Command::new(self.ccgo_bin);
        command
            .arg("build")
            .arg(self.platform_lc)
            .current_dir(dep_root);
        if self.release {
            command.arg("--release");
        }
        if !self.archs.is_empty() {
            command.arg("--arch").arg(self.archs.join(","));
        }
        command.arg("--build-as").arg(build_as.to_string());
        if let Some(msvc) = self.msvc {
            command
                .arg("--toolchain")
                .arg(self.toolchain.unwrap_or("msvc"));
            command.env("CCGO_INTERNAL_MSVC_CONFIG", serde_json::to_string(msvc)?);
        }

        let status = command.status().with_context(|| {
            format!(
                "failed to spawn `ccgo build` for source-only dep '{}'",
                dep_name
            )
        })?;
        if status.success() {
            return Ok(());
        }
        anyhow::bail!(
            "recursive `ccgo build` for source-only dep '{}' (--build-as {}) \
             failed with exit code {:?}. The dep at {} could not be \
             compiled — check its CCGO.toml and try `ccgo build {} \
             --build-as {}` inside that directory to reproduce.",
            dep_name,
            build_as,
            status.code(),
            dep_root.display(),
            self.platform_lc,
            build_as,
        );
    }
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct MsvcArtifacts {
    #[serde(flatten)]
    config: crate::config::WindowsMsvcConfig,
    release: bool,
}

pub fn write_msvc_artifacts(
    root: &Path,
    config: &crate::config::WindowsMsvcConfig,
    release: bool,
) -> Result<PathBuf> {
    let path = root.join("lib/windows/msvc.json");
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&MsvcArtifacts {
            config: config.clone(),
            release,
        })?,
    )?;
    Ok(path)
}

fn check_msvc_artifacts(
    root: &Path,
    config: &crate::config::WindowsMsvcConfig,
    release: bool,
) -> Result<()> {
    let path = root.join("lib/windows/msvc.json");
    let metadata: MsvcArtifacts = serde_json::from_slice(&std::fs::read(&path)
        .with_context(|| format!("Cannot verify MSVC dependency at {}: missing lib/windows/msvc.json; rebuild it with this ccgo version", root.display()))?)?;
    let expected = MsvcArtifacts {
        config: config.clone(),
        release,
    };
    ensure!(
        metadata == expected,
        "MSVC dependency at {} has {:?}, consumer requires {:?}; rebuild the dependency",
        root.display(),
        metadata,
        expected
    );
    Ok(())
}

fn stage_msvc_libraries(
    root: &Path,
    config: &crate::config::WindowsMsvcConfig,
    release: bool,
) -> Result<()> {
    let platform = find_dep_build_platform_dir(root, "windows", release)
        .context("MSVC dependency build did not produce a Windows build directory")?;
    for link_type in ["static", "shared"] {
        let arch_dir = platform.join(link_type);
        if !arch_dir.is_dir() {
            continue;
        }
        for arch in std::fs::read_dir(arch_dir)?.flatten() {
            for (build_name, family) in [
                (
                    format!("msvc-{}-{}", config.toolset, config.runtime_library),
                    "msvc",
                ),
                ("mingw".to_string(), "mingw"),
            ] {
                let build = arch.path().join(build_name);
                if !build.is_dir() {
                    continue;
                }
                let dest = root
                    .join("lib/windows")
                    .join(link_type)
                    .join(family)
                    .join(arch.file_name());
                std::fs::create_dir_all(&dest)?;
                // Prefer ccgo's merged output; fall back to upstream install trees.
                for extension in ["lib", "dll", "a"] {
                    for directory in ["out", "install/lib", "install/bin", "lib", "bin"] {
                        let source = build.join(directory);
                        let Ok(entries) = std::fs::read_dir(source) else {
                            continue;
                        };
                        let mut copied = false;
                        for entry in entries.flatten() {
                            if entry.path().is_file()
                                && entry
                                    .path()
                                    .extension()
                                    .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
                            {
                                std::fs::copy(entry.path(), dest.join(entry.file_name()))?;
                                copied = true;
                            }
                        }
                        if copied {
                            break;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod msvc_tests {
    use super::*;

    #[test]
    fn metadata_requires_matching_toolset_runtime_and_mode() {
        let temp = tempfile::tempdir().unwrap();
        let config = crate::config::WindowsMsvcConfig::default();
        assert!(check_msvc_artifacts(temp.path(), &config, true).is_err());
        write_msvc_artifacts(temp.path(), &config, true).unwrap();
        check_msvc_artifacts(temp.path(), &config, true).unwrap();
        assert!(check_msvc_artifacts(temp.path(), &config, false).is_err());
        for other in [
            crate::config::WindowsMsvcConfig {
                toolset: "v143".into(),
                ..config.clone()
            },
            crate::config::WindowsMsvcConfig {
                runtime_library: "MD".into(),
                ..config.clone()
            },
        ] {
            assert!(check_msvc_artifacts(temp.path(), &other, true).is_err());
        }
    }

    #[cfg(unix)]
    #[test]
    fn recursive_build_inherits_settings_and_invalidates_cache() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let dep = root.join(".ccgo/deps/leaf");
        std::fs::create_dir_all(dep.join("src")).unwrap();
        std::fs::write(
            dep.join("CCGO.toml"),
            "[package]\nname='leaf'\nversion='1.0.0'\n",
        )
        .unwrap();
        let bin = root.join("fake-ccgo");
        std::fs::write(
            &bin,
            r#"#!/bin/sh
set -eu
echo "$CCGO_INTERNAL_MSVC_CONFIG" >> received.jsonl
echo "$*" >> received.args
mkdir -p ccgo_build/release/windows/static/x86_64/msvc-v142-MT/out
mkdir -p ccgo_build/release/windows/static/x86_64/msvc-v143-MT/out
echo library > ccgo_build/release/windows/static/x86_64/msvc-v142-MT/out/leaf.lib
echo library > ccgo_build/release/windows/static/x86_64/msvc-v143-MT/out/leaf.lib
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = crate::config::WindowsMsvcConfig::default();
        let archs = vec!["x86_64".into()];
        let hints = vec![("leaf".into(), Some(Linkage::StaticExternal))];
        let cache = root.join("cache");
        let run = |config: &crate::config::WindowsMsvcConfig| {
            materialize_source_deps_with_msvc(
                root,
                "windows",
                &archs,
                true,
                &hints,
                bin.to_str().unwrap(),
                &cache,
                &root.join(".ccgo/deps"),
                "default",
                Some(config),
                Some("msvc"),
            )
        };
        run(&config).unwrap();
        run(&config).unwrap();
        assert_eq!(
            std::fs::read_to_string(dep.join("received.jsonl"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let other = crate::config::WindowsMsvcConfig {
            toolset: "v143".into(),
            ..config
        };
        run(&other).unwrap();
        let received = std::fs::read_to_string(dep.join("received.jsonl")).unwrap();
        assert_eq!(received.lines().count(), 2);
        assert_eq!(
            serde_json::from_str::<crate::config::WindowsMsvcConfig>(
                received.lines().last().unwrap()
            )
            .unwrap(),
            other
        );
        assert!(std::fs::read_to_string(dep.join("received.args"))
            .unwrap()
            .contains("--toolchain msvc"));
        assert!(dep
            .join("lib/windows/static/msvc/x86_64/leaf.lib")
            .is_file());
        check_msvc_artifacts(&dep, &other, true).unwrap();
        std::fs::write(
            dep.join("CCGO.toml"),
            "[package]\nname='leaf'\nversion='1.0.0'\n[platforms.windows.msvc]\ntoolset='v142'\n",
        )
        .unwrap();
        assert!(run(&other).unwrap_err().to_string().contains("conflict"));
    }
}

/// After `ccgo build` finishes inside a path-source dep, expose its
/// `cmake_build/<profile>/<platform>/` tree as `lib/<platform>/` so the
/// consumer's `FindCCGODependencies.cmake` walks find the artifacts.
///
/// Layout per link-type:
/// * **Apple** (xcframework available) — creates per-xcframework links at
///   `lib/<platform>/<link_type>/<name>.xcframework` pointing into
///   `cmake_build/<profile>/<platform>/<link_type>/xcframework/<name>.xcframework`.
///   This matches `FindCCGODependencies.cmake`'s `file(GLOB *.xcframework
///   ${LIB_DIR})` walk, which expects the bundle at the top of `<link_type>/`.
/// * **Non-Apple** (Android/OHOS/Linux/Windows) — links the entire
///   `<link_type>/` subtree wholesale. The ccgo_build layout already
///   mirrors `<link_type>/<arch>/<lib>` so a coarse symlink works.
///
/// Pre-existing `lib/<platform>/<link_type>/` content (e.g. a hand-committed
/// xcframework symlink in the linkage fixtures) is left alone — we operate
/// at link-type granularity so a half-curated layout (`static/` committed,
/// `shared/` missing) lets the bridge fill in only the absent half.
///
/// Windows uses NTFS directory junctions via `mklink /J`. Junctions don't
/// require admin or Developer Mode (unlike Win32 symlinks), so this works
/// for any user on any modern Windows. They behave like symlinks for the
/// CMake-Find globs we care about.
/// Locate the build platform directory for a dependency.
///
/// Checks both the new `ccgo_build/<mode[-profile]>/<platform>/` layout and
/// the legacy `cmake_build/<mode>/<platform>/` layout (Python ccgo projects).
/// Also tries the dep's configured `[build].build_dir` if CCGO.toml can be loaded.
///
/// Returns `None` if no matching directory exists.
fn find_dep_build_platform_dir(dep_root: &Path, platform: &str, release: bool) -> Option<PathBuf> {
    let mode = if release { "release" } else { "debug" };

    // Determine which build directory name the dep uses.
    let build_dir_name = crate::config::CcgoConfig::load_from(dep_root.join("CCGO.toml"))
        .map(|cfg| cfg.build_dir_name().to_string())
        .unwrap_or_else(|_| crate::utils::paths::CCGO_BUILD_DIR.to_string());

    // Scan ccgo_build (or custom build_dir) for any subdir whose name equals
    // the mode or starts with "{mode}-" (profile variant).
    let build_root = dep_root.join(&build_dir_name);
    if build_root.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&build_root) {
            let mut candidates: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name == mode || name.starts_with(&format!("{mode}-"))
                })
                .map(|e| e.path().join(platform))
                .filter(|p| p.is_dir())
                .collect();
            // Prefer exact match (no profile) over profile variants.
            candidates.sort_by_key(|p| {
                p.parent()
                    .and_then(|pp| pp.file_name())
                    .map(|n| n.to_string_lossy().len())
                    .unwrap_or(0)
            });
            if let Some(first) = candidates.into_iter().next() {
                return Some(first);
            }
        }
    }

    // Legacy layout: cmake_build/<mode>/<platform>/
    let legacy = dep_root.join("cmake_build").join(mode).join(platform);
    if legacy.is_dir() {
        return Some(legacy);
    }

    None
}

fn bridge_cmake_build_to_lib(dep_root: &Path, platform: &str, release: bool) -> Result<()> {
    let cmake_build_platform = find_dep_build_platform_dir(dep_root, platform, release);
    let Some(cmake_build_platform) = cmake_build_platform else {
        // Build didn't produce the expected output tree. Most likely the
        // dep's CMake template doesn't write into ccgo_build/<profile>/
        // (older fixture, custom CCGO.toml). Leave lib/ alone and let
        // resolve_linkage surface the missing-artifacts error downstream.
        return Ok(());
    };

    let lib_platform = dep_root.join("lib").join(platform);

    for link_type in ["shared", "static"] {
        let cmake_link_dir = cmake_build_platform.join(link_type);
        if !cmake_link_dir.is_dir() {
            continue;
        }

        let lib_link_dir = lib_platform.join(link_type);
        if lib_link_dir.exists() {
            // Pre-existing — committed by the dep author, or bridged on a
            // prior run. Don't disturb.
            continue;
        }

        // Apple variant: cmake_build contains an extra `xcframework/`
        // intermediate dir under each link_type. Bridge per-bundle so
        // FindCCGODependencies's `file(GLOB *.xcframework ${LIB_DIR})`
        // sees the bundles at the depth it expects.
        let xcfw_intermediate = cmake_link_dir.join("xcframework");
        if xcfw_intermediate.is_dir() {
            std::fs::create_dir_all(&lib_link_dir)
                .with_context(|| format!("failed to create {}", lib_link_dir.display()))?;
            for entry in std::fs::read_dir(&xcfw_intermediate)
                .with_context(|| format!("failed to read {}", xcfw_intermediate.display()))?
            {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".xcframework")
                {
                    create_dir_link(&entry.path(), &lib_link_dir.join(entry.file_name()))?;
                }
            }
        } else {
            // Non-Apple: the cmake_build subtree mirrors
            // `<link_type>/<arch>/<lib>`. A wholesale link is enough.
            std::fs::create_dir_all(&lib_platform)
                .with_context(|| format!("failed to create {}", lib_platform.display()))?;
            create_dir_link(&cmake_link_dir, &lib_link_dir)?;
        }
    }

    Ok(())
}

/// Cross-platform "make a directory link from `target` pointing at `source`".
///
/// * Unix: standard `symlink` (always available).
/// * Windows: NTFS junction via `cmd /c mklink /J`. Junctions don't need
///   admin or Developer Mode, work on the same volume (which the ccgo_build
///   tree always is — it's inside the dep), and behave like symlinks for
///   `file(GLOB ...)` and `EXISTS` which is all FindCCGODependencies needs.
///
/// `target` must not yet exist; `source` must exist and be a directory. The
/// bridge caller already enforces those invariants.
fn create_dir_link(source: &Path, target: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, target).with_context(|| {
            format!(
                "failed to symlink {} -> {}",
                target.display(),
                source.display()
            )
        })
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(target)
            .arg(source)
            .status()
            .with_context(|| {
                format!(
                    "failed to spawn `cmd /c mklink /J` for {} -> {}",
                    target.display(),
                    source.display()
                )
            })?;
        if !status.success() {
            anyhow::bail!(
                "`mklink /J {} {}` exited with code {:?}",
                target.display(),
                source.display(),
                status.code()
            );
        }
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (source, target);
        anyhow::bail!("create_dir_link is not implemented for this OS");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every test sweeps all three consumer variants so that the day
    /// `_consumer` becomes load-bearing, any per-consumer divergence
    /// fires a test failure here instead of silently shipping.
    const ALL_CONSUMERS: [LinkType; 3] = [LinkType::Shared, LinkType::Static, LinkType::All];

    #[test]
    fn no_hint_means_build_both_for_every_consumer() {
        for consumer in ALL_CONSUMERS {
            assert_eq!(
                build_as_for_hint(consumer.clone(), None),
                LinkType::All,
                "consumer={consumer:?}"
            );
        }
    }

    #[test]
    fn shared_external_hint_picks_shared_for_every_consumer() {
        for consumer in ALL_CONSUMERS {
            assert_eq!(
                build_as_for_hint(consumer.clone(), Some(Linkage::SharedExternal)),
                LinkType::Shared,
                "consumer={consumer:?}"
            );
        }
    }

    #[test]
    fn static_embedded_hint_picks_static_for_every_consumer() {
        for consumer in ALL_CONSUMERS {
            assert_eq!(
                build_as_for_hint(consumer.clone(), Some(Linkage::StaticEmbedded)),
                LinkType::Static,
                "consumer={consumer:?}"
            );
        }
    }

    #[test]
    fn static_external_hint_picks_static_for_every_consumer() {
        for consumer in ALL_CONSUMERS {
            assert_eq!(
                build_as_for_hint(consumer.clone(), Some(Linkage::StaticExternal)),
                LinkType::Static,
                "consumer={consumer:?}"
            );
        }
    }

    #[test]
    fn fingerprint_changes_when_source_file_is_modified() {
        use std::fs;
        let tmp = tempfile::TempDir::new().unwrap();
        let dep = tmp.path().join("leaf");
        fs::create_dir_all(dep.join("src")).unwrap();
        fs::write(dep.join("CCGO.toml"), "[project]\nname=\"leaf\"\n").unwrap();
        fs::write(dep.join("src/leaf.cc"), "int x() { return 1; }\n").unwrap();

        let fp1 = compute_source_fingerprint(&dep, LinkType::All).unwrap();

        // Modify the source. Use a different byte length so the size axis
        // alone discriminates the fingerprint — that keeps the test robust
        // on filesystems with coarse mtime resolution (FAT32, some network
        // mounts) where a quick rewrite could otherwise share an mtime.
        fs::write(dep.join("src/leaf.cc"), "int x() { return 42; }\n").unwrap();

        let fp2 = compute_source_fingerprint(&dep, LinkType::All).unwrap();
        assert_ne!(
            fp1, fp2,
            "fingerprint should change when src content changes"
        );
    }

    #[test]
    fn fingerprint_changes_when_build_as_differs() {
        use std::fs;
        let tmp = tempfile::TempDir::new().unwrap();
        let dep = tmp.path().join("leaf");
        fs::create_dir_all(dep.join("src")).unwrap();
        fs::write(dep.join("CCGO.toml"), "[project]\nname=\"leaf\"\n").unwrap();
        fs::write(dep.join("src/leaf.cc"), "int x() {}\n").unwrap();

        let fp_static = compute_source_fingerprint(&dep, LinkType::Static).unwrap();
        let fp_shared = compute_source_fingerprint(&dep, LinkType::Shared).unwrap();
        assert_ne!(
            fp_static, fp_shared,
            "different --build-as must yield different fingerprints"
        );
    }

    #[test]
    fn fingerprint_errors_when_dep_root_does_not_exist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let nonexistent = tmp.path().join("never-fetched");
        let err = compute_source_fingerprint(&nonexistent, LinkType::All).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("does not exist"),
            "expected `does not exist` in error, got: {msg}"
        );
        assert!(
            msg.contains("ccgo fetch"),
            "expected pointer to `ccgo fetch` in error, got: {msg}"
        );
    }

    #[test]
    fn fingerprint_persists_to_disk_and_reads_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("macos_both.fingerprint");
        write_fingerprint(&path, "abc123").unwrap();
        let read = read_fingerprint(&path).unwrap();
        assert_eq!(read, Some("abc123".to_string()));
    }

    #[test]
    fn missing_fingerprint_file_reads_as_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("nonexistent.fingerprint");
        assert_eq!(read_fingerprint(&path).unwrap(), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn materialize_rebuilds_source_only_dep() {
        // First-build path: a path-source dep with no prior artifacts must
        // get a successful recursive `ccgo build` and the fingerprint
        // sidecar persisted. The cache-hit and cache-miss paths are
        // exercised separately by the synthetic tests below — they don't
        // rely on the real ccgo build pipeline producing the
        // `lib/<platform>/` layout that `detect_dep_artifacts` looks at.
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let consumer = manifest_dir.join("tests/fixtures/source_only/consumer");
        let leaf = manifest_dir.join("tests/fixtures/source_only/leaf");

        let _ = std::fs::remove_dir_all(consumer.join(".ccgo"));
        let _ = std::fs::remove_dir_all(leaf.join("ccgo_build"));
        let _ = std::fs::remove_dir_all(leaf.join("cmake_build")); // legacy cleanup
        let _ = std::fs::remove_dir_all(leaf.join("lib"));

        let cache_dir = tempfile::TempDir::new().unwrap();

        let deps_dir = consumer.join(".ccgo/deps");
        std::fs::create_dir_all(&deps_dir).unwrap();
        std::os::unix::fs::symlink(&leaf, deps_dir.join("leaf")).unwrap();

        // CARGO_BIN_EXE_<name> is only injected for integration tests in
        // tests/, not for in-source #[cfg(test)] modules. Resolve under
        // target/<profile>/ — `cargo test` builds the binary into the
        // same profile dir as the test runner.
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let ccgo_bin = manifest_dir.join("target").join(profile).join("ccgo");
        assert!(
            ccgo_bin.exists(),
            "ccgo binary not found at {} — run `cargo build --bin ccgo`",
            ccgo_bin.display()
        );

        let result = materialize_source_deps_inner(
            &consumer,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            ccgo_bin.to_str().unwrap(),
            cache_dir.path(),
            &deps_dir,
            "default",
        );
        assert!(
            result.is_ok(),
            "materialize_source_deps_inner failed: {result:?}"
        );

        // After the spawn, leaf must have build output AND the fingerprint
        // sidecar in the global cache dir.
        assert!(
            leaf.join("ccgo_build").exists() || leaf.join("cmake_build").exists(),
            "leaf should have produced ccgo_build/ (or legacy cmake_build/) after materialize"
        );
        // hint=None → driver picks build_as=Both → sidecar lives at the Both variant.
        let fp_expected = fingerprint_path(
            cache_dir.path(),
            &consumer,
            "leaf",
            "macos",
            LinkType::All,
            "default",
        );
        assert!(
            fp_expected.exists(),
            "fingerprint sidecar should be persisted in cache dir after a successful spawn"
        );
    }

    /// Build a synthetic dep tree at `dep_root` with src/, CCGO.toml, and a
    /// minimal `lib/macos/static/<name>.a` so `detect_dep_artifacts` reports
    /// `OnlyStatic`. Returns the path to the dep root.
    #[cfg(test)]
    fn make_synthetic_dep(parent: &Path, name: &str) -> PathBuf {
        let dep = parent.join(".ccgo/deps").join(name);
        std::fs::create_dir_all(dep.join("src")).unwrap();
        std::fs::create_dir_all(dep.join("lib/macos/static")).unwrap();
        std::fs::write(dep.join("CCGO.toml"), "[project]\nname=\"x\"\n").unwrap();
        std::fs::write(dep.join("src/x.cc"), "int x() { return 0; }\n").unwrap();
        std::fs::write(
            dep.join(format!("lib/macos/static/lib{name}.a")),
            b"!<arch>\n",
        )
        .unwrap();
        dep
    }

    #[test]
    fn cache_hit_skips_spawn_when_artifacts_present_and_fingerprint_matches() {
        // Wires up a synthetic dep where lib/ is already populated and the
        // fingerprint sidecar matches the current source. The driver MUST
        // skip the spawn entirely; we prove that by passing a non-existent
        // binary path that would error if spawned.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let dep_root = make_synthetic_dep(&project, "leaf");
        let cache = tmp.path().join("cache");

        let build_as = build_as_for_hint(LinkType::All, None);
        let fp = compute_source_fingerprint(&dep_root, build_as.clone()).unwrap();
        write_fingerprint(
            &fingerprint_path(&cache, &project, "leaf", "macos", build_as.clone(), "default"),
            &fp,
        )
        .unwrap();

        let sentinel = tmp.path().join("does-not-exist-and-must-not-be-spawned");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_ok(),
            "cache hit should skip spawn entirely; got error: {result:?}"
        );
    }

    #[test]
    fn cache_miss_attempts_spawn_when_source_changed() {
        // Same shape as cache_hit, but with a stale fingerprint. The driver
        // MUST try to spawn; the spawn fails (sentinel binary missing),
        // which the test asserts as proof the spawn was attempted.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let _dep_root = make_synthetic_dep(&project, "leaf");
        let cache = tmp.path().join("cache");

        // Persist a fingerprint that won't match the current source.
        // Hint=None → driver picks build_as=Both, so write the sidecar
        // for that variant.
        write_fingerprint(
            &fingerprint_path(&cache, &project, "leaf", "macos", LinkType::All, "default"),
            "stale-fingerprint-0000",
        )
        .unwrap();

        let sentinel = tmp.path().join("does-not-exist-and-spawn-must-error");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_err(),
            "cache miss must attempt spawn (which fails on the sentinel)"
        );
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("failed to spawn") || msg.contains("'leaf'"),
            "expected spawn-attempt error mentioning the dep, got: {msg}"
        );
    }

    #[test]
    fn first_run_with_prebuilt_artifacts_trusts_them_and_records_fingerprint() {
        // Dep ships pre-built artifacts (e.g. hand-committed xcframework
        // symlinks like tests/fixtures/linkage/leaf) and has never been
        // through materialize. The driver MUST trust the artifacts,
        // record a fingerprint for future invalidation, and NOT spawn —
        // rebuilding from scratch would clobber the curated layout.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let _dep_root = make_synthetic_dep(&project, "leaf");
        let cache = tmp.path().join("cache");

        // The driver picks build_as=Both for hint=None, so the sidecar
        // it will write/read lives at the Both variant path.
        let fp_path = fingerprint_path(&cache, &project, "leaf", "macos", LinkType::All, "default");
        assert!(
            !fp_path.exists(),
            "test setup invariant: no fingerprint sidecar yet"
        );

        let sentinel = tmp.path().join("does-not-exist-and-must-not-be-spawned");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_ok(),
            "first run with prebuilt artifacts should skip spawn; got: {result:?}"
        );
        assert!(
            fp_path.exists(),
            "fingerprint sidecar should be persisted in cache dir on first-run trust path"
        );
    }

    #[test]
    fn cache_miss_when_artifacts_deleted_even_if_fingerprint_matches() {
        // Source unchanged → fingerprint matches; but lib/ has been wiped
        // (e.g. user `rm -rf lib/`). The driver must still spawn.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let dep_root = make_synthetic_dep(&project, "leaf");
        let cache = tmp.path().join("cache");

        let build_as = build_as_for_hint(LinkType::All, None);
        let fp = compute_source_fingerprint(&dep_root, build_as.clone()).unwrap();
        write_fingerprint(
            &fingerprint_path(&cache, &project, "leaf", "macos", build_as.clone(), "default"),
            &fp,
        )
        .unwrap();

        // Now wipe lib/ to simulate the user nuking build artifacts.
        std::fs::remove_dir_all(dep_root.join("lib")).unwrap();

        let sentinel = tmp.path().join("does-not-exist");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_err(),
            "missing artifacts must trigger spawn even when fingerprint matches"
        );
    }

    #[test]
    fn binary_only_dep_is_skipped() {
        // A dep that has no src/ + CCGO.toml is binary-only and must not
        // be a candidate for materialize. Verify by making the spawn fail
        // if the driver were to try.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        let dep = project.join(".ccgo/deps/binarydep");
        std::fs::create_dir_all(dep.join("lib/macos/shared")).unwrap();
        std::fs::write(
            dep.join("lib/macos/shared/libbinarydep.dylib"),
            b"fake-dylib",
        )
        .unwrap();

        let cache = tmp.path().join("cache");
        let sentinel = tmp.path().join("does-not-exist");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("binarydep".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_ok(),
            "binary-only deps must be skipped without attempting spawn; got: {result:?}"
        );
    }

    #[test]
    fn missing_dep_root_is_skipped() {
        // A dep listed in dep_hints but never fetched (no .ccgo/deps/<name>/
        // dir) must be silently skipped — resolve_linkage will surface the
        // missing-artifacts error if it actually matters at link time.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".ccgo/deps")).unwrap();

        let cache = tmp.path().join("cache");
        let sentinel = tmp.path().join("does-not-exist");
        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("ghost".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &project.join(".ccgo/deps"),
            "default",
        );
        assert!(
            result.is_ok(),
            "missing dep_root must be skipped without spawn; got: {result:?}"
        );
    }

    #[test]
    fn fingerprint_path_isolates_variant_scopes() {
        let cache = std::path::Path::new("/tmp/cache");
        let project = std::path::Path::new("/proj");
        let default_fp = fingerprint_path(cache, project, "leaf", "macos", LinkType::All, "default");
        let oversea_fp = fingerprint_path(cache, project, "leaf", "macos", LinkType::All, "oversea");
        assert_ne!(
            default_fp, oversea_fp,
            "variant overlay must isolate fingerprints so same-named deps of \
             different versions never reuse each other's sidecar"
        );
        // Empty scope collapses to "default".
        assert_eq!(
            fingerprint_path(cache, project, "leaf", "macos", LinkType::All, ""),
            default_fp
        );
        assert!(default_fp.to_string_lossy().contains("default"));
        assert!(oversea_fp.to_string_lossy().contains("oversea"));
    }

    #[test]
    fn materialize_resolves_source_dep_from_variant_root_not_base() {
        // A source-only dep installed under `.ccgo/variant-deps/<slug>/` must be
        // materialized from the variant root, and its fingerprint recorded under
        // the variant scope — never the base `.ccgo/deps` root.
        let tmp = tempfile::TempDir::new().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join(".ccgo/deps")).unwrap();
        let variant_root = project.join(".ccgo/variant-deps/oversea");
        let dep = variant_root.join("leaf");
        std::fs::create_dir_all(dep.join("src")).unwrap();
        std::fs::create_dir_all(dep.join("lib/macos/static")).unwrap();
        std::fs::write(dep.join("CCGO.toml"), "[project]\nname=\"x\"\n").unwrap();
        std::fs::write(dep.join("src/x.cc"), "int x() { return 0; }\n").unwrap();
        std::fs::write(dep.join("lib/macos/static/libleaf.a"), b"!<arch>\n").unwrap();

        let cache = tmp.path().join("cache");
        let sentinel = tmp.path().join("does-not-exist");

        let result = materialize_source_deps_inner(
            &project,
            "macos",
            &[],
            false,
            &[("leaf".to_string(), None)],
            sentinel.to_str().unwrap(),
            &cache,
            &variant_root,
            "oversea",
        );
        assert!(result.is_ok(), "variant materialize failed: {result:?}");

        let oversea_fp =
            fingerprint_path(&cache, &project, "leaf", "macos", LinkType::All, "oversea");
        assert!(
            oversea_fp.exists(),
            "variant scope fingerprint should be recorded: {}",
            oversea_fp.display()
        );

        let base_fp =
            fingerprint_path(&cache, &project, "leaf", "macos", LinkType::All, "default");
        assert!(
            !base_fp.exists(),
            "base scope must not record a fingerprint for a variant-only dep"
        );
    }
}
