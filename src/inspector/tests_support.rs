//! Temporary git repositories shared by the inspector tests.

use super::types::{ChangeEntry, ChangesSnapshot};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn temp_repo_dir(prefix: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "feather-insp-test-{prefix}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(super) fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A repository with `files` committed, identity set locally.
pub(super) fn repo_with(prefix: &str, files: &[(&str, &str)]) -> PathBuf {
    let repo = temp_repo_dir(prefix);
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test User"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    for (name, body) in files {
        std::fs::write(repo.join(name), body).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "initial"]);
    repo
}

pub(super) fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

pub(super) fn entry<'a>(snap: &'a ChangesSnapshot, rel: &str) -> &'a ChangeEntry {
    snap.entries.iter().find(|e| e.rel_path == rel).unwrap()
}
