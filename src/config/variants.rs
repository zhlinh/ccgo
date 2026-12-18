//! Variant-scoped dependency overlays.
//!
//! A `[variants.<name>]` block overlays the base `[[dependencies]]` list by
//! removing dependencies, adding new ones, and replacing same-named entries
//! with a full `DependencyConfig`. Multiple selected variants are applied in
//! name-sorted order so the effective dependency set is independent of the
//! order in which the user wrote `--variant a,b`.
//!
//! The resulting [`EffectiveDependencies`] is the single source of truth for
//! what every dependency-consuming command should operate on, and its `slug`
//! keys the install/vendor/lockfile isolation.

#![allow(dead_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::Deserialize;

use crate::config::ccgo_toml::{CcgoConfig, DependencyConfig};

/// A single `[variants.<name>]` dependency overlay.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct VariantConfig {
    /// Features appended to the compile-feature request when this variant is
    /// selected. These are validated against `[features]` at parse time.
    #[serde(default)]
    pub features: Vec<String>,

    /// Dependency names to remove from the effective list before applying
    /// this variant's own `dependencies`.
    #[serde(default)]
    pub remove: Vec<String>,

    /// Dependencies to upsert into the effective list: same-named entries are
    /// replaced in place, new names are appended.
    #[serde(default)]
    pub dependencies: Vec<DependencyConfig>,

    /// Per-target publish overrides merged into CCGO.toml when this variant is
    /// selected by `ccgo publish --variant <name>`.
    #[serde(default)]
    pub publish: VariantPublishConfig,
}

/// Variant-scoped publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishConfig {
    /// Android Maven publish overrides (`[variants.X.publish.android]`).
    #[serde(default)]
    pub android: VariantPublishAndroidConfig,

    /// OHOS/OHPM publish overrides (`[variants.X.publish.ohos]`).
    #[serde(default)]
    pub ohos: VariantPublishOhosConfig,

    /// Apple CocoaPods publish overrides (`[variants.X.publish.apple]`).
    #[serde(default)]
    pub apple: VariantPublishAppleConfig,

    /// CCGO package index overrides (`[variants.X.publish.index]`).
    #[serde(default)]
    pub index: VariantPublishIndexConfig,

    /// KMP Maven publish overrides (`[variants.X.publish.kmp]`).
    #[serde(default)]
    pub kmp: VariantPublishKmpConfig,
}

/// Android Maven publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishAndroidConfig {
    /// Maven artifact id (equivalent to `[publish.android.maven].artifact_id`).
    #[serde(default, alias = "artifact_id")]
    pub name_id: Option<String>,

    /// Maven channel suffix (`channel_desc`).
    #[serde(default)]
    pub channel_desc: Option<String>,

    /// Maven dependency coordinates or `{ group, artifact, version }` tables.
    #[serde(default)]
    pub dependencies: Option<toml::Value>,
}

/// OHOS/OHPM publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishOhosConfig {
    /// OHPM package name written into `oh-package.json5`.
    #[serde(default, alias = "package", alias = "ohpm_package")]
    pub name_id: Option<String>,

    /// OHPM dependencies (table map, coordinate strings, or `{ name, version }` tables).
    #[serde(default)]
    pub dependencies: Option<toml::Value>,
}

/// Apple CocoaPods publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishAppleConfig {
    /// CocoaPods static pod name.
    #[serde(default, alias = "pod_name")]
    pub name_id: Option<String>,

    /// CocoaPods shared pod name.
    #[serde(default, alias = "shared_pod_name")]
    pub shared_name_id: Option<String>,
}

/// CCGO package index publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishIndexConfig {
    /// Package name published to the CCGO package index.
    #[serde(default, alias = "package", alias = "index_package")]
    pub name_id: Option<String>,
}

/// KMP Maven publish metadata override.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct VariantPublishKmpConfig {
    /// Maven group id override (`[publish.kmp.maven].group_id`).
    #[serde(default)]
    pub group_id: Option<String>,

    /// Maven artifact id base override (`[publish.kmp.maven].artifact_id`).
    #[serde(default, alias = "artifact_id")]
    pub name_id: Option<String>,

    /// KMP dependencies (coordinate strings or `{ group, artifact, version }` tables).
    #[serde(default)]
    pub dependencies: Option<toml::Value>,
}

