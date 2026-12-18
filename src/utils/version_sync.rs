//! Cross-manifest version synchronization.
//!
//! Keeps auxiliary platform manifests (Android Gradle version catalog, OHOS
//! oh-package.json5) in lockstep with CCGO.toml's canonical `package.version`.
//!
//! Each sync function is silently tolerant: if the target file is missing or
//! the expected key is absent, it returns without error. That way projects
//! without a Gradle catalog or OHOS manifest aren't penalized.

use std::path::{Path, PathBuf};

use regex::Regex;

/// Relative path (from the CCGO project root) to the Android Gradle version
/// catalog that gets kept in sync.
pub const ANDROID_VERSION_CATALOG: &str = "android/gradle/libs.versions.toml";

/// Relative path (from the CCGO project root) to the OHOS package manifest
/// that gets kept in sync.
pub const OHOS_PACKAGE_MANIFEST: &str = "ohos/main_ohos_sdk/oh-package.json5";

/// Snapshot a generated/platform manifest before temporarily applying a
/// variant's publish overrides. Restores the original bytes on drop.
pub struct RestoreFile {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

impl RestoreFile {
    pub fn capture(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            original: std::fs::read(path).ok(),
        }
    }

    pub fn restore(&mut self) {
        if let Some(bytes) = self.original.take() {
            let _ = std::fs::write(&self.path, bytes);
        }
    }
}

