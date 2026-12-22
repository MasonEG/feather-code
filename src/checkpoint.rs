//! Turn checkpoints and rewind rollback.

use crate::backends::home;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_SNAPSHOT_FILE_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
const MAX_SNAPSHOT_FILES: usize = 2000;
const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules"];

static TEMP_INDEX_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct UsageSnapshot {
    pub cost_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum CheckpointStorage {
    GitTree {
        repo_root: PathBuf,
        worktree_tree_oid: String,
        index_tree_oid: Option<String>,
        untracked_manifest: Vec<String>,
    },
    DirSnapshot {
        snapshot_dir: PathBuf,
        root: PathBuf,
    },
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TurnCheckpoint {
    pub turn_index: usize,
    pub label: String,
    pub prompt_text: String,
    pub timestamp_secs: u64,
    pub transcript_blocks: usize,
    pub backend: String,
    pub resume_id: String,
    pub stats: UsageSnapshot,
    pub storage: CheckpointStorage,
}

/// Base directory for non-git directory checkpoints:
/// `<XDG_DATA_HOME | ~/.local/share>/feather-code/checkpoints`.
pub fn checkpoints_base_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
        .join("feather-code")
        .join("checkpoints")
}

struct TempIndexGuard(PathBuf);

impl TempIndexGuard {
    fn new() -> Self {
        let seq = TEMP_INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "feather-ckpt-idx-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn sanitize_session_key(key: &str) -> String {
    let mut out: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while out.starts_with('.') {
        out.remove(0);
    }
    if out.is_empty() {
        "session".to_string()
    } else {
        out
    }
}

fn git_stdout_trim(repo_root: &Path, args: &[&str], index_override: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(args);
    if let Some(idx) = index_override {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Failed to run git {:?}: {e}", args))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {:?} failed with status {}", args, out.status)
        } else {
            stderr
        })
    }
}

fn git_status_ok(repo_root: &Path, args: &[&str], index_override: Option<&Path>) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_root).args(args);
    if let Some(idx) = index_override {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    cmd.output().is_ok_and(|o| o.status.success())
}

fn git_list_nul(repo_root: &Path, args: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run git {:?}: {e}", args))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git {:?} failed", args)
        } else {
            stderr
        });
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

fn capture_git_checkpoint(repo_root: &Path) -> CheckpointStorage {
    let canon_root = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf());
    let has_head = git_status_ok(&canon_root, &["rev-parse", "--verify", "HEAD"], None);

    let index_tree_oid = if has_head {
        match git_stdout_trim(&canon_root, &["write-tree"], None) {
            Ok(oid) if !oid.is_empty() => Some(oid),
            _ => return CheckpointStorage::None,
        }
    } else {
        // Unborn HEAD: only record index_tree_oid if something is actually staged.
        match git_list_nul(&canon_root, &["ls-files", "--cached", "-z"]) {
            Ok(cached) if !cached.is_empty() => {
                match git_stdout_trim(&canon_root, &["write-tree"], None) {
                    Ok(oid) if !oid.is_empty() => Some(oid),
                    _ => return CheckpointStorage::None,
                }
            }
            Ok(_) => None,
            Err(_) => return CheckpointStorage::None,
        }
    };

    let untracked_manifest =
        match git_list_nul(&canon_root, &["ls-files", "--others", "--exclude-standard", "-z"]) {
            Ok(list) => list,
            Err(_) => return CheckpointStorage::None,
        };

    let tmp_idx = TempIndexGuard::new();
    if has_head && !git_status_ok(&canon_root, &["read-tree", "HEAD"], Some(tmp_idx.path())) {
        return CheckpointStorage::None;
    }
    if !git_status_ok(&canon_root, &["add", "-A"], Some(tmp_idx.path())) {
        return CheckpointStorage::None;
    }
    let worktree_tree_oid = match git_stdout_trim(&canon_root, &["write-tree"], Some(tmp_idx.path())) {
        Ok(oid) if !oid.is_empty() => oid,
        _ => return CheckpointStorage::None,
    };

    CheckpointStorage::GitTree {
        repo_root: canon_root,
        worktree_tree_oid,
        index_tree_oid,
        untracked_manifest,
    }
}

fn should_skip_dir_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|s| SKIP_DIRS.contains(&s))
}