impl VariantPublishConfig {
    /// Read base `[publish.*]` metadata from CCGO.toml into the same shape
    /// used by variant overrides.
    pub fn from_raw_publish(publish: Option<&toml::Value>) -> Self {
        let Some(publish) = publish else {
            return Self::default();
        };
        let string_at = |path: &[&str]| -> Option<String> {
            path.iter()
                .try_fold(publish, |value, key| value.get(*key))
                .and_then(toml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty() && *value != "EMPTY")
                .map(str::to_string)
        };
        let value_at = |path: &[&str]| -> Option<toml::Value> {
            path.iter()
                .try_fold(publish, |value, key| value.get(*key))
                .cloned()
        };
        let mut config = Self::default();
        config.android.channel_desc = string_at(&["maven", "channel_desc"])
            .or_else(|| string_at(&["android", "maven", "channel_desc"]))
            .or_else(|| string_at(&["channel_desc"]));
        config.android.name_id = string_at(&["maven", "artifact_id"])
            .or_else(|| string_at(&["android", "maven", "artifact_id"]));
        config.android.dependencies = value_at(&["maven", "dependencies"])
            .or_else(|| value_at(&["android", "maven", "dependencies"]));
        config.ohos.name_id = string_at(&["ohos", "ohpm", "name_id"])
            .or_else(|| string_at(&["ohos", "ohpm", "package"]))
            .or_else(|| string_at(&["ohos", "ohpm", "name"]))
            .or_else(|| string_at(&["ohpm", "package"]));
        config.ohos.dependencies = value_at(&["ohos", "ohpm", "dependencies"])
            .or_else(|| value_at(&["ohos", "dependencies"]));
        config.apple.name_id = string_at(&["apple", "pod_name"]);
        config.apple.shared_name_id = string_at(&["apple", "shared_pod_name"]);
        config.index.name_id = string_at(&["index", "name_id"])
            .or_else(|| string_at(&["index", "package"]))
            .or_else(|| string_at(&["package", "index_package"]));
        config.kmp.group_id = string_at(&["kmp", "maven", "group_id"])
            .or_else(|| string_at(&["kmp", "group_id"]));
        config.kmp.name_id = string_at(&["kmp", "maven", "artifact_id"])
            .or_else(|| string_at(&["kmp", "artifact_id"]));
        config.kmp.dependencies = value_at(&["kmp", "maven", "dependencies"])
            .or_else(|| value_at(&["kmp", "dependencies"]));
        config
    }

    /// Normalize the Android dependency override into Maven coordinates.
    pub fn android_dependency_coordinates(&self) -> Result<Option<Vec<String>>> {
        let Some(value) = self.android.dependencies.as_ref() else {
            return Ok(None);
        };
        parse_android_dependency_coordinates(value).map(Some)
    }

    /// Normalize the OHOS dependency override into `(name, version)` pairs.
    pub fn ohos_dependency_entries(&self) -> Result<Option<Vec<(String, String)>>> {
        let Some(value) = self.ohos.dependencies.as_ref() else {
            return Ok(None);
        };
        parse_ohos_dependency_entries(value).map(Some)
    }

    /// Normalize the KMP dependency override into Maven coordinates.
    pub fn kmp_dependency_coordinates(&self) -> Result<Option<Vec<String>>> {
        let Some(value) = self.kmp.dependencies.as_ref() else {
            return Ok(None);
        };
        parse_android_dependency_coordinates(value).map(Some)
    }

    fn merge_from(&mut self, other: &Self) {
        if other.android.name_id.is_some() {
            self.android.name_id = other.android.name_id.clone();
        }
        if other.android.channel_desc.is_some() {
            self.android.channel_desc = other.android.channel_desc.clone();
        }
        if other.android.dependencies.is_some() {
            self.android.dependencies = other.android.dependencies.clone();
        }
        if other.ohos.name_id.is_some() {
            self.ohos.name_id = other.ohos.name_id.clone();
        }
        if other.ohos.dependencies.is_some() {
            self.ohos.dependencies = other.ohos.dependencies.clone();
        }
        if other.apple.name_id.is_some() {
            self.apple.name_id = other.apple.name_id.clone();
        }
        if other.apple.shared_name_id.is_some() {
            self.apple.shared_name_id = other.apple.shared_name_id.clone();
        }
        if other.index.name_id.is_some() {
            self.index.name_id = other.index.name_id.clone();
        }
        if other.kmp.group_id.is_some() {
            self.kmp.group_id = other.kmp.group_id.clone();
        }
        if other.kmp.name_id.is_some() {
            self.kmp.name_id = other.kmp.name_id.clone();
        }
        if other.kmp.dependencies.is_some() {
            self.kmp.dependencies = other.kmp.dependencies.clone();
        }
    }

