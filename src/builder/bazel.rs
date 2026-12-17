//! Existing Bazel workspaces, built for the host and packaged as ccgo SDKs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::{BuildContext, BuildOptions, BuildResult};
use crate::commands::build::{BuildTarget, LinkType};
use crate::config::{BazelConfig, BuildBackend, BuildConfig, CcgoConfig};

pub fn is_enabled(config: &CcgoConfig) -> bool {
    config
        .build
        .as_ref()
        .is_some_and(|b| b.backend == BuildBackend::Bazel)
}

fn host_arch() -> &'static str {
    if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    }
}

pub fn validate(config: &CcgoConfig, options: &BuildOptions) -> Result<()> {
    validate_host(options)?;
    validate_variant_overlays(config, options)?;
    validate_unsupported_options(options)?;
    let build = config
        .build
        .as_ref()
        .context("Missing [build] configuration")?;
    validate_build_config(build)?;
    validate_platform_config(config, &options.target)?;
    let bazel = build
        .bazel
        .as_ref()
        .context("Bazel backend requires [build.bazel] with targets")?;
    validate_bazel_targets(bazel)?;
    validate_bazel_arguments(bazel)?;
    Ok(())
}

fn validate_host(options: &BuildOptions) -> Result<()> {
    let host_target = match std::env::consts::OS {
        "macos" => BuildTarget::Macos,
        "linux" => BuildTarget::Linux,
        _ => bail!("Bazel backend currently supports macOS and Linux hosts only"),
    };
    if options.target != host_target {
        bail!("Bazel backend currently supports host builds only; use 'ccgo build {host_target}'");
    }
    if options.architectures.iter().any(|a| a != host_arch()) {
        bail!(
            "Bazel backend currently supports only the host architecture: {}",
            host_arch()
        );
    }
    if options.use_docker
        || options.ide_project
        || options.profile_name.is_some()
        || options.sanitizer.is_some()
    {
        bail!("Bazel backend does not support Docker, IDE generation or ccgo profiles/sanitizers");
    }
    Ok(())
}

fn validate_variant_overlays(config: &CcgoConfig, options: &BuildOptions) -> Result<()> {
    // Variant dependency overlays swap in a different effective dependency set
    // that Bazel has no mapping for; rejecting early avoids silently reading
    // the base dependencies for a variant-selected build.
    if options.variants.is_empty() {
        return Ok(());
    }
    let effective = config.effective_dependencies(&options.variants)?;
    if !effective.overlay_variants.is_empty() {
        bail!(
            "Bazel backend does not support variant dependency overlays; \
             selected variants {:?} change the effective dependency set. \
             Configure Bazel rules directly instead of --variant.",
            effective.overlay_variants
        );
    }
    Ok(())
}

fn validate_unsupported_options(options: &BuildOptions) -> Result<()> {
    if !options.features.is_empty()
        || options.all_features
        || !options.use_default_features
        || options.stl.is_some()
        || options.linkage_default.is_some()
        || !options.linkage_overrides.is_empty()
        || options.linkage_on_shared_default.is_some()
        || !options.linkage_on_shared_overrides.is_empty()
        || options.linkage_on_static_default.is_some()
        || !options.linkage_on_static_overrides.is_empty()
        || options
            .cache
            .as_deref()
            .is_some_and(|cache| !matches!(cache, "auto" | "none"))
    {
        bail!("Bazel backend does not map ccgo features, STL, compiler cache or dependency linkage options; configure Bazel rules/arguments instead");
    }
    Ok(())
}

fn validate_build_config(build: &BuildConfig) -> Result<()> {
    if build.cmake.is_some() || build.cmake_file.is_some() || build.verinfo_path.is_some() {
        bail!("Bazel backend cannot apply build.cmake, build.cmake_file or build.verinfo_path");
    }
    if build.symbol_visibility
        || !build.submodule_deps.is_empty()
        || build.default_dep_linkage.is_some()
        || build.dep_linkage_on_shared.is_some()
        || build.dep_linkage_on_static.is_some()
    {
        bail!("Bazel backend cannot apply ccgo symbol visibility, submodule dependencies or dependency linkage settings");
    }
    Ok(())
}

