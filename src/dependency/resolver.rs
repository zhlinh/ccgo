//! Dependency resolver for transitive dependency resolution
//!
//! This module provides functionality to resolve transitive dependencies
//! by recursively reading CCGO.toml files from dependencies.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::{CcgoConfig, DependencyConfig};
use crate::dependency::graph::{DependencyGraph, DependencyNode};
use crate::dependency::version_resolver::{ConflictStrategy, VersionRequirement, VersionResolver};

/// Maximum recursion depth to prevent infinite loops
const MAX_DEPTH: usize = 50;

/// Dependency resolver for resolving transitive dependencies
pub struct DependencyResolver {
    /// The dependency graph being built
    graph: DependencyGraph,

    /// Cache of already processed dependencies (name -> version)
    visited: HashMap<String, String>,

    /// Project root directory
    project_root: PathBuf,

    /// Global CCGO cache directory
    ccgo_home: PathBuf,

    /// Version conflict resolver
    version_resolver: VersionResolver,
    lockfile: Option<crate::lockfile::Lockfile>,

    /// Root directory where installed dependencies live (variant-scoped).
    deps_dir: PathBuf,

    /// Selected variant overlay (empty = base dependency set).
    overlay_variants: Vec<String>,
}

impl DependencyResolver {
    /// Create a new dependency resolver
    pub fn new(project_root: PathBuf, ccgo_home: PathBuf) -> Self {
        let deps_dir = project_root.join(".ccgo").join("deps");
        Self {
            graph: DependencyGraph::new(),
            visited: HashMap::new(),
            project_root,
            ccgo_home,
            version_resolver: VersionResolver::new(),
            lockfile: None,
            deps_dir,
            overlay_variants: Vec::new(),
        }
    }

    /// Create a new dependency resolver with a specific conflict strategy
    pub fn with_strategy(
        project_root: PathBuf,
        ccgo_home: PathBuf,
        strategy: ConflictStrategy,
    ) -> Self {
        let deps_dir = project_root.join(".ccgo").join("deps");
        Self {
            graph: DependencyGraph::new(),
            visited: HashMap::new(),
            project_root,
            ccgo_home,
            version_resolver: VersionResolver::with_strategy(strategy),
            lockfile: None,
            deps_dir,
            overlay_variants: Vec::new(),
        }
    }

    /// Set the conflict resolution strategy
    pub fn set_strategy(&mut self, strategy: ConflictStrategy) {
        self.version_resolver.set_strategy(strategy);
    }

    /// Set the variant-scoped install context used to locate installed trees.
    pub fn set_install_context(&mut self, deps_dir: PathBuf, overlay_variants: Vec<String>) {
        self.deps_dir = deps_dir;
        self.overlay_variants = overlay_variants;
    }

    /// Resolve all transitive dependencies starting from the given dependencies
    pub fn resolve(&mut self, dependencies: &[DependencyConfig]) -> Result<DependencyGraph> {
        let _home_guard = crate::registry::cache_access::home_lock(&self.ccgo_home, false)?;
        self.lockfile = crate::lockfile::Lockfile::load(&self.project_root)?;
        println!("\n📊 Resolving dependency graph...");
        println!("   Strategy: {}", self.version_resolver.strategy_name());

        // Mark root dependencies
        for dep in dependencies {
            self.graph.add_root(dep.name.clone());
        }

        // Resolve each root dependency
        for dep in dependencies {
            self.resolve_dependency(dep, 0)?;
        }

        // Check for cycles
        if let Some(cycle) = self.graph.detect_cycles() {
            anyhow::bail!(
                "Circular dependency detected: {} -> {}",
                cycle.join(" -> "),
                cycle[0]
            );
        }

        // Check for version conflicts
        if self.version_resolver.has_conflicts() {
            self.version_resolver.print_conflicts();

            // In strict mode, fail on conflicts
            if self.version_resolver.is_strict() {
                anyhow::bail!(
                    "Version conflicts detected (strict mode enabled). \
                     Use --conflict-strategy=first|highest|lowest to resolve automatically."
                );
            }

            // Try to resolve using current strategy
            match self.version_resolver.resolve_all() {
                Ok(resolved) => {
                    println!(
                        "\n   ✓ Resolved {} version conflicts using '{}' strategy",
                        resolved.len(),
                        self.version_resolver.strategy_name()
                    );
                    for (pkg, version) in &resolved {
                        println!("      {} → {}", pkg, version);
                    }
                }
                Err(e) => {
                    eprintln!("\n   ⚠️  Failed to resolve some conflicts: {}", e);
                }
            }
        }

        println!("   ✓ Dependency graph resolved");

        Ok(self.graph.clone())
    }

