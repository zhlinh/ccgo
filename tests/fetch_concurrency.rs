use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn package(home: &Path, name: &str, dependencies: &str) -> PathBuf {
    let directory = home.join("packages").join(name).join("1.0.0");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("CCGO.toml"),
        format!("[package]\nname='{name}'\nversion='1.0.0'\n{dependencies}"),
    )
    .unwrap();
    fs::write(directory.join("payload"), "complete package").unwrap();
    directory
}

fn fetch_jobs(projects: &[PathBuf], home: &Path) {
    let children: Vec<_> = projects
        .iter()
        .map(|project| {
            Command::new(env!("CARGO_BIN_EXE_ccgo"))
                .current_dir(project)
                .env("CCGO_HOME", home)
                .args(["fetch", "--copy", "--force"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for project in projects {
        assert_eq!(
            fs::read_to_string(project.join(".ccgo/deps/leaf/payload")).unwrap(),
            "complete package"
        );
        let lock: toml::Value =
            toml::from_str(&fs::read_to_string(project.join("CCGO.lock")).unwrap()).unwrap();
        assert!(lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"].as_str() == Some("leaf")));
        assert_eq!(
            fs::read_dir(project.join(".ccgo/pending-installs"))
                .unwrap()
                .count(),
            0
        );
    }
}

const DEPENDENCY: &str = "[[dependencies]]\nname='leaf'\nversion='1.0.0'\n";

#[test]
fn concurrent_fetch_in_a_shared_cached_package_serializes_installation() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    package(&home, "leaf", "");
    let project = package(&home, "sdk", DEPENDENCY);
    fetch_jobs(
        &[project.clone(), project.join("."), project.clone(), project],
        &home,
    );
}

#[test]
fn independent_jobs_can_share_a_packages_cache() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().join("home");
    let leaf = package(&home, "leaf", "");
    let projects: Vec<_> = (0..4)
        .map(|index| {
            let project = temporary.path().join(format!("job-{index}"));
            fs::create_dir(&project).unwrap();
            fs::write(
                project.join("CCGO.toml"),
                format!("[package]\nname='consumer'\nversion='1.0.0'\n{DEPENDENCY}"),
            )
            .unwrap();
            project
        })
        .collect();
    fetch_jobs(&projects, &home);
    assert!(!leaf.join(".ccgo/pending-installs").exists());
    assert_eq!(
        fs::read_to_string(leaf.join("payload")).unwrap(),
        "complete package"
    );
}