    /// Merge this variant's publish overrides into a raw CCGO.toml value.
    pub fn apply_to_toml(&self, raw: &mut toml::Value) {
        if let Some(channel_desc) = &self.android.channel_desc {
            let value = toml::Value::String(channel_desc.clone());
            set_toml_value(raw, &["publish", "channel_desc"], value.clone());
            set_toml_value(raw, &["publish", "maven", "channel_desc"], value.clone());
            set_toml_value(
                raw,
                &["publish", "android", "maven", "channel_desc"],
                value,
            );
        }
        if let Some(name_id) = &self.android.name_id {
            let value = toml::Value::String(name_id.clone());
            set_toml_value(raw, &["publish", "maven", "artifact_id"], value.clone());
            set_toml_value(raw, &["publish", "android", "maven", "artifact_id"], value);
        }
        if let Some(name_id) = &self.apple.name_id {
            set_toml_value(
                raw,
                &["publish", "apple", "pod_name"],
                toml::Value::String(name_id.clone()),
            );
        }
        if let Some(shared_name_id) = &self.apple.shared_name_id {
            set_toml_value(
                raw,
                &["publish", "apple", "shared_pod_name"],
                toml::Value::String(shared_name_id.clone()),
            );
        }
        if let Some(ohpm_package) = &self.ohos.name_id {
            let value = toml::Value::String(ohpm_package.clone());
            set_toml_value(raw, &["publish", "ohos", "ohpm", "name_id"], value.clone());
            set_toml_value(raw, &["publish", "ohos", "ohpm", "package"], value.clone());
            set_toml_value(raw, &["publish", "ohos", "ohpm", "name"], value);
        }
        if let Some(index_package) = &self.index.name_id {
            let value = toml::Value::String(index_package.clone());
            set_toml_value(raw, &["publish", "index", "name_id"], value.clone());
            set_toml_value(raw, &["publish", "index", "package"], value);
        }
        if let Some(group_id) = &self.kmp.group_id {
            let value = toml::Value::String(group_id.clone());
            set_toml_value(raw, &["publish", "kmp", "maven", "group_id"], value.clone());
            set_toml_value(raw, &["publish", "kmp", "group_id"], value);
        }
        if let Some(name_id) = &self.kmp.name_id {
            let value = toml::Value::String(name_id.clone());
            set_toml_value(raw, &["publish", "kmp", "maven", "artifact_id"], value.clone());
            set_toml_value(raw, &["publish", "kmp", "artifact_id"], value);
        }
        if let Some(dependencies) = self.kmp.dependencies.as_ref() {
            set_toml_value(
                raw,
                &["publish", "kmp", "maven", "dependencies"],
                dependencies.clone(),
            );
            set_toml_value(
                raw,
                &["publish", "kmp", "dependencies"],
                dependencies.clone(),
            );
        }
        if let Some(dependencies) = self.android.dependencies.as_ref() {
            set_toml_value(
                raw,
                &["publish", "maven", "dependencies"],
                dependencies.clone(),
            );
            set_toml_value(
                raw,
                &["publish", "android", "maven", "dependencies"],
                dependencies.clone(),
            );
        }
        if let Some(dependencies) = self.ohos.dependencies.as_ref() {
            set_toml_value(
                raw,
                &["publish", "ohos", "ohpm", "dependencies"],
                dependencies.clone(),
            );
        }
    }
}

fn parse_android_dependency_coordinates(value: &toml::Value) -> Result<Vec<String>> {
    let entries = value
        .as_array()
        .context("publish Android dependencies must be an array")?;
    let mut coordinates = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            toml::Value::String(raw) => {
                let coordinate = raw.trim();
                let parts: Vec<_> = coordinate.split(':').collect();
                if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
                    bail!(
                        "Invalid Android dependency coordinate '{coordinate}': \
                         expected group:artifact:version"
                    );
                }
                coordinates.push(coordinate.to_string());
            }
            toml::Value::Table(table) => {
                let field = |name: &str| -> Result<&str> {
                    table
                        .get(name)
                        .and_then(toml::Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .with_context(|| {
                            format!("Android dependency entry requires non-empty '{name}'")
                        })
                };
                let group = field("group")?;
                let artifact = field("artifact")?;
                let version = field("version")?;
                coordinates.push(format!("{group}:{artifact}:{version}"));
            }
            _ => bail!(
                "Android dependency entries must be coordinate strings or \
                 {{ group, artifact, version }} tables"
            ),
        }
    }
    Ok(coordinates)
}