impl Drop for RestoreFile {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Sync CCGO.toml's project.version into the Android Gradle version catalog.
///
/// Updates `commMainProject = "<version>"` in-place, preserving indentation
/// and quoting. Silently no-ops when the catalog is missing or the key is
/// absent — this keeps the function safe for projects that don't use a Gradle
/// version catalog.
///
/// `catalog` is the full path to `libs.versions.toml` (callers typically
/// resolve it as `<project_root>/android/gradle/libs.versions.toml`).
pub fn sync_gradle_version_catalog(catalog: &Path, version: &str) {
    // (?m) = multiline so ^ matches line starts. Capture group 1 preserves the
    // indentation and `commMainProject = "` prefix, group 2 preserves the closing quote.
    let pattern = r#"(?m)^(\s*commMainProject\s*=\s*")[^"]*(")"#;
    sync_regex_value(catalog, pattern, version, "commMainProject");
}

/// Sync a variant's publish channel into the Android Gradle version catalog.
/// Silently no-ops when the catalog or `commPublishChannelDesc` key is absent.
pub fn sync_gradle_publish_channel(catalog: &Path, channel: &str) {
    let pattern = r#"(?m)^(\s*commPublishChannelDesc\s*=\s*")[^"]*(")"#;
    sync_regex_value(catalog, pattern, channel, "commPublishChannelDesc");
}

/// Sync a variant's Android dependency override into the Gradle catalog's
/// `commDependencies = """..."""` list. Silently no-ops when the key is absent.
pub fn sync_gradle_dependencies(catalog: &Path, coordinates: &[String]) {
    let content = match std::fs::read_to_string(catalog) {
        Ok(content) => content,
        Err(_) => return,
    };
    let Ok(re) = Regex::new(r#"(?s)(commDependencies\s*=\s*""")(.*?)(""")"#) else {
        return;
    };
    if !re.is_match(&content) {
        return;
    }
    let body = if coordinates.is_empty() {
        String::new()
    } else {
        coordinates
            .iter()
            .map(|coordinate| format!("                    {coordinate},"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let replacement = format!("${{1}}\n{body}\n                   ${{3}}");
    let updated = re.replace(&content, replacement).to_string();
    if updated != content {
        if let Err(error) = std::fs::write(catalog, updated) {
            eprintln!(
                "Warning: failed to sync {} commDependencies: {}",
                catalog.display(),
                error
            );
        }
    }
}

/// Sync CCGO.toml's project.version into the OHOS oh-package.json5 manifest.
///
/// Updates the top-level `"version": "<version>"` field. Silently no-ops when
/// the file is missing or the field is absent — safe for projects without an
/// OHOS manifest.
///
/// `manifest` is the full path to `oh-package.json5` (callers typically
/// resolve it as `<project_root>/ohos/main_ohos_sdk/oh-package.json5`).
pub fn sync_oh_package_version(manifest: &Path, version: &str) {
    let pattern = r#"(?m)^(\s*"version"\s*:\s*")[^"]*(")"#;
    sync_regex_value(manifest, pattern, version, "version");
}

/// Rewrite the top-level `name` field of an `oh-package.json5` document.
pub fn rewrite_oh_package_name(content: &str, package: &str) -> String {
    let Ok(re) = Regex::new(r#"(?m)^(\s*"name"\s*:\s*")[^"]*(")"#) else {
        return content.to_string();
    };
    re.replace(content, format!("${{1}}{package}${{2}}")).to_string()
}

/// Rewrite the top-level `dependencies` object of an `oh-package.json5`
/// document. Entries are emitted as a JSON-compatible object body.
pub fn rewrite_oh_package_dependencies(
    content: &str,
    dependencies: &[(String, String)],
) -> String {
    let Ok(re) = Regex::new(r#"(?s)("dependencies"\s*:\s*\{)([^}]*)(\})"#) else {
        return content.to_string();
    };
    let Some(captures) = re.captures(content) else {
        return content.to_string();
    };
    let existing = captures.get(2).map(|m| m.as_str()).unwrap_or_default();
    // Local native-library entries (`file:...`) are managed by the platform
    // toolchain, not by CCGO.toml, so preserve them while replacing the
    // CCGO-managed external dependency list.
    let mut merged: Vec<(String, String)> = Vec::new();
    if let Ok(pair_re) = Regex::new(r#"(?s)"([^"]+)"\s*:\s*"([^"]*)""#) {
        for captures in pair_re.captures_iter(existing) {
            let name = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
            let value = captures.get(2).map(|m| m.as_str()).unwrap_or_default();
            if value.starts_with("file:") {
                merged.push((name.to_string(), value.to_string()));
            }
        }
    }
    for (name, version) in dependencies {
        merged.retain(|(existing, _)| existing != name);
        merged.push((name.clone(), version.clone()));
    }
    let body = if merged.is_empty() {
        String::new()
    } else {
        let entries = merged
            .iter()
            .map(|(name, version)| {
                format!(
                    "    {}: {}",
                    serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\"")),
                    serde_json::to_string(version).unwrap_or_else(|_| format!("\"{version}\""))
                )
            })
            .collect::<Vec<_>>()
            .join(",\n");
        format!("\n{entries}\n  ")
    };
    let end = captures.get(1).unwrap().end();
    let closing_start = captures.get(3).unwrap().start();
    format!("{}{}{}", &content[..end], body, &content[closing_start..])
}

/// Sync a variant's OHPM package name into `oh-package.json5`.
pub fn sync_oh_package_name(manifest: &Path, package: &str) {
    let content = match std::fs::read_to_string(manifest) {
        Ok(content) => content,
        Err(_) => return,
    };
    let updated = rewrite_oh_package_name(&content, package);
    if updated != content {
        if let Err(error) = std::fs::write(manifest, updated) {
            eprintln!(
                "Warning: failed to sync {} name: {}",
                manifest.display(),
                error
            );
        }
    }
}

/// Sync a variant's OHPM dependency map into `oh-package.json5`.
pub fn sync_oh_package_dependencies(manifest: &Path, dependencies: &[(String, String)]) {
    let content = match std::fs::read_to_string(manifest) {
        Ok(content) => content,
        Err(_) => return,
    };
    let updated = rewrite_oh_package_dependencies(&content, dependencies);
    if updated != content {
        if let Err(error) = std::fs::write(manifest, updated) {
            eprintln!(
                "Warning: failed to sync {} dependencies: {}",
                manifest.display(),
                error
            );
        }
    }
}

/// Generic helper: find a line matching `pattern` (which must have two capture
/// groups surrounding the value), replace the value with `new_value`, and
/// write the file back. Silently skips when the file or pattern is absent.
///
/// `label` is the field name used in the informational message printed on
/// success ("Synced <path> <label> -> <value>").
fn sync_regex_value(path: &Path, pattern: &str, new_value: &str, label: &str) {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return,
    };

    let Ok(re) = Regex::new(pattern) else { return };
    if !re.is_match(&content) {
        return;
    }

    let new_content = re
        .replace(&content, format!("${{1}}{new_value}${{2}}"))
        .to_string();
    if new_content == content {
        return;
    }

    if let Err(e) = std::fs::write(path, new_content) {
        eprintln!(
            "Warning: failed to sync {} -> {}: {}",
            path.display(),
            new_value,
            e
        );
        return;
    }
    eprintln!("Synced {} {label} -> {}", path.display(), new_value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn sync_gradle_catalog_updates_value() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "[versions]").unwrap();
        writeln!(f, "commMainProject = \"1.0.0\"").unwrap();
        writeln!(f, "kotlin = \"1.9.0\"").unwrap();
        f.flush().unwrap();

        sync_gradle_version_catalog(f.path(), "2.0.0");

        let updated = std::fs::read_to_string(f.path()).unwrap();
        assert!(updated.contains("commMainProject = \"2.0.0\""));
        assert!(updated.contains("kotlin = \"1.9.0\"")); // unrelated lines untouched
    }