fn capture_dir_snapshot(
    root: &Path,
    session_key: &str,
    turn_index: usize,
    base_snapshot_dir: &Path,
) -> CheckpointStorage {
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let key = sanitize_session_key(session_key);
    let snapshot_dir = base_snapshot_dir
        .join(key)
        .join(format!("turn-{turn_index}"));
    if snapshot_dir.exists() {
        let _ = std::fs::remove_dir_all(&snapshot_dir);
    }
    if std::fs::create_dir_all(&snapshot_dir).is_err() {
        return CheckpointStorage::None;
    }
    let canon_snap = snapshot_dir
        .canonicalize()
        .unwrap_or_else(|_| snapshot_dir.clone());

    let mut stack = vec![canon_root.clone()];
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;

    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();

        for path in entries {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if path == canon_snap || path == snapshot_dir {
                    continue;
                }
                if path.file_name().is_some_and(should_skip_dir_name) {
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                let len = meta.len();
                if len > MAX_SNAPSHOT_FILE_BYTES {
                    continue;
                }
                if file_count >= MAX_SNAPSHOT_FILES
                    || total_bytes.saturating_add(len) > MAX_SNAPSHOT_TOTAL_BYTES
                {
                    break;
                }
                let Ok(rel) = path.strip_prefix(&canon_root) else {
                    continue;
                };
                let dst = snapshot_dir.join(rel);
                if let Some(parent) = dst.parent() {
                    if std::fs::create_dir_all(parent).is_err() {
                        continue;
                    }
                }
                if std::fs::copy(&path, &dst).is_ok() {
                    file_count += 1;
                    total_bytes += len;
                }
            }
        }
    }

    CheckpointStorage::DirSnapshot {
        snapshot_dir,
        root: canon_root,
    }
}

/// Capture a filesystem checkpoint for `cwd` before `turn_index`.
pub fn capture_checkpoint_fs(cwd: &str, session_key: &str, turn_index: usize) -> CheckpointStorage {
    capture_checkpoint_fs_in(cwd, session_key, turn_index, &checkpoints_base_dir())
}

/// Capture a filesystem checkpoint using an explicit base directory for non-git snapshots.
pub fn capture_checkpoint_fs_in(
    cwd: &str,
    session_key: &str,
    turn_index: usize,
    base_snapshot_dir: &Path,
) -> CheckpointStorage {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return CheckpointStorage::None;
    }
    let cwd_path = Path::new(trimmed);
    if !cwd_path.is_dir() {
        return CheckpointStorage::None;
    }

    if let Ok(top) = git_stdout_trim(cwd_path, &["rev-parse", "--show-toplevel"], None) {
        if !top.is_empty() {
            let repo_root = PathBuf::from(top);
            if repo_root.is_dir() {
                return capture_git_checkpoint(&repo_root);
            }
        }
    }

    capture_dir_snapshot(cwd_path, session_key, turn_index, base_snapshot_dir)
}

fn validate_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err("Refusing invalid relative path in checkpoint".to_string());
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("Refusing absolute path in checkpoint: {rel}"));
    }
    for comp in p.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Refusing traversal path in checkpoint: {rel}"));
            }
        }
    }
    Ok(p.to_path_buf())
}