    /// Resolve a single dependency and its transitive dependencies
    fn resolve_dependency(&mut self, dep: &DependencyConfig, depth: usize) -> Result<()> {
        // Check depth limit
        if depth >= MAX_DEPTH {
            anyhow::bail!(
                "Maximum dependency depth ({}) exceeded for '{}'",
                MAX_DEPTH,
                dep.name
            );
        }

        // Check if already processed
        if self.handle_visited_dependency(dep) {
            return Ok(());
        }

        // Record requirement for version conflict resolution
        if !dep.version.is_empty() {
            let _ = self.version_resolver.add_requirement(
                dep.name.clone(),
                "root".to_string(),
                dep.version.clone(),
            );
        }

        // Mark as visited with current version
        self.visited.insert(dep.name.clone(), dep.version.clone());

        // Find and process the dependency's CCGO.toml
        self.process_dependency_config(dep, depth)
    }

    /// Handle a dependency that has already been visited
    fn handle_visited_dependency(&mut self, dep: &DependencyConfig) -> bool {
        if let Some(existing_version) = self.visited.get(&dep.name) {
            self.check_version_compatibility(dep, existing_version);
            return true;
        }
        false
    }

    /// Check version compatibility for already-visited dependencies
    fn check_version_compatibility(&self, dep: &DependencyConfig, existing_version: &str) {
        if existing_version.is_empty() || dep.version.is_empty() || existing_version == dep.version
        {
            return;
        }

        // Try to parse versions and check compatibility
        let existing_req = VersionRequirement::parse(existing_version);
        let new_req = VersionRequirement::parse(&dep.version);

        if let (Ok(existing), Ok(new)) = (existing_req, new_req) {
            if !existing.is_compatible_with(&new) {
                eprintln!(
                    "   ⚠️  Version conflict for '{}': have {}, need {}",
                    dep.name, existing_version, dep.version
                );
            }
        }
    }

    /// Process a dependency's configuration and its transitive dependencies
    fn process_dependency_config(&mut self, dep: &DependencyConfig, depth: usize) -> Result<()> {
        // Find the dependency's CCGO.toml
        let dep_path = self.locate_dependency(dep)?;

        // Read the dependency's CCGO.toml
        let dep_config_path = dep_path.join("CCGO.toml");
        if !dep_config_path.exists() {
            // No CCGO.toml means no transitive dependencies
            self.add_node_to_graph(dep, vec![], depth);
            return Ok(());
        }

        let dep_config = CcgoConfig::load_from(&dep_config_path)
            .with_context(|| format!("Failed to load CCGO.toml for '{}'", dep.name))?;

        // Resolve relative paths and process transitive dependencies
        self.process_transitive_deps(dep, &dep_path, &dep_config, depth)
    }

    /// Process transitive dependencies after resolving relative paths
    fn process_transitive_deps(
        &mut self,
        dep: &DependencyConfig,
        dep_path: &Path,
        dep_config: &CcgoConfig,
        depth: usize,
    ) -> Result<()> {
        let mut transitive_deps = dep_config.dependencies.clone();

        // Resolve relative paths in transitive dependencies
        for trans_dep in &mut transitive_deps {
            if let Some(ref path) = trans_dep.path {
                if !Path::new(path).is_absolute() {
                    let resolved_path = dep_path.join(path);
                    trans_dep.path = Some(resolved_path.to_string_lossy().to_string());
                }
            }
        }

        // Collect dependency names for the node
        let dep_names: Vec<String> = transitive_deps.iter().map(|d| d.name.clone()).collect();

        // Add this node to the graph
        self.add_node_to_graph(dep, dep_names.clone(), depth);

        // Recursively resolve transitive dependencies
        for trans_dep in &transitive_deps {
            // Add edge to graph: trans_dep -> dep (dependency must come before dependent)
            self.graph.add_edge(&trans_dep.name, &dep.name);

            // Resolve the transitive dependency
            self.resolve_dependency(trans_dep, depth + 1)?;
        }

        Ok(())
    }