fn parse_ohos_dependency_entries(value: &toml::Value) -> Result<Vec<(String, String)>> {
    let mut entries = Vec::new();
    match value {
        toml::Value::Table(table) => {
            for (name, version) in table {
                let version = version
                    .as_str()
                    .with_context(|| format!("OHOS dependency '{name}' version must be a string"))?;
                entries.push((name.clone(), version.to_string()));
            }
        }
        toml::Value::Array(array) => {
            for entry in array {
                match entry {
                    toml::Value::String(raw) => {
                        let (name, version) = raw.rsplit_once(':').with_context(|| {
                            format!("Invalid OHOS dependency '{raw}': expected package:version")
                        })?;
                        let name = name.trim();
                        let version = version.trim();
                        if name.is_empty() || version.is_empty() {
                            bail!(
                                "Invalid OHOS dependency '{raw}': expected package:version"
                            );
                        }
                        entries.push((name.to_string(), version.to_string()));
                    }
                    toml::Value::Table(table) => {
                        let name = table
                            .get("name")
                            .or_else(|| table.get("package"))
                            .and_then(toml::Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .context("OHOS dependency entry requires non-empty 'name'")?;
                        let version = table
                            .get("version")
                            .and_then(toml::Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .context("OHOS dependency entry requires non-empty 'version'")?;
                        entries.push((name.to_string(), version.to_string()));
                    }
                    _ => bail!(
                        "OHOS dependency entries must be package:version strings \
                         or {{ name, version }} tables"
                    ),
                }
            }
        }
        _ => bail!("publish OHOS dependencies must be a table map or an array"),
    }
    Ok(entries)
}

fn set_toml_value(root: &mut toml::Value, path: &[&str], value: toml::Value) {
    if !root.is_table() {
        *root = toml::Value::Table(toml::map::Map::new());
    }
    let mut table = root.as_table_mut().expect("root is a table");
    for key in &path[..path.len() - 1] {
        let entry = table
            .entry((*key).to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
        if !entry.is_table() {
            *entry = toml::Value::Table(toml::map::Map::new());
        }
        table = entry.as_table_mut().expect("entry is a table");
    }
    if let Some(last) = path.last() {
        table.insert((*last).to_string(), value);
    }
}

/// The effective dependency set for a given `--variant` selection.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveDependencies {
    /// Selected variants that actually carry a dependency overlay (non-empty
    /// `remove` or `dependencies`), sorted and deduplicated. Empty means the
    /// base dependency set.
    pub overlay_variants: Vec<String>,

    /// The resolved dependency list.
    pub deps: Vec<DependencyConfig>,
}

impl EffectiveDependencies {
    /// A stable, filesystem-safe isolation key. Empty when there is no overlay.
    pub fn slug(&self) -> String {
        if self.overlay_variants.is_empty() {
            String::new()
        } else {
            self.overlay_variants.join("+")
        }
    }

    /// Root directory for installed dependencies: `.ccgo/deps` (base) or
    /// `.ccgo/variant-deps/<slug>` (overlay). Callers append `<dep-name>`.
    pub fn deps_dir(&self, project_root: &Path) -> PathBuf {
        let slug = self.slug();
        if slug.is_empty() {
            project_root.join(".ccgo").join("deps")
        } else {
            project_root.join(".ccgo").join("variant-deps").join(slug)
        }
    }

    /// Root directory for vendored dependencies: `vendor_dir` (base) or
    /// `vendor_dir/.variants/<slug>` (overlay). Callers append `<dep-name>`.
    pub fn vendor_root(&self, vendor_dir: &Path) -> PathBuf {
        let slug = self.slug();
        if slug.is_empty() {
            vendor_dir.to_path_buf()
        } else {
            vendor_dir.join(".variants").join(slug)
        }
    }
}

impl CcgoConfig {
    /// Validate all `[variants.*]` blocks: names, dependency fields, duplicate
    /// names within a variant, and referenced feature names. Runs at parse time.
    pub fn validate_variants(&self) -> Result<()> {
        for (name, variant) in &self.variants {
            validate_variant_name(name)?;

            let mut seen: HashSet<&str> = HashSet::new();
            for dep in &variant.dependencies {
                if !seen.insert(dep.name.as_str()) {
                    bail!(
                        "Duplicate dependency name '{}' in [variants.{}].dependencies",
                        dep.name,
                        name
                    );
                }
                if !dep.workspace {
                    dep.validate().with_context(|| {
                        format!("Invalid dependency '{}' in [variants.{}]", dep.name, name)
                    })?;
                }
            }

            for feature in &variant.features {
                if !self.features.has_feature(feature) {
                    bail!(
                        "Variant '{}' references unknown feature '{}'. Available features: {:?}",
                        name,
                        feature,
                        self.features.feature_names()
                    );
                }
            }
        }
        Ok(())
    }

    /// Resolve the effective dependency set for the given `--variant` selection.
    ///
    /// Selected names are deduplicated and sorted; variants without a config
    /// block (or without any dependency overlay) are skipped. The base
    /// `self.dependencies` list is cloned, then each selected variant applies
    /// `remove` followed by `dependencies` upsert in order.
    pub fn effective_dependencies(&self, selected_variants: &[String]) -> Result<EffectiveDependencies> {
        let mut selected: Vec<String> = selected_variants.to_vec();
        selected.sort();
        selected.dedup();

        // Determine which selected variants actually carry an overlay.
        let overlay_variants: Vec<String> = selected
            .iter()
            .filter(|name| {
                self.variants.get(*name).is_some_and(|v| {
                    !v.remove.is_empty() || !v.dependencies.is_empty()
                })
            })
            .cloned()
            .collect();

        let mut deps: Vec<DependencyConfig> = self.dependencies.clone();

        if !overlay_variants.is_empty() {
            // The overlay upsert logic is keyed by name, so the base list must
            // already be name-unique or removals/replacements become ambiguous.
            ensure_unique_names(&deps, "base dependencies")?;

            for name in &overlay_variants {
                let variant = self.variants.get(name).expect("overlay variant must exist");
                apply_variant(&mut deps, name, variant)?;
            }
        }

        Ok(EffectiveDependencies {
            overlay_variants,
            deps,
        })
    }

    /// Merge requested compile features with the features declared by the
    /// selected variants, keeping requested order first, then variant features
    /// in sorted variant order (deduplicated).
    pub fn feature_requests_with_variants(
        &self,
        selected_variants: &[String],
        requested: &[String],
    ) -> Vec<String> {
        let mut result: Vec<String> = requested.to_vec();

        let mut selected: Vec<String> = selected_variants.to_vec();
        selected.sort();
        selected.dedup();

        for name in &selected {
            if let Some(variant) = self.variants.get(name) {
                for feature in &variant.features {
                    if !result.contains(feature) {
                        result.push(feature.clone());
                    }
                }
            }
        }

        result
    }

    /// Merge `[variants.<name>.publish]` overrides for the selected variants.
    ///
    /// Variants are deduplicated and applied in sorted name order; later
    /// variants override earlier ones field by field. Unknown variants and
    /// variants without a `publish` block contribute nothing.
    pub fn effective_publish_config(
        &self,
        selected_variants: &[String],
    ) -> Result<VariantPublishConfig> {
        let mut selected: Vec<String> = selected_variants.to_vec();
        selected.sort();
        selected.dedup();
        let mut merged = VariantPublishConfig::from_raw_publish(self.publish.as_ref());
        for name in &selected {
            if let Some(variant) = self.variants.get(name) {
                merged.merge_from(&variant.publish);
            }
        }
        Ok(merged)
    }
}

/// Validate a variant name against `[A-Za-z0-9_-]+`.
fn validate_variant_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("Variant name cannot be empty");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        bail!(
            "Invalid variant name '{}': must contain only [A-Za-z0-9_-]",
            name
        );
    }
    Ok(())
}

