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
        let mut selected: Vec<String> = selected_variants.iter().cloned().collect();
        selected.sort();
        selected.dedup();

        // Determine which selected variants actually carry an overlay.
        let overlay_variants: Vec<String> = selected
            .iter()
            .filter(|name| {
                self.variants.get(*name).map_or(false, |v| {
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

        let mut selected: Vec<String> = selected_variants.iter().cloned().collect();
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
}