    #[test]
    fn sync_oh_package_updates_value() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "{{").unwrap();
        writeln!(f, "  \"name\": \"my-lib\",").unwrap();
        writeln!(f, "  \"version\": \"1.0.0\",").unwrap();
        writeln!(f, "}}").unwrap();
        f.flush().unwrap();

        sync_oh_package_version(f.path(), "2.3.4");

        let updated = std::fs::read_to_string(f.path()).unwrap();
        assert!(updated.contains("\"version\": \"2.3.4\""));
        assert!(updated.contains("\"name\": \"my-lib\""));
    }

    #[test]
    fn missing_file_is_silent() {
        // Should not panic or error — silently no-ops
        sync_gradle_version_catalog(Path::new("/nonexistent/path/libs.versions.toml"), "1.0.0");
        sync_oh_package_version(Path::new("/nonexistent/path/oh-package.json5"), "1.0.0");
    }

    #[test]
    fn missing_key_is_silent() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "[versions]").unwrap();
        writeln!(f, "kotlin = \"1.9.0\"").unwrap();
        f.flush().unwrap();
        let before = std::fs::read_to_string(f.path()).unwrap();

        sync_gradle_version_catalog(f.path(), "2.0.0");

        let after = std::fs::read_to_string(f.path()).unwrap();
        assert_eq!(before, after, "file should be unchanged when key is absent");
    }

    #[test]
    fn sync_gradle_publish_channel_and_dependencies() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "[versions]").unwrap();
        writeln!(f, "commPublishChannelDesc = \"EMPTY\"").unwrap();
        writeln!(f, "commDependencies = \"\"\"").unwrap();
        writeln!(f, "                    com.example:base:1.0.0,").unwrap();
        writeln!(f, "                   \"\"\"").unwrap();
        f.flush().unwrap();

        sync_gradle_publish_channel(f.path(), "beta");
        sync_gradle_dependencies(
            f.path(),
            &[
                "com.example:dep-a:1.0.0".to_string(),
                "com.example:dep-b:2.0.0".to_string(),
            ],
        );

        let updated = std::fs::read_to_string(f.path()).unwrap();
        assert!(updated.contains("commPublishChannelDesc = \"beta\""));
        assert!(updated.contains("com.example:dep-a:1.0.0,"));
        assert!(updated.contains("com.example:dep-b:2.0.0,"));
        assert!(!updated.contains("com.example:base:1.0.0"));
    }

    #[test]
    fn sync_oh_package_name_and_dependencies() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "{{").unwrap();
        writeln!(f, "  \"name\": \"@example/base\",").unwrap();
        writeln!(f, "  \"version\": \"1.0.0\",").unwrap();
        writeln!(f, "  \"dependencies\": {{").unwrap();
        writeln!(f, "    \"libdemo.so\": \"file:./src/main/cpp/types/libdemo\",").unwrap();
        writeln!(f, "    \"@example/old\": \"^1.0.0\"").unwrap();
        writeln!(f, "  }},").unwrap();
        writeln!(f, "  \"main\": \"Index.js\"").unwrap();
        writeln!(f, "}}").unwrap();
        f.flush().unwrap();

        sync_oh_package_name(f.path(), "@example/beta");
        sync_oh_package_dependencies(
            f.path(),
            &[
                ("@example/dep-a".to_string(), "^1.0.0".to_string()),
                ("@example/dep-b".to_string(), "^2.0.0".to_string()),
            ],
        );

        let updated = std::fs::read_to_string(f.path()).unwrap();
        assert!(updated.contains("\"name\": \"@example/beta\""));
        assert!(updated.contains("\"@example/dep-a\": \"^1.0.0\""));
        assert!(updated.contains("\"@example/dep-b\": \"^2.0.0\""));
        assert!(updated.contains("\"libdemo.so\": \"file:./src/main/cpp/types/libdemo\""));
        assert!(!updated.contains("\"@example/old\""));
    }

    #[test]
    fn restore_file_guard_restores_original_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("manifest.json5");
        std::fs::write(&path, b"original").unwrap();
        {
            let _guard = RestoreFile::capture(&path);
            std::fs::write(&path, b"mutated").unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"mutated");
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
}