/// Apply a single variant's overlay to `deps` in place.
fn apply_variant(
    deps: &mut Vec<DependencyConfig>,
    variant_name: &str,
    variant: &VariantConfig,
) -> Result<()> {
    for name in &variant.remove {
        let pos = deps.iter().position(|d| d.name == *name);
        match pos {
            Some(i) => {
                deps.remove(i);
            }
            None => {
                bail!(
                    "Variant '{}' removes dependency '{}' which is not present in the effective \
                     dependency list",
                    variant_name,
                    name
                );
            }
        }
    }

    for vdep in &variant.dependencies {
        match deps.iter().position(|d| d.name == vdep.name) {
            Some(i) => deps[i] = vdep.clone(),
            None => deps.push(vdep.clone()),
        }
    }

    Ok(())
}

/// Return an error if `deps` contains two entries with the same name.
fn ensure_unique_names(deps: &[DependencyConfig], context: &str) -> Result<()> {
    let mut seen: HashSet<&str> = HashSet::new();
    for dep in deps {
        if !seen.insert(dep.name.as_str()) {
            bail!(
                "Duplicate dependency name '{}' in {}",
                dep.name,
                context
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn config(toml: &str) -> CcgoConfig {
        CcgoConfig::parse(toml).unwrap()
    }

    fn names(eff: &EffectiveDependencies) -> Vec<&str> {
        eff.deps.iter().map(|d| d.name.as_str()).collect()
    }

    #[test]
    fn overlay_removes_replaces_and_adds() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[[dependencies]]
name = "a"
version = "1.0.0"

[[dependencies]]
name = "b"
version = "1.0.0"

[[dependencies]]
name = "c"
version = "1.0.0"

[variants.oversea]
remove = ["b"]

[[variants.oversea.dependencies]]
name = "a"
version = "2.0.0"
git = "https://example.com/a.git"

[[variants.oversea.dependencies]]
name = "d"
version = "1.0.0"
"#,
        );
        let eff = cfg.effective_dependencies(&["oversea".to_string()]).unwrap();
        assert_eq!(names(&eff), vec!["a", "c", "d"]);
        assert_eq!(eff.deps[0].version, "2.0.0");
        assert_eq!(eff.deps[0].git.as_deref(), Some("https://example.com/a.git"));
        assert_eq!(eff.overlay_variants, vec!["oversea".to_string()]);
        assert_eq!(eff.slug(), "oversea");
    }

    #[test]
    fn overlay_order_is_independent() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[[dependencies]]
name = "x"
version = "1.0.0"

[[variants.a.dependencies]]
name = "x"
version = "2.0.0"

[[variants.b.dependencies]]
name = "x"
version = "3.0.0"
"#,
        );
        let e1 = cfg
            .effective_dependencies(&["b".to_string(), "a".to_string()])
            .unwrap();
        let e2 = cfg
            .effective_dependencies(&["a".to_string(), "b".to_string()])
            .unwrap();
        assert_eq!(e1, e2);
        assert_eq!(e1.slug(), "a+b");
        assert_eq!(e1.overlay_variants, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(e1.deps[0].version, "3.0.0");
    }

    #[test]
    fn unknown_variant_returns_base() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[[dependencies]]
name = "x"
version = "1.0.0"
"#,
        );
        let eff = cfg.effective_dependencies(&["flavor".to_string()]).unwrap();
        assert!(eff.overlay_variants.is_empty());
        assert_eq!(names(&eff), vec!["x"]);
        assert_eq!(eff.slug(), "");
        assert_eq!(eff.deps_dir(Path::new("/proj")), Path::new("/proj/.ccgo/deps"));
        assert_eq!(eff.vendor_root(Path::new("/proj/vendor")), Path::new("/proj/vendor"));
    }

    #[test]
    fn variant_paths_are_isolated() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[[dependencies]]
