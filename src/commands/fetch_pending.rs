//! Track installations whose lock metadata has not yet been saved.
use anyhow::{bail, Context, Result};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

fn path(project: &Path, name: &str) -> PathBuf {
    project
        .join(".ccgo/pending-installs")
        .join(format!("{:x}", md5::compute(name)))
}

pub(super) fn exists(project: &Path, name: &str) -> Result<bool> {
    match fs::symlink_metadata(path(project, name)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn begin(project: &Path, name: &str) -> Result<()> {
    let marker = path(project, name);
    let parent = marker.parent().unwrap();
    fs::create_dir_all(parent)?;
    // Existence is the recovery signal: a partial marker after a crash is also
    // pending. Never replace an existing marker (Windows readers may deny delete).
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker);
    match file {
        Ok(mut file) => {
            file.write_all(name.as_bytes()).with_context(|| {
                format!(
                    "Failed to write pending installation marker: {}",
                    marker.display()
                )
            })?;
            file.sync_all().with_context(|| {
                format!(
                    "Failed to sync pending installation marker: {}",
                    marker.display()
                )
            })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&marker)?.file_type().is_file() {
                bail!(
                    "Pending installation marker is not a regular file: {}",
                    marker.display()
                );
            }
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Failed to create pending installation marker: {}",
                    marker.display()
                )
            })
        }
    }
    Ok(())
}

pub(super) fn complete(project: &Path, names: &[String]) -> Result<()> {
    for name in names {
        match fs::remove_file(path(project, name)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beginning_again_preserves_existing_and_partial_markers() {
        let project = tempfile::tempdir().unwrap();
        begin(project.path(), "leaf").unwrap();
        let marker = path(project.path(), "leaf");
        fs::write(&marker, b"").unwrap();
        begin(project.path(), "leaf").unwrap();
        assert!(exists(project.path(), "leaf").unwrap());
        assert!(fs::read(&marker).unwrap().is_empty());
        complete(project.path(), &["leaf".into()]).unwrap();
    }

    #[test]
    fn concurrent_begin_is_idempotent() {
        let project = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let project = project.path();
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    begin(project, "leaf").unwrap();
                });
            }
        });
        assert_eq!(fs::read(path(project.path(), "leaf")).unwrap(), b"leaf");
        assert_eq!(
            fs::read_dir(project.path().join(".ccgo/pending-installs"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    #[cfg(windows)]
    fn beginning_again_does_not_replace_a_marker_open_without_delete_sharing() {
        use std::os::windows::fs::OpenOptionsExt;
        let project = tempfile::tempdir().unwrap();
        begin(project.path(), "leaf").unwrap();
        let marker = path(project.path(), "leaf");
        let reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x00000001 | 0x00000002)
            .open(&marker)
            .unwrap();
        begin(project.path(), "leaf").unwrap();
        drop(reader);
        complete(project.path(), &["leaf".into()]).unwrap();
    }

    #[test]
    fn completion_only_clears_selected_dependencies() {
        let project = tempfile::tempdir().unwrap();
        begin(project.path(), "leaf").unwrap();
        begin(project.path(), "twig").unwrap();
        complete(project.path(), &["leaf".into()]).unwrap();
        assert!(!exists(project.path(), "leaf").unwrap());
        assert!(exists(project.path(), "twig").unwrap());
        complete(project.path(), &["leaf".into()]).unwrap();
    }
}