fn prune_empty_parents(mut dir: Option<&Path>, stop_at: &Path) {
    while let Some(d) = dir {
        if d == stop_at || !d.starts_with(stop_at) {
            break;
        }
        if d.file_name().is_some_and(|n| n == ".git") {
            break;
        }
        if std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

fn restore_git_checkpoint(
    repo_root: &Path,
    worktree_tree_oid: &str,
    index_tree_oid: Option<&str>,
    untracked_manifest: &[String],
    trash_fn: &dyn Fn(&[PathBuf]) -> Result<(), String>,
) -> Result<usize, String> {
    if !repo_root.is_dir() {
        return Err(format!(
            "Checkpoint repository root no longer exists: {}",
            repo_root.display()
        ));
    }
    let canon_root = repo_root
        .canonicalize()
        .map_err(|e| format!("Invalid repository root {}: {e}", repo_root.display()))?;

    // 1. Restore working tree files from worktree_tree_oid.
    git_stdout_trim(
        &canon_root,
        &["read-tree", "--reset", "-u", worktree_tree_oid],
        None,
    )?;

    // 2. Restore original staging index WITHOUT -u so previously unstaged/untracked files stay unstaged.
    match index_tree_oid {
        Some(oid) => {
            git_stdout_trim(&canon_root, &["read-tree", oid], None)?;
        }
        None => {
            git_stdout_trim(&canon_root, &["read-tree", "--empty"], None)?;
        }
    }

    // 3. Find non-ignored untracked files created after the checkpoint and trash them.
    let manifest_set: HashSet<&str> = untracked_manifest.iter().map(String::as_str).collect();
    let current_untracked = git_list_nul(
        &canon_root,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;

    let mut to_trash = Vec::new();
    for rel in current_untracked {
        if manifest_set.contains(rel.as_str()) {
            continue;
        }
        let rel_path = validate_rel_path(&rel)?;
        let abs = canon_root.join(rel_path);
        if std::fs::symlink_metadata(&abs).is_ok() {
            to_trash.push(abs);
        }
    }

    let trashed_count = to_trash.len();
    if !to_trash.is_empty() {
        trash_fn(&to_trash)?;
        for p in &to_trash {
            prune_empty_parents(p.parent(), &canon_root);
        }
    }

    let restored_tree_count = git_list_nul(
        &canon_root,
        &["ls-tree", "-r", "--name-only", "-z", worktree_tree_oid],
    )
    .map(|v| v.len())
    .unwrap_or(0);

    Ok(restored_tree_count + trashed_count)
}

fn restore_dir_snapshot(
    snapshot_dir: &Path,
    root: &Path,
    trash_fn: &dyn Fn(&[PathBuf]) -> Result<(), String>,
) -> Result<usize, String> {
    if !snapshot_dir.is_dir() {
        return Err(format!(
            "Snapshot directory missing: {}",
            snapshot_dir.display()
        ));
    }
    if !root.is_dir() {
        return Err(format!(
            "Target directory no longer exists: {}",
            root.display()
        ));
    }
    let canon_root = root
        .canonicalize()
        .map_err(|e| format!("Invalid target directory {}: {e}", root.display()))?;
    let canon_snap = snapshot_dir
        .canonicalize()
        .unwrap_or_else(|_| snapshot_dir.to_path_buf());

    // 1. Restore all files from snapshot_dir -> root.
    let mut restored_count = 0usize;
    let mut snap_stack = vec![canon_snap.clone()];
    while let Some(dir) = snap_stack.pop() {
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| format!("Failed to read snapshot dir {}: {e}", dir.display()))?;
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                snap_stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(&canon_snap)
                    .map_err(|e| format!("Snapshot path error: {e}"))?;
                let rel_str = rel.to_string_lossy();
                let clean_rel = validate_rel_path(&rel_str)?;
                let dst = canon_root.join(clean_rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("Failed to create dir {}: {e}", parent.display()))?;
                }
                let data = std::fs::read(&path)
                    .map_err(|e| format!("Failed to read snapshot file {}: {e}", path.display()))?;
                crate::sys::write_atomic(&dst, &data)?;
                restored_count += 1;
            }
        }
    }

    // 2. Find post-checkpoint files added to root that are absent from snapshot_dir.
    let mut to_trash = Vec::new();
    let mut root_stack = vec![canon_root.clone()];
    while let Some(dir) = root_stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if path == canon_snap || path == snapshot_dir {
                    continue;
                }
                if path.file_name().is_some_and(should_skip_dir_name) {
                    continue;
                }
                root_stack.push(path);
            } else if meta.is_file() {
                if meta.len() > MAX_SNAPSHOT_FILE_BYTES {
                    continue;
                }
                let Ok(rel) = path.strip_prefix(&canon_root) else {
                    continue;
                };
                if !canon_snap.join(rel).exists() {
                    to_trash.push(path);
                }
            }
        }
    }

    let trashed_count = to_trash.len();
    if !to_trash.is_empty() {
        trash_fn(&to_trash)?;
        for p in &to_trash {
            prune_empty_parents(p.parent(), &canon_root);
        }
    }

    Ok(restored_count + trashed_count)
}

/// Restore filesystem state from `cp`, sending post-checkpoint added files to `trash_fn`.
pub fn restore_checkpoint_with_trash(
    cp: &TurnCheckpoint,
    trash_fn: &dyn Fn(&[PathBuf]) -> Result<(), String>,
) -> Result<usize, String> {
    match &cp.storage {
        CheckpointStorage::GitTree {
            repo_root,
            worktree_tree_oid,
            index_tree_oid,
            untracked_manifest,
        } => restore_git_checkpoint(
            repo_root,
            worktree_tree_oid,
            index_tree_oid.as_deref(),
            untracked_manifest,
            trash_fn,
        ),
        CheckpointStorage::DirSnapshot { snapshot_dir, root } => {
            restore_dir_snapshot(snapshot_dir, root, trash_fn)
        }
        CheckpointStorage::None => Ok(0),
    }
}