name = "x"
version = "1.0.0"

[[variants.a.dependencies]]
name = "y"
version = "1.0.0"

[[variants.b.dependencies]]
name = "z"
version = "1.0.0"
"#,
        );
        let eff = cfg
            .effective_dependencies(&["b".to_string(), "a".to_string()])
            .unwrap();
        assert_eq!(eff.slug(), "a+b");
        assert_eq!(
            eff.deps_dir(Path::new("/proj")),
            Path::new("/proj/.ccgo/variant-deps/a+b")
        );
        assert_eq!(
            eff.vendor_root(Path::new("/proj/vendor")),
            Path::new("/proj/vendor/.variants/a+b")
        );
    }

    #[test]
    fn missing_remove_target_errors_with_variant_and_dep() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[[dependencies]]
name = "x"
version = "1.0.0"

[variants.oversea]
remove = ["nope"]
"#,
        );
        let err = cfg
            .effective_dependencies(&["oversea".to_string()])
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("oversea"), "got: {msg}");
        assert!(msg.contains("nope"), "got: {msg}");
    }

    #[test]
    fn duplicate_dep_name_in_variant_errors() {
        let toml = r#"
[package]
name = "probe"
version = "1.0.0"

[[variants.oversea.dependencies]]
name = "x"
version = "1.0.0"

[[variants.oversea.dependencies]]
name = "x"
version = "2.0.0"
"#;
        let err = CcgoConfig::parse(toml).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("oversea"), "got: {msg}");
        assert!(msg.contains("x"), "got: {msg}");
    }

    #[test]
    fn invalid_variant_names_error() {
        for name in ["a/b", ".x"] {
            let toml = format!(
                r#"
[package]
name = "probe"
version = "1.0.0"

[variants."{name}"]
"#
            );
            let result = CcgoConfig::parse(&toml);
            assert!(result.is_err(), "variant name {name:?} should be rejected");
        }
        // Empty name is rejected by the validator directly.
        assert!(validate_variant_name("").is_err());
        assert!(validate_variant_name("a-b_c9").is_ok());
        assert!(validate_variant_name("oversea").is_ok());
    }

    #[test]
    fn unknown_variant_feature_errors() {
        let toml = r#"
[package]
name = "probe"
version = "1.0.0"

[variants.oversea]
features = ["missing-feature"]
"#;
        let err = CcgoConfig::parse(toml).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("missing-feature"), "got: {msg}");
    }

    #[test]
    fn defined_variant_feature_is_allowed() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[features]
