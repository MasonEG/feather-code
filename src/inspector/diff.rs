//! Capped diff text for one file or commit, including previews of untracked files.

use crate::git_ops::git_cmd;
use std::{io::Read, path::Path};
use super::snapshot::worktree_of;
use super::status::{bounded_stdout, cap_text, lossy_capped};
use super::types::{ChangeEntry, ChangesSnapshot};

pub(super) const MAX_DIFF_BYTES: usize = 256 * 1024;
pub(super) const MAX_UNTRACKED_BYTES: usize = 64 * 1024;
const MAX_UNTRACKED_LINES: usize = 400;
pub(super) const MAX_COMMIT_DIFF_BYTES: usize = 512 * 1024;
pub(super) const DIFF_NOT_LOADED: &str = "(diff not loaded yet: select the file to load it)\n";

/// `git show --stat --patch`, cut off at a fixed size. `hash` must already be validated.
pub(crate) fn show_commit_capped(root: &Path, hash: &str) -> Result<String, String> {
    let mut cmd = git_cmd(root);
    cmd.args(["show", "--stat", "--patch", hash]);
    let (bytes, code, cut) = bounded_stdout(cmd, MAX_COMMIT_DIFF_BYTES)
        .map_err(|e| format!("Failed to run git show: {e}"))?;
    if !cut && code != Some(0) {
        return Err(format!("git show failed for {hash}"));
    }
    Ok(lossy_capped(
        bytes,
        cut,
        "\n\n… (commit too large: the rest is not shown; use `git show` in a terminal) …\n",
    ))
}

pub(super) fn preview_untracked_file(abs_path: &Path, rel_path: &str) -> String {
    let fallback = || format!("(untracked file: {rel_path})\n");
    let Ok(meta) = std::fs::symlink_metadata(abs_path) else {
        return fallback();
    };
    // Never follow links or open devices: `/dev/zero` behind a link has no end.
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(abs_path).unwrap_or_default();
        return format!("(untracked link: {rel_path} -> {})\n", target.display());
    }
    if !meta.is_file() {
        return format!("(untracked, not a regular file: {rel_path})\n");
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(abs_path).and_then(|f| {
        f.take(MAX_UNTRACKED_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
    });
    if read.is_err() {
        return fallback();
    }
    if bytes.is_empty() {
        return format!("--- /dev/null\n+++ b/{rel_path}\n(empty file)\n");
    }
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return format!(
            "(binary untracked file: {rel_path}, {} bytes)\n",
            meta.len()
        );
    }
    let truncated = bytes.len() > MAX_UNTRACKED_BYTES;
    bytes.truncate(MAX_UNTRACKED_BYTES);
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().take(MAX_UNTRACKED_LINES).collect();
    let total_lines = text.lines().count();
    let mut out = format!(
        "--- /dev/null\n+++ b/{rel_path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if truncated || total_lines > MAX_UNTRACKED_LINES {
        out.push_str("… (untracked preview truncated) …\n");
    }
    out
}