/// Restore filesystem state from `cp`, moving post-checkpoint added files to system Trash via `sys::trash`.
pub fn restore_checkpoint(cp: &TurnCheckpoint) -> Result<usize, String> {
    restore_checkpoint_with_trash(cp, &crate::sys::trash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn make_temp_dir(name: &str) -> PathBuf {
        let seq = TEMP_INDEX_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-ckpt-test-{}-{}-{seq}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn init_git_repo(dir: &Path) {
        run_git(dir, &["init"]);
        run_git(dir, &["config", "user.name", "Test User"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
    }

    fn make_checkpoint(turn_index: usize, storage: CheckpointStorage) -> TurnCheckpoint {
        TurnCheckpoint {
            turn_index,
            label: format!("Turn {turn_index}"),
            prompt_text: "prompt".into(),
            timestamp_secs: 1000,
            transcript_blocks: 0,
            backend: "claude".into(),
            resume_id: String::new(),
            stats: UsageSnapshot::default(),
            storage,
        }
    }

    #[test]
    fn git_checkpoint_preserves_index_untracked_and_gitignore() {
        let repo = make_temp_dir("git-preserve");
        init_git_repo(&repo);

        std::fs::write(repo.join(".gitignore"), "*.log\nignored_dir/\n").unwrap();
        std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
        std::fs::write(repo.join("staged.txt"), "s1\n").unwrap();
        run_git(&repo, &["add", ".gitignore", "tracked.txt", "staged.txt"]);
        run_git(&repo, &["commit", "-m", "initial"]);

        // Create mixed pre-turn state:
        // - staged.txt: staged v2, working tree v3 (unstaged diff)
        // - tracked.txt: unstaged edit v2
        // - pre_untracked.txt: untracked non-ignored
        // - debug.log: gitignored
        std::fs::write(repo.join("staged.txt"), "s2\n").unwrap();
        run_git(&repo, &["add", "staged.txt"]);
        std::fs::write(repo.join("staged.txt"), "s3\n").unwrap();
        std::fs::write(repo.join("tracked.txt"), "v2\n").unwrap();
        std::fs::write(repo.join("pre_untracked.txt"), "keep me\n").unwrap();
        std::fs::write(repo.join("debug.log"), "keep ignored\n").unwrap();

        let storage = capture_checkpoint_fs(&repo.to_string_lossy(), "sess-1", 1);
        match &storage {
            CheckpointStorage::GitTree {
                index_tree_oid,
                untracked_manifest,
                ..
            } => {
                assert!(index_tree_oid.is_some());
                assert!(untracked_manifest.contains(&"pre_untracked.txt".to_string()));
                assert!(!untracked_manifest.contains(&"debug.log".to_string()));
            }
            other => panic!("expected GitTree, got {other:?}"),
        }

        // Simulate post-turn changes: modify everything, stage tracked.txt, delete pre_untracked, add new files + ignored file
        std::fs::write(repo.join("tracked.txt"), "v999\n").unwrap();
        run_git(&repo, &["add", "tracked.txt"]);
        std::fs::write(repo.join("staged.txt"), "s999\n").unwrap();
        std::fs::remove_file(repo.join("pre_untracked.txt")).unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("sub/added.txt"), "post turn\n").unwrap();
        std::fs::write(repo.join("later.log"), "ignored post turn\n").unwrap();

        let trashed: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let cp = make_checkpoint(1, storage);
        let count = restore_checkpoint_with_trash(&cp, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();
        assert!(count > 0);

        // Verify working tree restored
        assert_eq!(std::fs::read_to_string(repo.join("tracked.txt")).unwrap(), "v2\n");
        assert_eq!(std::fs::read_to_string(repo.join("staged.txt")).unwrap(), "s3\n");
        assert_eq!(
            std::fs::read_to_string(repo.join("pre_untracked.txt")).unwrap(),
            "keep me\n"
        );
        // Ignored files untouched
        assert_eq!(
            std::fs::read_to_string(repo.join("debug.log")).unwrap(),
            "keep ignored\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("later.log")).unwrap(),
            "ignored post turn\n"
        );

        // Verify index restored exactly (staged.txt has s2 staged, tracked.txt NOT staged, pre_untracked NOT staged)
        assert_eq!(run_git(&repo, &["show", ":staged.txt"]), "s2");
        assert_eq!(run_git(&repo, &["show", ":tracked.txt"]), "v1");
        let status = run_git(&repo, &["status", "--porcelain"]);
        assert!(status.contains("MM staged.txt"), "status was: {status}");
        assert!(status.contains(" M tracked.txt"), "status was: {status}");
        assert!(status.contains("?? pre_untracked.txt"), "status was: {status}");
        assert!(!status.contains("added.txt"), "status was: {status}");

        let trashed = trashed.lock().unwrap();
        assert_eq!(trashed.len(), 1);
        assert!(trashed[0].ends_with("sub/added.txt"));
        assert!(!repo.join("sub").exists());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn git_checkpoint_unborn_head_empty_index() {
        let repo = make_temp_dir("git-unborn");
        init_git_repo(&repo);
        std::fs::write(repo.join("first.txt"), "hello\n").unwrap();

        let storage = capture_checkpoint_fs(&repo.to_string_lossy(), "sess-unborn", 1);
        match &storage {
            CheckpointStorage::GitTree {
                index_tree_oid,
                untracked_manifest,
                ..
            } => {
                assert!(index_tree_oid.is_none());
                assert_eq!(untracked_manifest, &vec!["first.txt".to_string()]);
            }
            other => panic!("expected GitTree, got {other:?}"),
        }

        // Modify first.txt and stage an extra file after checkpoint
        std::fs::write(repo.join("first.txt"), "mutated\n").unwrap();
        std::fs::write(repo.join("second.txt"), "extra\n").unwrap();
        run_git(&repo, &["add", "second.txt"]);

        let trashed: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let cp = make_checkpoint(1, storage);
        restore_checkpoint_with_trash(&cp, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();

        assert_eq!(std::fs::read_to_string(repo.join("first.txt")).unwrap(), "hello\n");
        assert!(!repo.join("second.txt").exists());
        let cached = run_git(&repo, &["ls-files", "--cached"]);
        assert!(cached.is_empty(), "expected empty index, got {cached}");
        assert!(trashed.lock().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn dir_snapshot_capture_and_restore_with_trash() {
        let root = make_temp_dir("nongit-root");
        let snap_base = make_temp_dir("nongit-snaps");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("src/main.txt"), "original\n").unwrap();
        std::fs::write(root.join("node_modules/pkg/dep.js"), "ignored\n").unwrap();

        let storage = capture_checkpoint_fs_in(
            &root.to_string_lossy(),
            "sess/non-git",
            2,
            &snap_base,
        );
        match &storage {
            CheckpointStorage::DirSnapshot { snapshot_dir, .. } => {
                assert!(snapshot_dir.join("src/main.txt").is_file());
                assert!(!snapshot_dir.join("node_modules").exists());
            }
            other => panic!("expected DirSnapshot, got {other:?}"),
        }

        // Mutate and add post-checkpoint file
        std::fs::write(root.join("src/main.txt"), "changed\n").unwrap();
        std::fs::write(root.join("extra.txt"), "delete me\n").unwrap();

        let trashed: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let cp = make_checkpoint(2, storage);
        let restored = restore_checkpoint_with_trash(&cp, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(restored, 2);
        assert_eq!(
            std::fs::read_to_string(root.join("src/main.txt")).unwrap(),
            "original\n"
        );
        assert!(!root.join("extra.txt").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("node_modules/pkg/dep.js")).unwrap(),
            "ignored\n"
        );
        assert_eq!(trashed.lock().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&snap_base);
    }

    #[test]
    fn checkpoint_serde_roundtrip_and_none_storage() {
        let mut cp = make_checkpoint(3, CheckpointStorage::None);
        cp.stats = UsageSnapshot {
            cost_usd: 0.125,
            input_tokens: 1000,
            output_tokens: 250,
            cache_read_tokens: 500,
            cache_write_tokens: 100,
        };
        let json = serde_json::to_string(&cp).unwrap();
        let parsed: TurnCheckpoint = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, cp);
        assert_eq!(restore_checkpoint_with_trash(&parsed, &|_| Ok(())).unwrap(), 0);
    }
}