fn validate_platform_config(config: &CcgoConfig, target: &BuildTarget) -> Result<()> {
    let platform_build = config
        .platforms
        .as_ref()
        .and_then(|platforms| match target {
            BuildTarget::Macos => platforms.macos.as_ref().and_then(|p| p.build.as_ref()),
            BuildTarget::Linux => platforms.linux.as_ref().and_then(|p| p.build.as_ref()),
            _ => None,
        });
    if platform_build.is_some_and(|b| b.cmake.is_some() || b.cmake_file.is_some()) {
        bail!("Bazel backend cannot apply platform-specific CMake configuration");
    }
    Ok(())
}

fn validate_bazel_targets(bazel: &BazelConfig) -> Result<()> {
    if bazel.targets.is_empty()
        || bazel
            .targets
            .iter()
            .any(|t| t.trim().is_empty() || t.starts_with('-'))
    {
        bail!("build.bazel.targets must contain nonempty Bazel target labels");
    }
    Ok(())
}

fn validate_bazel_arguments(bazel: &BazelConfig) -> Result<()> {
    // Keep ccgo's output discovery and reported architecture authoritative.
    for arg in &bazel.arguments {
        if !arg.starts_with("--")
            || arg == "--"
            || [
                "--build_event_",
                "--nobuild_event_",
                "--remote_download_",
                "--nobuild",
                "--platforms",
                "--cpu",
                "--host_cpu",
                "--compilation_mode",
                "--jobs",
            ]
            .iter()
            .any(|prefix| arg.starts_with(prefix))
        {
            bail!("Unsupported build.bazel.arguments entry '{arg}'; use --flag=value and let ccgo control mode/jobs/output discovery");
        }
    }
    Ok(())
}

/// Resolve only default outputs of successful requested targets. Named sets can
/// arrive before or after target events and can refer to other named sets.
fn output_files(events: &str) -> Result<BTreeSet<PathBuf>> {
    let mut sets = BTreeMap::new();
    let mut pending = Vec::new();
    for line in events.lines().filter(|line| !line.trim().is_empty()) {
        let event: Value = serde_json::from_str(line).context("Invalid Bazel build event JSON")?;
        if let Some(id) = event.pointer("/id/namedSet/id").and_then(Value::as_str) {
            sets.insert(id.to_string(), event["namedSetOfFiles"].clone());
        }
        if let Some(completed) = event.get("completed") {
            if completed["success"] != true {
                bail!("Bazel reported an unsuccessful target");
            }
            if let Some(groups) = completed["outputGroup"].as_array() {
                for group in groups.iter().filter(|g| g["name"] == "default") {
                    if group["incomplete"] == true {
                        bail!("Bazel output group is incomplete");
                    }
                    if let Some(refs) = group["fileSets"].as_array() {
                        pending.extend(
                            refs.iter()
                                .filter_map(|s| s["id"].as_str().map(str::to_owned)),
                        );
                    }
                }
            }
        }
    }
    let mut visited = BTreeSet::new();
    let mut paths = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        let set = sets
            .get(&id)
            .with_context(|| format!("Missing Bazel output file set {id}"))?;
        if let Some(refs) = set["fileSets"].as_array() {
            pending.extend(
                refs.iter()
                    .filter_map(|s| s["id"].as_str().map(str::to_owned)),
            );
        }
        if let Some(files) = set["files"].as_array() {
            for file in files {
                let uri = file["uri"]
                    .as_str()
                    .context("Bazel output has no local file URI")?;
                let path = reqwest::Url::parse(uri)?
                    .to_file_path()
                    .map_err(|_| anyhow::anyhow!("Bazel output is not local: {uri}"))?;
                paths.insert(path);
            }
        }
    }
    Ok(paths)
}

