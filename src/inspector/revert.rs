//! Path containment, safe revert, and the stage/unstage choice for a status code.

use super::snapshot::worktree_of;
use super::types::{ChangeEntry, WorktreeInfo};
use crate::git_ops::git_has_head;
use crate::platform::RealPath;
use crate::{git_ops::git_cmd, sys};
use std::path::{Component, Path, PathBuf};

/// Validate that `rel_path` is strictly relative and resolves inside canonical `root`.
pub fn validate_path_inside_root(
    root: &Path,
    rel_path: &str,
) -> Result<(PathBuf, PathBuf), String> {
    if rel_path.is_empty() || rel_path.trim().is_empty() {
        return Err("Refusing empty file path".to_string());
    }
    if rel_path.contains('\0') {
        return Err("Refusing file path containing NUL".to_string());
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(format!("Refusing absolute path outside root: {rel_path}"));
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "Refusing path traversal outside repository root: {rel_path}"
                ));
            }
        }
    }
    let canon_root = root
        .real_path()
        .map_err(|e| format!("Invalid repository root {}: {e}", root.display()))?;
    let candidate = canon_root.join(rel);

    // Verify deepest existing ancestor is inside canonical root (prevents symlink parent escape).
    let mut probe = candidate.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(p) => probe = p,
            None => {
                return Err(format!(
                    "Path has no valid ancestor inside root: {}",
                    candidate.display()
                ));
            }
        }
    }
    let canon_ancestor = probe
        .real_path()
        .map_err(|e| format!("Failed to resolve path {}: {e}", probe.display()))?;
    if !canon_ancestor.starts_with(&canon_root) {
        return Err(format!(
            "Refusing to access path outside {}: {}",
            canon_root.display(),
            canon_ancestor.display()
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if !meta.file_type().is_symlink() {
            let canon_file = candidate
                .real_path()
                .map_err(|e| format!("Failed to resolve {}: {e}", candidate.display()))?;
            if !canon_file.starts_with(&canon_root) {
                return Err(format!(
                    "Refusing to access path outside {}: {}",
                    canon_root.display(),
                    canon_file.display()
                ));
            }
        }
    }
    Ok((canon_root, candidate))
}

/// Status codes git uses for unmerged (conflicted) paths.
pub(super) fn is_unmerged(status_code: &str) -> bool {
    matches!(status_code, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU")
}

pub(super) fn conflict_message(rel_path: &str) -> String {
    format!("{rel_path} has a merge conflict. Resolve it first, then try again.")
}

fn has_unmerged_stages(root: &Path, rel_path: &str) -> bool {
    git_cmd(root)
        .args(["ls-files", "-u", "--"])
        .arg(rel_path)
        .output()
        .is_ok_and(|o| !o.stdout.is_empty())
}

/// The path a staged rename moved `rel_path` from.
fn staged_rename_source(root: &Path, rel_path: &str) -> Option<String> {
    let out = git_cmd(root)
        .args(["diff", "--cached", "--name-status", "-z", "-M"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let mut tokens = out.stdout.split(|&b| b == 0);
    while let Some(status) = tokens.next() {
        let first = tokens.next()?;
        if matches!(status.first(), Some(b'R' | b'C')) {
            let second = tokens.next()?;
            if status.first() == Some(&b'R') && second == rel_path.as_bytes() {
                return String::from_utf8(first.to_vec()).ok();
            }
        }
    }
    None
}

fn run_git_write(root: &Path, args: &[&str], what: &str) -> Result<(), String> {
    let out = git_cmd(root)
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run git {what}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("git {what} failed: {stderr}"));
    }
    Ok(())
}

fn git_file_in_head(root: &Path, rel_path: &str) -> bool {
    git_cmd(root)
        .args(["cat-file", "-e"])
        .arg(format!("HEAD:{rel_path}"))
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Safely revert a changed file inside `root`.
/// - Validates path containment inside `root`.
/// - Conflicted (unmerged) paths are refused.
/// - Untracked (`??`): moves to Trash via `sys::trash`.
/// - Staged rename: restores the old path, unstages the new one and moves it to Trash.
/// - Staged-new (`A ` / `AM` / etc., or copy target not in `HEAD`): unstages (`git reset HEAD`
///   or `git rm --cached -f` when no `HEAD` exists) and moves to Trash via `sys::trash`.
/// - Tracked in `HEAD` (`M`, `D`, `MM`, etc.): restores index & worktree via `git checkout HEAD --`.
pub fn revert_changed_file(
    root: &Path,
    rel_path: &str,
    status_code: &str,
    is_untracked: bool,
) -> Result<(), String> {
    let (canon_root, abs_path) = validate_path_inside_root(root, rel_path)?;

    if is_untracked || status_code == "??" {
        if std::fs::symlink_metadata(&abs_path).is_ok() {
            sys::trash(&[abs_path])?;
        }
        return Ok(());
    }

    if is_unmerged(status_code) || has_unmerged_stages(&canon_root, rel_path) {
        return Err(conflict_message(rel_path));
    }

    let has_head = git_has_head(&canon_root);
    let old_path = if status_code.starts_with('R') && has_head {
        staged_rename_source(&canon_root, rel_path)
    } else {
        None
    };
    if let Some(old) = &old_path {
        let (_, old_abs) = validate_path_inside_root(&canon_root, old)?;
        // A case-only rename finds itself at the old name; that is not another file.
        let case_only =
            cfg!(any(windows, target_os = "macos")) && old.eq_ignore_ascii_case(rel_path);
        if !case_only && std::fs::symlink_metadata(&old_abs).is_ok() {
            return Err(format!(
                "Cannot restore {old}: another file is there now. Move it away first."
            ));
        }
    }

    let in_head = has_head && git_file_in_head(&canon_root, rel_path);
    let is_new_staged = old_path.is_some()
        || status_code.starts_with('A')
        || status_code == " A"
        || ((status_code.starts_with('R') || status_code.starts_with('C')) && !in_head);

    if is_new_staged {
        if has_head {
            run_git_write(
                &canon_root,
                &["reset", "-q", "HEAD", "--", rel_path],
                "unstage",
            )?;
        } else {
            run_git_write(
                &canon_root,
                &["rm", "--cached", "-f", "--", rel_path],
                "unstage",
            )?;
        }
        if let Some(old) = &old_path {
            // Resets the index and the file for the old path together.
            run_git_write(&canon_root, &["checkout", "HEAD", "--", old], "restore")?;
        }
        if std::fs::symlink_metadata(&abs_path).is_ok() {
            sys::trash(&[abs_path])?;
        }
        return Ok(());
    }

    if has_head {
        run_git_write(
            &canon_root,
            &["checkout", "HEAD", "--", rel_path],
            "checkout",
        )
    } else {
        run_git_write(&canon_root, &["checkout", "--", rel_path], "checkout")
    }
}

/// Revert is meaningless against a worktree with a base: its changes may be committed.
pub(super) fn revert_allowed(worktrees: &[WorktreeInfo], entry: &ChangeEntry) -> bool {
    entry.worktree_label.is_none()
        || worktree_of(worktrees, entry).is_some_and(|w| w.base_oid.is_none())
}

pub(super) fn revert_prompt(entry: &ChangeEntry) -> String {
    let question = if entry.is_untracked {
        "Move untracked file to Trash?"
    } else if entry.status_code.starts_with('A') {
        "Unstage and move newly added file to Trash?"
    } else if entry.status_code.starts_with('R') {
        "Undo this rename? The old file is restored and the new one goes to Trash."
    } else {
        "Revert uncommitted changes to this file?"
    };
    format!(
        "{question}\n\n{}\nin {}",
        entry.rel_path,
        entry.root.display()
    )
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum StageAction {
    Stage,
    StageRest,
    Unstage,
    Conflicted,
}

pub(super) fn stage_action(status_code: &str) -> StageAction {
    if is_unmerged(status_code) {
        StageAction::Conflicted
    } else if !is_entry_staged(status_code) {
        StageAction::Stage
    } else if status_code.as_bytes().get(1).is_some_and(|&y| y != b' ') {
        StageAction::StageRest
    } else {
        StageAction::Unstage
    }
}

/// Return `true` when git porcelain v1 `status_code` indicates staged index changes.
pub fn is_entry_staged(status_code: &str) -> bool {
    let Some(&x) = status_code.as_bytes().first() else {
        return false;
    };
    x != b' ' && x != b'?'
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::{
        attribution::AgentAttribution,
        snapshot::collect_changes_snapshot,
        tests_support::{entry, git, read, repo_with, temp_repo_dir},
        types::{ChangeEntry, WorktreeInfo},
    };
    use std::path::PathBuf;

    #[test]
    fn path_containment_rejects_traversal_and_outside_symlinks() {
        let base = temp_repo_dir("contain");
        let repo = base.join("repo");
        let outside = base.join("outside");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "nope").unwrap();

        for bad in [
            "",
            "   ",
            "../outside/secret.txt",
            "a/../../outside/secret.txt",
            "/etc/passwd",
            "a\0b",
        ] {
            assert!(
                validate_path_inside_root(&repo, bad).is_err(),
                "expected containment failure for {bad:?}"
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, repo.join("link_dir")).unwrap();
            assert!(validate_path_inside_root(&repo, "link_dir/secret.txt").is_err());
        }

        std::fs::write(repo.join("ok.txt"), "ok").unwrap();
        assert!(validate_path_inside_root(&repo, "ok.txt").is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn paths_with_glob_characters_touch_only_that_file() {
        let repo = repo_with(
            "glob",
            &[("[id].js", "a\n"), ("i.js", "b\n"), ("d.js", "c\n")],
        );
        for name in ["[id].js", "i.js", "d.js"] {
            std::fs::write(repo.join(name), format!("changed {name}\n")).unwrap();
        }
        let snap = collect_changes_snapshot(repo.to_str().unwrap(), &[], &AgentAttribution::new());
        let diff = &entry(&snap, "[id].js").diff_text;
        assert!(diff.contains("+changed [id].js"));
        assert!(!diff.contains("changed i.js"), "{diff}");

        revert_changed_file(&repo, "[id].js", " M", false).unwrap();
        assert_eq!(read(repo.join("[id].js")), "a\n");
        assert_eq!(read(repo.join("i.js")), "changed i.js\n");
        assert_eq!(read(repo.join("d.js")), "changed d.js\n");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn reverting_a_staged_rename_restores_the_old_path() {
        let repo = repo_with("rename", &[("old.txt", "one\ntwo\nthree\n")]);
        git(&repo, &["mv", "old.txt", "new.txt"]);
        // Trash may be unavailable for temp dirs; git state must be restored either way.
        let _ = revert_changed_file(&repo, "new.txt", "R ", false);
        assert_eq!(read(repo.join("old.txt")), "one\ntwo\nthree\n");
        let status = git(&repo, &["status", "--porcelain"]);
        assert!(
            status.lines().all(|l| l.starts_with("??")),
            "index should match HEAD: {status}"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn reverting_a_rename_refuses_to_overwrite_a_new_file_at_the_old_path() {
        let repo = repo_with("rename-clash", &[("old.txt", "one\ntwo\nthree\n")]);
        git(&repo, &["mv", "old.txt", "new.txt"]);
        std::fs::write(repo.join("old.txt"), "unrelated\n").unwrap();
        assert!(revert_changed_file(&repo, "new.txt", "R ", false).is_err());
        assert_eq!(read(repo.join("old.txt")), "unrelated\n");
        assert!(repo.join("new.txt").exists());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn conflicted_files_are_refused_and_left_alone() {
        let repo = repo_with("conflict", &[("f.txt", "base\n")]);
        git(&repo, &["checkout", "-q", "-b", "side"]);
        std::fs::write(repo.join("f.txt"), "side\n").unwrap();
        git(&repo, &["commit", "-qam", "side"]);
        git(&repo, &["checkout", "-q", "-"]);
        std::fs::write(repo.join("f.txt"), "main\n").unwrap();
        git(&repo, &["commit", "-qam", "main"]);
        let merged = crate::platform::command("git")
            .arg("-C")
            .arg(&repo)
            .args(["merge", "side"])
            .output()
            .unwrap();
        assert!(!merged.status.success());
        let before = read(repo.join("f.txt"));
        // Also refused when the caller's status code is stale.
        for code in ["UU", " M"] {
            let err = revert_changed_file(&repo, "f.txt", code, false).unwrap_err();
            assert!(err.contains("merge conflict"), "{err}");
        }
        assert_eq!(read(repo.join("f.txt")), before);
        assert_eq!(stage_action("UU"), StageAction::Conflicted);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn partially_staged_files_can_stage_the_rest() {
        assert_eq!(stage_action("MM"), StageAction::StageRest);
        assert_eq!(stage_action("AM"), StageAction::StageRest);
        assert_eq!(stage_action("M "), StageAction::Unstage);
        assert_eq!(stage_action(" M"), StageAction::Stage);
        assert_eq!(stage_action("??"), StageAction::Stage);
    }

    #[test]
    fn revert_is_off_for_worktrees_with_a_base_and_the_prompt_names_the_root() {
        let entry = ChangeEntry {
            status_code: " M".into(),
            rel_path: "src/a.rs".into(),
            root: PathBuf::from("/w/one"),
            worktree_label: Some("worker".into()),
            ..Default::default()
        };
        let mut wt = WorktreeInfo {
            worktree_path: "/w/one".into(),
            base_oid: Some("abc".into()),
            ..Default::default()
        };
        assert!(!revert_allowed(std::slice::from_ref(&wt), &entry));
        wt.base_oid = None;
        assert!(revert_allowed(std::slice::from_ref(&wt), &entry));
        let main = ChangeEntry {
            worktree_label: None,
            ..entry.clone()
        };
        assert!(revert_allowed(&[], &main));
        let prompt = revert_prompt(&main);
        assert!(prompt.contains("src/a.rs\nin /w/one"), "{prompt}");
    }
}