    /// Locate the dependency's directory
    fn locate_dependency(&self, dep: &DependencyConfig) -> Result<PathBuf> {
        if let Some(ref path) = dep.path {
            // Path dependency
            let dep_path = if Path::new(path).is_absolute() {
                PathBuf::from(path)
            } else {
                self.project_root.join(path)
            };

            if !dep_path.exists() {
                anyhow::bail!(
                    "Path dependency '{}' not found at: {}",
                    dep.name,
                    dep_path.display()
                );
            }

            Ok(dep_path)
        } else if let Some(ref git_url) = dep.git {
            let spec = crate::registry::git_cache::GitCacheSpec {
                name: &dep.name,
                url: git_url,
                branch: dep.branch.as_deref(),
                revision: None,
            };
            if let Some(path) = crate::registry::git_cache::installed_path(
                &self.project_root,
                &spec,
                &dep.version,
                self.lockfile.as_ref(),
                &self.deps_dir,
                &self.overlay_variants,
            )? {
                return Ok(path);
            }
            if let Some(path) = crate::registry::git_cache::cached_path(&self.ccgo_home, &spec)? {
                return Ok(path);
            }

            anyhow::bail!(
                "Git dependency '{}' not found in cache. Run 'ccgo fetch' first.",
                dep.name
            );
        } else if dep.zip.is_some() {
            // Zip deps are installed to the variant-scoped deps dir by ccgo fetch
            // Return the expected install path as the resolved location
            Ok(self.deps_dir.join(&dep.name))
        } else if !dep.version.is_empty() {
            // "name + version only" — resolve from the packages cache populated
            // by `ccgo install` in the source project.
            let local_cache = self
                .ccgo_home
                .join("packages")
                .join(dep.name.to_lowercase())
                .join(&dep.version);
            if local_cache.exists() {
                Ok(local_cache)
            } else {
                anyhow::bail!(
                    "Dependency '{}' version {} not found in local cache ({}).\n\
                     Hint: in the source project run `ccgo install`\n\
                     to populate the cache, or add a git/path/zip source.",
                    dep.name,
                    dep.version,
                    local_cache.display()
                );
            }
        } else {
            anyhow::bail!(
                "Dependency '{}' has no valid source (git, path, zip, or version)",
                dep.name
            );
        }
    }

    /// Add a node to the dependency graph
    fn add_node_to_graph(
        &mut self,
        dep: &DependencyConfig,
        dependencies: Vec<String>,
        depth: usize,
    ) {
        let source = self.build_source_string(dep);

        let node = DependencyNode {
            name: dep.name.clone(),
            version: dep.version.clone(),
            source,
            dependencies,
            depth,
            config: dep.clone(),
        };

        self.graph.add_node(node);
    }

    /// Build source string from dependency config
    fn build_source_string(&self, dep: &DependencyConfig) -> String {
        if let Some(ref git) = dep.git {
            format!("git+{}", git)
        } else if let Some(ref path) = dep.path {
            format!("path+{}", path)
        } else if let Some(ref zip) = dep.zip {
            format!("zip+{}", zip)
        } else {
            format!("registry+{}@{}", dep.name, dep.version)
        }
    }

    /// Get the resolved dependency graph
    pub fn graph(&self) -> &DependencyGraph {
        &self.graph
    }

    /// Get the version resolver for conflict analysis
    pub fn version_resolver(&self) -> &VersionResolver {
        &self.version_resolver
    }