fn library_kind(name: &str) -> Option<&'static str> {
    if name.ends_with(".a") {
        Some("static")
    } else if name.ends_with(".dylib") || name.ends_with(".so") || name.contains(".so.") {
        Some("shared")
    } else {
        None
    }
}

pub fn build(ctx: &BuildContext) -> Result<BuildResult> {
    validate(&ctx.config, &ctx.options)?;
    let start = Instant::now();
    if !["MODULE.bazel", "WORKSPACE.bazel", "WORKSPACE"]
        .iter()
        .any(|p| ctx.project_root.join(p).is_file())
    {
        bail!("Bazel backend requires an existing MODULE.bazel or WORKSPACE at the project root");
    }
    let bazel = ctx.config.build.as_ref().unwrap().bazel.as_ref().unwrap();
    std::fs::create_dir_all(&ctx.ccgo_build_root)?;
    let events = tempfile::Builder::new()
        .prefix("bazel-events-")
        .suffix(".json")
        .tempfile_in(&ctx.ccgo_build_root)?;
    run_bazel(ctx, bazel, events.path())?;
    let paths = output_files(&std::fs::read_to_string(events.path())?)?;
    let platform = ctx.options.target.to_string();
    let archive = ctx.archive_builder(&platform, "")?;
    let kinds = package_bazel_outputs(ctx, &archive, paths)?;
    let includes = ctx.include_source_dir();
    if includes.is_dir() {
        archive.add_directory(
            &includes,
            &super::archive::get_unified_include_path(ctx.lib_name(), &includes),
        )?;
    }
    let architectures = vec![host_arch().to_string()];
    let link_type = if kinds.len() == 2 {
        "all"
    } else {
        *kinds.first().unwrap()
    };
    let sdk_archive =
        archive.create_sdk_archive_with_toolchain(&architectures, link_type, Some("bazel"))?;
    archive.cleanup()?;
    Ok(BuildResult {
        sdk_archive,
        symbols_archive: None,
        aar_archive: None,
        duration_secs: start.elapsed().as_secs_f64(),
        architectures,
    })
}

fn run_bazel(ctx: &BuildContext, bazel: &BazelConfig, events_path: &std::path::Path) -> Result<()> {
    let executable = bazel.executable.as_deref().unwrap_or("bazel");
    let mut command = Command::new(executable);
    command
        .current_dir(&ctx.project_root)
        .args(&bazel.startup_arguments)
        .arg("build")
        .args(&bazel.arguments)
        .arg(format!(
            "--compilation_mode={}",
            if ctx.options.release { "opt" } else { "dbg" }
        ))
        .arg(format!("--jobs={}", ctx.jobs()))
        .arg(format!("--build_event_json_file={}", events_path.display()))
        .arg("--build_event_json_file_path_conversion=false")
        .arg("--remote_download_outputs=all")
        .arg("--")
        .args(&bazel.targets);
    if ctx.options.verbose {
        eprintln!("{command:?}");
    }
    let status = command.status().with_context(|| {
        format!("Failed to execute {executable}; install Bazel or set build.bazel.executable")
    })?;
    if !status.success() {
        bail!("Bazel build failed ({status})");
    }
    Ok(())
}