oversea = []

[variants.oversea]
features = ["oversea"]
"#,
        );
        assert!(cfg.variants.contains_key("oversea"));
    }

    #[test]
    fn feature_requests_merge_variant_features() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[features]
cli = []
oversea-feature = []

[variants.oversea]
features = ["oversea-feature"]
"#,
        );
        let req =
            cfg.feature_requests_with_variants(&["oversea".to_string()], &["cli".to_string()]);
        assert_eq!(req, vec!["cli", "oversea-feature"]);
    }

    #[test]
    fn overlay_applies_over_merged_base_dependencies() {
        // Base `config.dependencies` already holds merged simplified deps
        // (the `[deps]` table); the overlay operates on that merged list.
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[deps]
fmt = "^10.0"

[variants.oversea]
remove = ["fmt"]
"#,
        );
        assert_eq!(cfg.dependencies.len(), 1);
        assert_eq!(cfg.dependencies[0].name, "fmt");
        let eff = cfg.effective_dependencies(&["oversea".to_string()]).unwrap();
        assert!(names(&eff).is_empty());
        assert_eq!(eff.overlay_variants, vec!["oversea".to_string()]);
    }

    #[test]
    fn publish_overrides_parse_and_merge_in_sorted_variant_order() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[variants.a.publish.android]
channel_desc = "A"
name_id = "probe-a"
dependencies = ["org.example:a:1.0.0"]

[variants.a.publish.ohos]
name_id = "@example/probe-a"
dependencies = { "@example/a" = "^1.0.0" }

[variants.a.publish.apple]
name_id = "ProbeA"
shared_name_id = "ProbeAShared"

[variants.a.publish.index]
name_id = "probe-a"

[variants.a.publish.kmp]
group_id = "com.example.kmp"
name_id = "probe-kmp-a"
dependencies = ["org.example:kmp-a:1.0.0"]

[variants.b.publish.android]
name_id = "probe-b"

[variants.b.publish.apple]
name_id = "ProbeB"

[variants.b.publish.kmp]
name_id = "probe-kmp-b"
"#,
        );
        let eff = cfg
            .effective_publish_config(&["b".to_string(), "a".to_string()])
            .unwrap();
        assert_eq!(eff.android.channel_desc.as_deref(), Some("A"));
        assert_eq!(eff.android.name_id.as_deref(), Some("probe-b"));
        assert_eq!(eff.ohos.name_id.as_deref(), Some("@example/probe-a"));
        assert_eq!(eff.apple.name_id.as_deref(), Some("ProbeB"));
        assert_eq!(eff.apple.shared_name_id.as_deref(), Some("ProbeAShared"));
        assert_eq!(eff.index.name_id.as_deref(), Some("probe-a"));
        assert_eq!(eff.kmp.group_id.as_deref(), Some("com.example.kmp"));
        assert_eq!(eff.kmp.name_id.as_deref(), Some("probe-kmp-b"));
        assert_eq!(
            eff.kmp_dependency_coordinates().unwrap().unwrap(),
            vec!["org.example:kmp-a:1.0.0"]
        );
        assert_eq!(
            eff.android_dependency_coordinates().unwrap().unwrap(),
            vec!["org.example:a:1.0.0"]
        );
        assert_eq!(
            eff.ohos_dependency_entries().unwrap().unwrap(),
            vec![("@example/a".to_string(), "^1.0.0".to_string())]
        );
    }

    #[test]
    fn publish_override_applies_to_raw_publish_sections() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[publish.android.maven]
group_id = "com.example"
channel_desc = ""

[variants.global.publish.android]
channel_desc = "global"
name_id = "probe-global"
dependencies = ["com.example:vpncomm-global:1.0.0"]

[variants.global.publish.ohos]
name_id = "@example/probe-global"
dependencies = ["@example/vpncomm-global:^1.0.0"]

[variants.global.publish.apple]
name_id = "ProbeGlobal"
shared_name_id = "ProbeGlobalShared"