    /// Check if there are any version conflicts
    pub fn has_version_conflicts(&self) -> bool {
        self.version_resolver.has_conflicts()
    }
}

/// Resolve dependencies and return the dependency graph
pub fn resolve_dependencies(
    dependencies: &[DependencyConfig],
    project_root: &Path,
    ccgo_home: &Path,
) -> Result<DependencyGraph> {
    resolve_dependencies_with_strategy(
        dependencies,
        project_root,
        ccgo_home,
        ConflictStrategy::default(),
        &project_root.join(".ccgo").join("deps"),
        &[],
    )
}

/// Resolve dependencies with a specific conflict strategy
pub fn resolve_dependencies_with_strategy(
    dependencies: &[DependencyConfig],
    project_root: &Path,
    ccgo_home: &Path,
    strategy: ConflictStrategy,
    deps_dir: &Path,
    overlay_variants: &[String],
) -> Result<DependencyGraph> {
    let mut resolver = DependencyResolver::with_strategy(
        project_root.to_path_buf(),
        ccgo_home.to_path_buf(),
        strategy,
    );
    resolver.set_install_context(deps_dir.to_path_buf(), overlay_variants.to_vec());
    resolver.resolve(dependencies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_test_dependency(name: &str, _deps: Vec<&str>) -> DependencyConfig {
        DependencyConfig {
            name: name.to_string(),
            version: "1.0.0".to_string(),
            path: Some(format!("./{}", name)),
            default_features: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn test_simple_resolution() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create dependency directories with CCGO.toml
        let dep_a_dir = project_root.join("dep_a");
        fs::create_dir_all(&dep_a_dir).unwrap();
        fs::write(
            dep_a_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_a"
version = "1.0.0"
"#,
        )
        .unwrap();

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![create_test_dependency("dep_a", vec![])];

        let result = resolver.resolve(&deps);
        assert!(result.is_ok());

        let graph = result.unwrap();
        assert_eq!(graph.nodes().len(), 1);
        assert!(graph.get_node("dep_a").is_some());
    }

    #[test]
    fn test_max_depth_exceeded() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();
        let ccgo_home = temp_dir.path().join(".ccgo");

        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let dep = create_test_dependency("test", vec![]);

        // Try to resolve at max depth + 1
        let result = resolver.resolve_dependency(&dep, MAX_DEPTH);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Maximum dependency depth"));
    }

    #[test]
    fn test_transitive_dependencies() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create a dependency chain: A -> B -> C
        // Create dep_c (no dependencies)
        let dep_c_dir = project_root.join("dep_c");
        fs::create_dir_all(&dep_c_dir).unwrap();
        fs::write(
            dep_c_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_c"
version = "1.0.0"
"#,
        )
        .unwrap();

        // Create dep_b (depends on dep_c)
        let dep_b_dir = project_root.join("dep_b");
        fs::create_dir_all(&dep_b_dir).unwrap();
        fs::write(
            dep_b_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_b"
version = "1.0.0"

[[dependencies]]
name = "dep_c"
version = "1.0.0"
path = "../dep_c"
"#,
        )
        .unwrap();

        // Create dep_a (depends on dep_b)
        let dep_a_dir = project_root.join("dep_a");
        fs::create_dir_all(&dep_a_dir).unwrap();
        fs::write(
            dep_a_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_a"
version = "1.0.0"

[[dependencies]]
name = "dep_b"
version = "1.0.0"
path = "../dep_b"
"#,
        )
        .unwrap();

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![create_test_dependency("dep_a", vec![])];

        let result = resolver.resolve(&deps);
        assert!(result.is_ok());

        let graph = result.unwrap();
        // Should have all three dependencies
        assert_eq!(graph.nodes().len(), 3);
        assert!(graph.get_node("dep_a").is_some());
        assert!(graph.get_node("dep_b").is_some());
        assert!(graph.get_node("dep_c").is_some());

        // Verify topological sort puts dependencies before dependents
        let sorted = graph.topological_sort().unwrap();
        let pos_c = sorted.iter().position(|n| n == "dep_c").unwrap();
        let pos_b = sorted.iter().position(|n| n == "dep_b").unwrap();
        let pos_a = sorted.iter().position(|n| n == "dep_a").unwrap();
        assert!(pos_c < pos_b, "dep_c should come before dep_b");
        assert!(pos_b < pos_a, "dep_b should come before dep_a");
    }

    #[test]
    fn test_circular_dependency_detection() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create a circular dependency: A -> B -> C -> A
        let dep_a_dir = project_root.join("dep_a");
        fs::create_dir_all(&dep_a_dir).unwrap();
        fs::write(
            dep_a_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_a"
version = "1.0.0"

[[dependencies]]
name = "dep_b"
version = "1.0.0"
path = "../dep_b"
"#,
        )
        .unwrap();

        let dep_b_dir = project_root.join("dep_b");
        fs::create_dir_all(&dep_b_dir).unwrap();
        fs::write(
            dep_b_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_b"
version = "1.0.0"

[[dependencies]]
name = "dep_c"
version = "1.0.0"
path = "../dep_c"
"#,
        )
        .unwrap();

        let dep_c_dir = project_root.join("dep_c");
        fs::create_dir_all(&dep_c_dir).unwrap();
        fs::write(
            dep_c_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_c"
version = "1.0.0"

[[dependencies]]
name = "dep_a"
version = "1.0.0"
path = "../dep_a"
"#,
        )
        .unwrap();

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![create_test_dependency("dep_a", vec![])];

        let result = resolver.resolve(&deps);
        // Should detect circular dependency
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("Circular dependency detected"));
    }

    #[test]
    fn test_shared_dependency() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create a diamond dependency: A -> B -> D, A -> C -> D
        let dep_d_dir = project_root.join("dep_d");
        fs::create_dir_all(&dep_d_dir).unwrap();
        fs::write(
            dep_d_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_d"
version = "1.0.0"
"#,
        )
        .unwrap();

        let dep_b_dir = project_root.join("dep_b");
        fs::create_dir_all(&dep_b_dir).unwrap();
        fs::write(
            dep_b_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_b"
version = "1.0.0"

[[dependencies]]
name = "dep_d"
version = "1.0.0"
path = "../dep_d"
"#,
        )
        .unwrap();

        let dep_c_dir = project_root.join("dep_c");
        fs::create_dir_all(&dep_c_dir).unwrap();
        fs::write(
            dep_c_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_c"
version = "1.0.0"

[[dependencies]]
name = "dep_d"
version = "1.0.0"
path = "../dep_d"
"#,
        )
        .unwrap();

        let dep_a_dir = project_root.join("dep_a");
        fs::create_dir_all(&dep_a_dir).unwrap();
        fs::write(
            dep_a_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_a"
version = "1.0.0"

[[dependencies]]
name = "dep_b"
version = "1.0.0"
path = "../dep_b"

[[dependencies]]
name = "dep_c"
version = "1.0.0"
path = "../dep_c"
"#,
        )
        .unwrap();

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![create_test_dependency("dep_a", vec![])];

        let result = resolver.resolve(&deps);
        assert!(result.is_ok());

        let graph = result.unwrap();
        // Should have 4 unique dependencies (A, B, C, D)
        assert_eq!(graph.nodes().len(), 4);

        let stats = graph.stats();
        // D is shared between B and C, so total > unique
        assert!(stats.shared_count > 0);
    }

    #[test]
    fn test_missing_ccgo_toml() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create dependency directory without CCGO.toml
        let dep_a_dir = project_root.join("dep_a");
        fs::create_dir_all(&dep_a_dir).unwrap();
        // Intentionally not creating CCGO.toml

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![create_test_dependency("dep_a", vec![])];

        let result = resolver.resolve(&deps);
        // Should succeed - missing CCGO.toml means no transitive deps
        assert!(result.is_ok());

        let graph = result.unwrap();
        assert_eq!(graph.nodes().len(), 1);
        assert!(graph.get_node("dep_a").is_some());

        // Should have no dependencies
        let node = graph.get_node("dep_a").unwrap();
        assert_eq!(node.dependencies.len(), 0);
    }

    #[test]
    fn test_version_conflict_warning() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();

        // Create dep_d with version 1.0.0
        let dep_d_dir = project_root.join("dep_d");
        fs::create_dir_all(&dep_d_dir).unwrap();
        fs::write(
            dep_d_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_d"
version = "2.0.0"
"#,
        )
        .unwrap();

        // Create dep_b requiring dep_d v1.0.0
        let dep_b_dir = project_root.join("dep_b");
        fs::create_dir_all(&dep_b_dir).unwrap();
        fs::write(
            dep_b_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_b"
version = "1.0.0"

[[dependencies]]
name = "dep_d"
version = "1.0.0"
path = "../dep_d"
"#,
        )
        .unwrap();

        // Create dep_c requiring dep_d v2.0.0
        let dep_c_dir = project_root.join("dep_c");
        fs::create_dir_all(&dep_c_dir).unwrap();
        fs::write(
            dep_c_dir.join("CCGO.toml"),
            r#"
[package]
name = "dep_c"
version = "1.0.0"

[[dependencies]]
name = "dep_d"
version = "2.0.0"
path = "../dep_d"
"#,
        )
        .unwrap();

        let ccgo_home = temp_dir.path().join(".ccgo");
        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);

        let deps = vec![
            create_test_dependency("dep_b", vec![]),
            create_test_dependency("dep_c", vec![]),
        ];

        // Should succeed but print warning (we can't easily test stderr in unit tests)
        let result = resolver.resolve(&deps);
        assert!(result.is_ok());

        let graph = result.unwrap();
        // dep_d should only appear once (first version wins for now)
        assert_eq!(graph.nodes().len(), 3); // b, c, d
    }

    #[test]
    fn zip_dependency_uses_passed_deps_dir() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();
        let ccgo_home = temp_dir.path().join(".ccgo-home");
        let deps_dir = project_root.join(".ccgo/variant-deps/oversea");

        let mut resolver = DependencyResolver::new(project_root.to_path_buf(), ccgo_home);
        resolver.set_install_context(deps_dir.clone(), vec!["oversea".to_string()]);

        let dep = DependencyConfig {
            name: "lib".to_string(),
            version: "1.0.0".to_string(),
            zip: Some("https://example.com/lib.zip".to_string()),
            ..Default::default()
        };

        let located = resolver.locate_dependency(&dep).unwrap();
        assert_eq!(located, deps_dir.join("lib"));
    }

    #[test]
    fn git_installed_path_is_scoped_to_variant() {
        let temp_dir = TempDir::new().unwrap();
        let project_root = temp_dir.path();
        let deps_dir = project_root.join(".ccgo/variant-deps/oversea");

        // A lockfile that only records the *base* entry for the git dep.
        let mut lockfile = crate::lockfile::Lockfile::new();
        lockfile.upsert_package(crate::lockfile::LockedPackage {
            name: "lib".to_string(),
            variants: vec![],
            version: "1.0.0".to_string(),
            source: "git+https://example.com/lib.git#abc123".to_string(),
            checksum: None,
            dependencies: vec![],
            git: Some(crate::lockfile::LockedGitInfo {
                revision: "abc123".to_string(),
                branch: None,
                tag: None,
                dirty: false,
            }),
            installed_at: None,
            patch: None,
        });

        let spec = crate::registry::git_cache::GitCacheSpec {
            name: "lib",
            url: "https://example.com/lib.git",
            branch: None,
            revision: None,
        };

        // Querying for the oversea variant must not fall back to the base entry.
        let path = crate::registry::git_cache::installed_path(
            project_root,
            &spec,
            "1.0.0",
            Some(&lockfile),
            &deps_dir,
            &["oversea".to_string()],
        )
        .unwrap();
        assert!(path.is_none());

        // Querying for the base variant returns the (absent) base install path.
        let path = crate::registry::git_cache::installed_path(
            project_root,
            &spec,
            "1.0.0",
            Some(&lockfile),
            &project_root.join(".ccgo/deps"),
            &[],
        )
        .unwrap();
        assert!(path.is_none());
    }
}