fn package_bazel_outputs(
    ctx: &BuildContext,
    archive: &super::archive::ArchiveBuilder,
    paths: BTreeSet<PathBuf>,
) -> Result<BTreeSet<&'static str>> {
    let mut destinations = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid Bazel output filename")?;
        let Some(kind) = library_kind(name) else {
            continue;
        };
        if (ctx.options.link_type == LinkType::Static && kind != "static")
            || (ctx.options.link_type == LinkType::Shared && kind != "shared")
        {
            continue;
        }
        let dest = archive.lib_path(kind, Some(host_arch()), name);
        if !destinations.insert(dest.clone()) {
            bail!("Bazel outputs collide at SDK path {dest}");
        }
        archive
            .add_file(&path, &dest)
            .with_context(|| format!("Cannot package Bazel output {}", path.display()))?;
        kinds.insert(kind);
    }
    if kinds.is_empty() {
        bail!("Bazel targets produced no matching .a/.so/.dylib default outputs; select library targets and check --build-as");
    }
    Ok(kinds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> CcgoConfig {
        toml::from_str(
            r#"
[package]
name = "demo"
version = "1.0.0"
[build]
backend = "bazel"
[build.bazel]
targets = ["//:demo"]
"#,
        )
        .unwrap()
    }

    #[test]
    fn bazel_config_defaults_and_validation() {
        let default: CcgoConfig = toml::from_str("[build]\nparallel = true").unwrap();
        assert!(!is_enabled(&default));
        assert!(toml::from_str::<CcgoConfig>("[build]\nbackend = 'unknown'").is_err());
        let mut config = config();
        let mut options = BuildOptions::default();
        options.target = if cfg!(target_os = "macos") {
            BuildTarget::Macos
        } else {
            BuildTarget::Linux
        };
        validate(&config, &options).unwrap();
        options.architectures = vec!["not-the-host".into()];
        assert!(validate(&config, &options).is_err());
        options.architectures.clear();
        for arg in [
            "--",
            "//:extra",
            "--build_event_json_file=/tmp/other",
            "--platforms=//:cross",
            "--nobuild",
        ] {
            config
                .build
                .as_mut()
                .unwrap()
                .bazel
                .as_mut()
                .unwrap()
                .arguments = vec![arg.into()];
            assert!(validate(&config, &options).is_err(), "{arg}");
        }
    }

    #[test]
    fn bazel_rejects_variant_dependency_overlays() {
        let config: CcgoConfig = toml::from_str(
            r#"
[package]
name = "demo"
version = "1.0.0"
[build]
backend = "bazel"
[build.bazel]
targets = ["//:demo"]
[[dependencies]]
name = "base"
version = "1.0.0"
zip = "base.zip"
[[variants.oversea.dependencies]]
name = "extra"
version = "1.0.0"
zip = "extra.zip"
"#,
        )
        .unwrap();
        let mut options = BuildOptions::default();
        options.target = if cfg!(target_os = "macos") {
            BuildTarget::Macos
        } else {
            BuildTarget::Linux
        };

        // A selected variant that carries a dependency overlay must be rejected.
        options.variants = vec!["oversea".into()];
        let err = validate(&config, &options).unwrap_err();
        assert!(
            err.to_string().contains("variant"),
            "unexpected error: {err}"
        );

        // No variants (or variants without an overlay) remain valid.
        options.variants.clear();
        validate(&config, &options).unwrap();
    }

    #[test]
    fn bazel_events_resolve_nested_sets_and_decode_uris() {
        let events = [
            json!({"completed":{"success":true,"outputGroup":[
                {"name":"default","fileSets":[{"id":"root"}]},
                {"name":"other","fileSets":[{"id":"ignored"}]}]}}),
            json!({"id":{"namedSet":{"id":"root"}},"namedSetOfFiles":{"fileSets":[{"id":"leaf"}]}}),
            json!({"id":{"namedSet":{"id":"leaf"}},"namedSetOfFiles":{
                "files":[{"uri":"file:///tmp/a%20b/libdemo.a"}],"fileSets":[{"id":"root"}]}}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
        assert_eq!(
            output_files(&events).unwrap(),
            BTreeSet::from([PathBuf::from("/tmp/a b/libdemo.a")])
        );
        assert!(output_files(r#"{"completed":{"success":false}}"#).is_err());
        assert!(output_files(r#"{"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"missing"}]}]}}"#).is_err());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires CCGO_TEST_BAZEL pointing to a Bazel executable"]
    fn bazel_real_host_library() {
        let executable = std::env::var("CCGO_TEST_BAZEL").expect("Set CCGO_TEST_BAZEL");
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("WORKSPACE"), "workspace(name = \"demo\")\n").unwrap();
        std::fs::write(
            root.join("BUILD.bazel"),
            "cc_library(name = \"demo\", srcs = [\"demo.cc\"])\n",
        )
        .unwrap();
        std::fs::write(root.join("demo.cc"), "int demo() { return 42; }\n").unwrap();
        let mut config = config();
        let bazel = config.build.as_mut().unwrap().bazel.as_mut().unwrap();
        bazel.executable = Some(executable);
        bazel.startup_arguments = vec![
            "--batch".into(),
            format!("--output_user_root={}", root.join("cache").display()),
        ];
        if let Ok(distdir) = std::env::var("CCGO_TEST_BAZEL_DISTDIR") {
            bazel.arguments.push(format!("--distdir={distdir}"));
        }
        let ctx = BuildContext::new(
            root.to_owned(),
            config,
            BuildOptions {
                target: if cfg!(target_os = "macos") {
                    BuildTarget::Macos
                } else {
                    BuildTarget::Linux
                },
                ..Default::default()
            },
        );
        let result = build(&ctx).unwrap();
        let mut zip =
            zip::ZipArchive::new(std::fs::File::open(result.sdk_archive).unwrap()).unwrap();
        let library = format!(
            "lib/{}/static/{}/libdemo.a",
            ctx.options.target,
            host_arch()
        );
        assert!(zip.by_name(&library).unwrap().size() > 0);
    }

    #[cfg(unix)]
    #[test]
    fn bazel_build_packages_reported_outputs_and_propagates_failure() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("MODULE.bazel"), "").unwrap();
        std::fs::create_dir(root.join("include")).unwrap();
        std::fs::write(root.join("include/demo.h"), "// public header").unwrap();
        std::fs::write(root.join("libdemo.a"), "archive contents").unwrap();
        let events = [
            json!({"id":{"namedSet":{"id":"libs"}},"namedSetOfFiles":{"files":[
                {"uri":reqwest::Url::from_file_path(root.join("libdemo.a")).unwrap().as_str()}]}}),
            json!({"completed":{"success":true,"outputGroup":[{"name":"default","fileSets":[{"id":"libs"}]}]}}),
        ].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        std::fs::write(root.join("events.json"), events).unwrap();
        let script = root.join("fake-bazel");
        std::fs::write(
            &script,
            r#"#!/bin/sh
printf '%s\n' "$@" > arguments.txt
for argument do
  case "$argument" in
    --build_event_json_file=*) cp events.json "${argument#*=}" ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = config();
        config
            .build
            .as_mut()
            .unwrap()
            .bazel
            .as_mut()
            .unwrap()
            .executable = Some(script.display().to_string());
        let options = BuildOptions {
            target: if cfg!(target_os = "macos") {
                BuildTarget::Macos
            } else {
                BuildTarget::Linux
            },
            release: false,
            ..Default::default()
        };
        let ctx = BuildContext::new(root.to_owned(), config, options);
        let result = build(&ctx).unwrap();
        let args = std::fs::read_to_string(root.join("arguments.txt")).unwrap();
        assert!(args.contains("--compilation_mode=dbg\n"));
        assert!(args.ends_with("--\n//:demo\n"));
        let mut zip =
            zip::ZipArchive::new(std::fs::File::open(result.sdk_archive).unwrap()).unwrap();
        let library = format!(
            "lib/{}/static/{}/libdemo.a",
            ctx.options.target,
            host_arch()
        );
        assert!(zip.by_name(&library).is_ok());
        assert!(zip.by_name("include/demo/demo.h").is_ok());
        std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
        assert!(build(&ctx)
            .unwrap_err()
            .to_string()
            .contains("Bazel build failed"));
    }
}