[variants.global.publish.kmp]
group_id = "com.example.global"
name_id = "probe-kmp-global"
dependencies = ["com.example:kmp-global:1.0.0"]
"#,
        );
        let mut raw: toml::Value = toml::from_str(
            r#"
[package]
name = "probe"
version = "1.0.0"

[publish.android.maven]
group_id = "com.example"
channel_desc = ""
dependencies = ["com.example:vpncomm:1.0.0"]

[publish.apple]
pod_name = "Probe"
shared_pod_name = "ProbeShared"
"#,
        )
        .unwrap();
        let effective = cfg
            .effective_publish_config(&["global".to_string()])
            .unwrap();
        assert_eq!(
            effective.ohos.name_id.as_deref(),
            Some("@example/probe-global")
        );
        effective.apply_to_toml(&mut raw);
        assert_eq!(
            raw["publish"]["android"]["maven"]["channel_desc"].as_str(),
            Some("global")
        );
        assert_eq!(
            raw["publish"]["android"]["maven"]["artifact_id"].as_str(),
            Some("probe-global")
        );
        assert_eq!(
            raw["publish"]["android"]["maven"]["dependencies"][0].as_str(),
            Some("com.example:vpncomm-global:1.0.0")
        );
        assert_eq!(
            raw["publish"]["apple"]["pod_name"].as_str(),
            Some("ProbeGlobal")
        );
        assert_eq!(
            raw["publish"]["apple"]["shared_pod_name"].as_str(),
            Some("ProbeGlobalShared")
        );
        assert_eq!(
            raw["publish"]["ohos"]["ohpm"]["dependencies"][0].as_str(),
            Some("@example/vpncomm-global:^1.0.0")
        );
        assert_eq!(
            raw["publish"]["kmp"]["maven"]["group_id"].as_str(),
            Some("com.example.global")
        );
        assert_eq!(
            raw["publish"]["kmp"]["maven"]["artifact_id"].as_str(),
            Some("probe-kmp-global")
        );
        assert_eq!(
            raw["publish"]["kmp"]["maven"]["dependencies"][0].as_str(),
            Some("com.example:kmp-global:1.0.0")
        );
    }

    #[test]
    fn effective_publish_config_starts_from_base_publish_tables() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[publish.android.maven]
artifact_id = "probe"
channel_desc = "beta"
dependencies = ["com.example:base:1.0.0"]

[publish.ohos.ohpm]
package = "@example/probe"
dependencies = [{ name = "@example/base", version = "^1.0.0" }]

[publish.kmp.maven]
group_id = "com.example.kmp"
artifact_id = "probe-kmp"
dependencies = [{ group = "com.example", artifact = "kmp-base", version = "1.0.0" }]

[variants.global.publish.android]
channel_desc = "global"

[variants.global.publish.ohos]
name_id = "@example/probe-global"
dependencies = ["@example/global:^2.0.0"]
"#,
        );
        let effective = cfg
            .effective_publish_config(&["global".to_string()])
            .unwrap();
        assert_eq!(effective.android.name_id.as_deref(), Some("probe"));
        assert_eq!(effective.android.channel_desc.as_deref(), Some("global"));
        assert_eq!(effective.ohos.name_id.as_deref(), Some("@example/probe-global"));
        assert_eq!(effective.kmp.group_id.as_deref(), Some("com.example.kmp"));
        assert_eq!(effective.kmp.name_id.as_deref(), Some("probe-kmp"));
        assert_eq!(
            effective.kmp_dependency_coordinates().unwrap().unwrap(),
            vec!["com.example:kmp-base:1.0.0"]
        );
        assert_eq!(
            effective.android_dependency_coordinates().unwrap().unwrap(),
            vec!["com.example:base:1.0.0"]
        );
        assert_eq!(
            effective.ohos_dependency_entries().unwrap().unwrap(),
            vec![("@example/global".to_string(), "^2.0.0".to_string())]
        );
    }

    #[test]
    fn publish_dependency_overrides_accept_table_entries() {
        let cfg = config(
            r#"
[package]
name = "probe"
version = "1.0.0"

[variants.global.publish.android]
dependencies = [
  { group = "com.example", artifact = "vpncomm-global", version = "1.0.0" },
]

[variants.global.publish.ohos]
dependencies = [
  { name = "@example/vpncomm-global", version = "^1.0.0" },
]

[variants.global.publish.kmp]
dependencies = [
  { group = "com.example", artifact = "kmp-global", version = "1.0.0" },
]
"#,
        );
        let eff = cfg
            .effective_publish_config(&["global".to_string()])
            .unwrap();
        assert_eq!(
            eff.android_dependency_coordinates().unwrap().unwrap(),
            vec!["com.example:vpncomm-global:1.0.0"]
        );
        assert_eq!(
            eff.ohos_dependency_entries().unwrap().unwrap(),
            vec![(
                "@example/vpncomm-global".to_string(),
                "^1.0.0".to_string()
            )]
        );
        assert_eq!(
            eff.kmp_dependency_coordinates().unwrap().unwrap(),
            vec!["com.example:kmp-global:1.0.0"]
        );
    }
}