pub(super) fn git_has_head(root: &Path) -> bool {
    git_cmd(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .is_ok_and(|o| o.status.success())
}

pub(super) fn run_git_diff(root: &Path, args: &[&str], rel_path: &str) -> String {
    let mut cmd = git_cmd(root);
    cmd.args(args).arg("--").arg(rel_path);
    match bounded_stdout(cmd, MAX_DIFF_BYTES) {
        Ok((bytes, code, cut)) if cut || matches!(code, Some(0 | 1)) => {
            lossy_capped(bytes, cut, "\n\n… (diff truncated) …\n")
        }
        _ => String::new(),
    }
}

pub(super) fn git_ref_exists(root: &Path, rev: &str) -> bool {
    let trimmed = rev.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return false;
    }
    git_cmd(root)
        .args(["rev-parse", "--verify", trimmed])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The diff preview of one changed file. `base` must be a verified ref.
pub(super) fn load_entry_diff(
    root: &Path,
    base: Option<&str>,
    has_head: bool,
    rel_path: &str,
    status_code: &str,
    is_untracked: bool,
) -> String {
    let abs_path = root.join(rel_path);
    if is_untracked {
        return preview_untracked_file(&abs_path, rel_path);
    }
    let diff = if let Some(base) = base {
        run_git_diff(root, &["diff", "--binary", base], rel_path)
    } else if has_head {
        let d = run_git_diff(root, &["diff", "--binary", "HEAD"], rel_path);
        if d.trim().is_empty() {
            run_git_diff(root, &["diff", "--binary", "--cached"], rel_path)
        } else {
            d
        }
    } else {
        let mut combined = run_git_diff(root, &["diff", "--binary", "--cached"], rel_path);
        let unstaged = run_git_diff(root, &["diff", "--binary"], rel_path);
        if !unstaged.trim().is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&unstaged);
        }
        if combined.trim().is_empty() {
            return preview_untracked_file(&abs_path, rel_path);
        }
        combined
    };
    if diff.trim().is_empty() {
        let against = if base.is_some() { "base" } else { "HEAD" };
        format!(
            "({} — no textual diff against {against}: {rel_path})\n",
            status_code.trim()
        )
    } else {
        cap_text(diff, MAX_DIFF_BYTES)
    }
}

/// An entry's diff, loading it now if the collector's budget skipped it.
pub(super) fn entry_diff_text(snap: &ChangesSnapshot, entry: &ChangeEntry) -> String {
    if entry.diff_text != DIFF_NOT_LOADED {
        return entry.diff_text.clone();
    }
    let base = worktree_of(&snap.worktrees, entry)
        .and_then(|w| w.base_oid.as_deref())
        .map(str::trim)
        .filter(|b| git_ref_exists(&entry.root, b));
    load_entry_diff(
        &entry.root,
        base,
        base.is_none() && git_has_head(&entry.root),
        &entry.rel_path,
        &entry.status_code,
        entry.is_untracked,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::tests_support::{git, repo_with, temp_repo_dir};

    #[cfg(unix)]
    #[test]
    fn untracked_previews_are_bounded_and_never_follow_links() {
        let dir = temp_repo_dir("preview");
        std::os::unix::fs::symlink("/dev/zero", dir.join("zero")).unwrap();
        let out = preview_untracked_file(&dir.join("zero"), "zero");
        assert_eq!(out, "(untracked link: zero -> /dev/zero)\n");

        std::fs::write(dir.join("secret"), "do not show\n").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("link")).unwrap();
        assert!(!preview_untracked_file(&dir.join("link"), "link").contains("do not show"));
        assert!(preview_untracked_file(&dir, "d").contains("not a regular file"));

        // Sparse and huge: reading it whole would take gigabytes of memory.
        let big = std::fs::File::create(dir.join("big")).unwrap();
        big.set_len(8 << 30).unwrap();
        let out = preview_untracked_file(&dir.join("big"), "big");
        assert!(out.contains("binary untracked file"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn huge_diffs_and_commits_are_cut_off() {
        let repo = repo_with("huge", &[("big.txt", "start\n")]);
        std::fs::write(repo.join("big.txt"), "line of text\n".repeat(100_000)).unwrap();
        let diff = run_git_diff(&repo, &["diff", "HEAD"], "big.txt");
        assert!(diff.len() < MAX_DIFF_BYTES + 100 && diff.ends_with("(diff truncated) …\n"));
        git(&repo, &["commit", "-qam", "big"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let shown = show_commit_capped(&repo, head.trim()).unwrap();
        assert!(shown.len() < MAX_COMMIT_DIFF_BYTES + 200);
        assert!(shown.contains("commit too large"));
        assert!(show_commit_capped(&repo, "0123456789").is_err());
        let _ = std::fs::remove_dir_all(&repo);
    }
}
