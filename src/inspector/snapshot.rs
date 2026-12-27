//! Collects changed files and their diffs for the repository and its worktrees.

use super::attribution::AgentAttribution;
use super::diff::{git_ref_exists, load_entry_diff, DIFF_NOT_LOADED, MAX_DIFF_BYTES};
use super::status::{cap_text, parse_git_status_porcelain, ParsedStatusLine};
use super::types::{Blocked, ChangeEntry, ChangesSnapshot, WorktreeInfo};
use crate::git_ops::git_cmd;
use crate::git_ops::git_has_head;
use crate::platform::RealPath;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

/// Changed files listed per repository or worktree; the rest are only counted.
pub(super) const MAX_CHANGE_ENTRIES: usize = 500;
/// Diff text loaded up front per snapshot; later entries load theirs when selected.
pub(super) const MAX_TOTAL_DIFF_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn worktree_of<'a>(
    worktrees: &'a [WorktreeInfo],
    entry: &ChangeEntry,
) -> Option<&'a WorktreeInfo> {
    entry.worktree_label.as_ref()?;
    worktrees
        .iter()
        .find(|w| Path::new(&w.worktree_path) == entry.root)
}

fn parse_diff_name_status_z(bytes: &[u8]) -> Vec<(String, String)> {
    let tokens: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let status = &tokens[i];
        if status.starts_with('R') || status.starts_with('C') {
            if i + 2 < tokens.len() {
                out.push((status.clone(), tokens[i + 2].clone()));
                i += 3;
                continue;
            }
        } else if i + 1 < tokens.len() {
            out.push((status.clone(), tokens[i + 1].clone()));
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

/// Returns how many changed files were left out of `entries_out`.
fn collect_root_changes(
    root: &Path,
    wt_label: Option<&str>,
    base_oid: Option<&str>,
    attribution: &AgentAttribution,
    entries_out: &mut Vec<ChangeEntry>,
    full_diff_out: &mut String,
    diff_budget: &mut usize,
) -> Result<usize, String> {
    let status_out = git_cmd(root)
        .args(["status", "--porcelain=v1", "-uall"])
        .output()
        .map_err(|e| format!("Failed to run git status: {e}"))?;
    if !status_out.status.success() {
        let stderr = String::from_utf8_lossy(&status_out.stderr)
            .trim()
            .to_string();
        return Err(if stderr.is_empty() {
            format!("git status failed for {}", root.display())
        } else {
            stderr
        });
    }

    let mut parsed = parse_git_status_porcelain(&String::from_utf8_lossy(&status_out.stdout));
    let mut base = base_oid.map(str::trim).filter(|s| git_ref_exists(root, s));

    // Against a base, committed changes count too, so the file list comes from `git diff`.
    if let Some(rev) = base {
        let ns_out = git_cmd(root)
            .args(["diff", "--name-status", "-z", rev])
            .output()
            .map_err(|e| format!("Failed to run git diff --name-status: {e}"))?;
        if ns_out.status.success() {
            let status_map: HashMap<String, String> = parsed
                .iter()
                .filter(|p| !p.is_untracked)
                .map(|p| (p.rel_path.clone(), p.status_code.clone()))
                .collect();
            let untracked: Vec<ParsedStatusLine> =
                parsed.drain(..).filter(|p| p.is_untracked).collect();
            parsed = parse_diff_name_status_z(&ns_out.stdout)
                .into_iter()
                .map(|(raw_status, rel_path)| {
                    let status_code = status_map.get(&rel_path).cloned().unwrap_or_else(|| {
                        format!("{} ", raw_status.chars().next().unwrap_or('M'))
                    });
                    ParsedStatusLine {
                        status_code,
                        rel_path,
                        old_path: None,
                        is_untracked: false,
                    }
                })
                .chain(untracked)
                .collect();
        } else {
            base = None;
        }
    }

    let omitted = parsed.len().saturating_sub(MAX_CHANGE_ENTRIES);
    parsed.truncate(MAX_CHANGE_ENTRIES);

    let has_head = base.is_none() && git_has_head(root);
    for item in parsed {
        let abs_path = root.join(&item.rel_path);
        let diff_text = if *diff_budget == 0 {
            DIFF_NOT_LOADED.to_string()
        } else {
            let text = load_entry_diff(
                root,
                base,
                has_head,
                &item.rel_path,
                &item.status_code,
                item.is_untracked,
            );
            *diff_budget = diff_budget.saturating_sub(text.len());
            text
        };

        let attr = attribution.attribute(&abs_path, wt_label);
        if diff_text != DIFF_NOT_LOADED {
            if !full_diff_out.is_empty() && !full_diff_out.ends_with('\n') {
                full_diff_out.push('\n');
            }
            if let Some(lbl) = wt_label {
                full_diff_out.push_str(&format!("=== [{lbl}] {} ===\n", item.rel_path));
            }
            full_diff_out.push_str(&diff_text);
        }

        entries_out.push(ChangeEntry {
            status_code: item.status_code,
            rel_path: item.rel_path,
            abs_path,
            root: root.to_path_buf(),
            worktree_label: wt_label.map(String::from),
            attribution: attr,
            diff_text,
            is_untracked: item.is_untracked,
        });
    }
    Ok(omitted)
}

#[cfg(test)]
/// Collect git status + per-file/full diffs for `cwd` and any isolated worktrees.
pub fn collect_changes_snapshot(
    cwd: &str,
    worktrees: &[(String, PathBuf)],
    attribution: &AgentAttribution,
) -> ChangesSnapshot {
    let converted: Vec<(String, String, PathBuf, Option<String>)> = worktrees
        .iter()
        .map(|(label, path)| (label.clone(), label.clone(), path.clone(), None))
        .collect();
    collect_changes_snapshot_with_base(cwd, &converted, attribution)
}

/// The repository that `cwd` is in, or what is missing and git's own words for it.
fn find_repository(cwd: &Path) -> Result<PathBuf, (Blocked, String)> {
    if !cwd.is_dir() {
        let text = format!("The folder {} does not exist.", cwd.display());
        return Err((Blocked::NoFolder, text));
    }
    let out = git_cmd(cwd)
        // The answer is read below, so it has to be in English.
        .env("LC_ALL", "C")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| {
            let why = if e.kind() == std::io::ErrorKind::NotFound {
                Blocked::NoGit
            } else {
                Blocked::Refused
            };
            (why, format!("Failed to run git: {e}"))
        })?;
    if out.status.success() {
        return Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()));
    }
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    // Without "(or any", a `.git` file points to a repository that is gone. A new one would not mend that.
    Err(if said.contains("not a git repository (or any") {
        let text = "This folder is not in a git repository.";
        (Blocked::NoRepository, text.to_string())
    } else if said.is_empty() {
        let text = format!("git rev-parse failed with {}", out.status);
        (Blocked::Refused, text)
    } else {
        (Blocked::Refused, said)
    })
}

/// Collect git status + per-file/full diffs for `cwd` and isolated worktrees,
/// diffing each worktree against `base_oid` (with `--binary`) when present.
/// Each tuple in `worktrees` is `(id, label, worktree_path, base_oid)`.
pub fn collect_changes_snapshot_with_base(
    cwd: &str,
    worktrees: &[(String, String, PathBuf, Option<String>)],
    attribution: &AgentAttribution,
) -> ChangesSnapshot {
    let trimmed_cwd = cwd.trim();
    if trimmed_cwd.is_empty() {
        return ChangesSnapshot {
            cwd: String::new(),
            entries: Vec::new(),
            full_diff: String::new(),
            error: Some("No working folder set.".to_string()),
            refreshed_label: "—".to_string(),
            blocked: Some(Blocked::NoFolder),
            ..Default::default()
        };
    }

    let mut seen_roots: HashSet<PathBuf> = HashSet::new();
    let mut main_error: Option<String> = None;
    let mut main_repo_root: Option<PathBuf> = None;

    let mut blocked = None;
    match find_repository(Path::new(trimmed_cwd)) {
        Ok(repo_root) => {
            let canon = repo_root.real_path().unwrap_or(repo_root);
            seen_roots.insert(canon.clone());
            main_repo_root = Some(canon);
        }
        Err((why, text)) => {
            blocked = Some(why);
            main_error = Some(text);
        }
    }

    let mut wt_targets: Vec<(String, String, PathBuf, Option<String>)> = Vec::new();
    for (id, label, wt_path, base_oid) in worktrees {
        if !wt_path.is_dir() {
            continue;
        }
        let canon = wt_path.real_path().unwrap_or_else(|_| wt_path.clone());
        if seen_roots.insert(canon.clone()) {
            wt_targets.push((id.clone(), label.clone(), canon, base_oid.clone()));
        }
    }

    if main_repo_root.is_none() && wt_targets.is_empty() {
        return ChangesSnapshot {
            cwd: trimmed_cwd.to_string(),
            entries: Vec::new(),
            full_diff: String::new(),
            error: main_error,
            refreshed_label: "Error".to_string(),
            blocked,
            ..Default::default()
        };
    }

    let mut entries = Vec::new();
    let mut full_diff = String::new();
    let mut worktree_infos = Vec::new();
    let mut diff_budget = MAX_TOTAL_DIFF_BYTES;
    let mut hidden = 0usize;

    if let Some(ref root) = main_repo_root {
        match collect_root_changes(
            root,
            None,
            None,
            attribution,
            &mut entries,
            &mut full_diff,
            &mut diff_budget,
        ) {
            Ok(omitted) => hidden += omitted,
            Err(err) => {
                main_error.get_or_insert(err);
            }
        }
    }

    let fallback_repo_root = main_repo_root
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| trimmed_cwd.to_string());

    for (id, label, wt_root, base_oid) in wt_targets {
        let before = entries.len();
        let omitted = match collect_root_changes(
            &wt_root,
            Some(label.as_str()),
            base_oid.as_deref(),
            attribution,
            &mut entries,
            &mut full_diff,
            &mut diff_budget,
        ) {
            Ok(omitted) => omitted,
            Err(err) => {
                main_error.get_or_insert(err);
                0
            }
        };
        hidden += omitted;
        let changed_count = entries.len().saturating_sub(before) + omitted;
        worktree_infos.push(WorktreeInfo {
            id,
            label,
            repo_root: fallback_repo_root.clone(),
            worktree_path: wt_root.to_string_lossy().into_owned(),
            base_oid,
            changed_count,
        });
    }

    let mut full_diff = cap_text(full_diff, MAX_DIFF_BYTES * 2);
    if hidden > 0 {
        full_diff.insert_str(0, &format!("… {hidden} more changed files not shown …\n"));
    }

    let refreshed_label = if hidden > 0 {
        format!(
            "{} changed files shown, {hidden} more not shown",
            entries.len()
        )
    } else if entries.is_empty() {
        "Clean".to_string()
    } else if entries.len() == 1 {
        "1 changed file".to_string()
    } else {
        format!("{} changed files", entries.len())
    };

    let no_entries = entries.is_empty();
    ChangesSnapshot {
        cwd: trimmed_cwd.to_string(),
        entries,
        full_diff,
        error: if no_entries { main_error } else { None },
        refreshed_label,
        worktrees: worktree_infos,
        push: main_repo_root
            .as_deref()
            .and_then(crate::git_push::push_state),
        blocked,
        loading: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::{
        diff::entry_diff_text,
        diff::MAX_UNTRACKED_BYTES,
        revert::revert_changed_file,
        tests_support::{git, repo_with, temp_repo_dir},
    };

    #[test]
    fn a_folder_without_a_repository_says_so_until_one_is_made() {
        let dir = temp_repo_dir("blocked");
        let look = |d: &Path| {
            let none = AgentAttribution::new();
            collect_changes_snapshot_with_base(&d.to_string_lossy(), &[], &none)
        };
        assert_eq!(look(Path::new("")).blocked, Some(Blocked::NoFolder));
        let gone = look(&dir.join("gone"));
        assert_eq!(gone.blocked, Some(Blocked::NoFolder));

        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let snap = look(&dir);
        assert_eq!(snap.blocked, Some(Blocked::NoRepository));
        assert!(!snap.error.unwrap().contains("fatal"));

        crate::git_ops::init_repository(&dir).unwrap();
        let snap = look(&dir);
        assert_eq!((snap.blocked, snap.error), (None, None));
        assert_eq!(snap.entries.len(), 1);
        assert!(snap.entries[0].is_untracked);

        // Another repository would not mend a link to one that is gone.
        let link = dir.join("link");
        std::fs::create_dir(&link).unwrap();
        std::fs::write(link.join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
        assert_eq!(look(&link).blocked, Some(Blocked::Refused));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_snapshot_and_revert_tracked_staged_new_and_worktree() {
        let base = temp_repo_dir("git");
        let repo = base.join("repo");
        let wt = base.join("wt-worker");
        let trash_data = base.join("xdg-data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&trash_data).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);
        std::fs::write(repo.join("tracked.txt"), "hello\n").unwrap();
        git(&repo, &["add", "tracked.txt"]);
        git(&repo, &["commit", "-m", "initial"]);

        // Add worktree and make a change inside it
        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
        );
        std::fs::write(wt.join("tracked.txt"), "hello from worktree\n").unwrap();

        // Main repo changes: modified tracked, staged-new, and untracked
        std::fs::write(repo.join("tracked.txt"), "hello modified\n").unwrap();
        std::fs::write(repo.join("staged_new.txt"), "brand new staged\n").unwrap();
        git(&repo, &["add", "staged_new.txt"]);
        std::fs::write(repo.join("untracked file.txt"), "untracked content\n").unwrap();

        let mut attr = AgentAttribution::new();
        attr.record("Main", "tracked.txt", repo.to_str().unwrap());
        attr.record("Main", "staged_new.txt", repo.to_str().unwrap());

        let snap = collect_changes_snapshot(
            repo.to_str().unwrap(),
            &[("worker#1".to_string(), wt.clone())],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.entries.len(), 4);

        let main_tracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "tracked.txt" && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_tracked.attribution, "Main");
        assert!(main_tracked.diff_text.contains("-hello"));
        assert!(main_tracked.diff_text.contains("+hello modified"));

        let staged_new = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "staged_new.txt")
            .unwrap();
        assert_eq!(staged_new.status_code, "A ");
        assert!(!staged_new.is_untracked);
        assert!(staged_new.diff_text.contains("+brand new staged"));

        let untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "untracked file.txt")
            .unwrap();
        assert!(untracked.is_untracked);
        assert!(untracked.diff_text.contains("+untracked content"));

        let wt_entry = snap
            .entries
            .iter()
            .find(|e| e.worktree_label.as_deref() == Some("worker#1"))
            .unwrap();
        assert_eq!(wt_entry.attribution, "worker#1");
        assert!(wt_entry.diff_text.contains("+hello from worktree"));

        // Revert tracked file
        revert_changed_file(&repo, "tracked.txt", " M", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "hello\n"
        );

        // Revert staged-new (if gio trash works in this environment; verify unstage regardless)
        let staged_res = revert_changed_file(&repo, "staged_new.txt", "A ", false);
        if staged_res.is_ok() {
            assert!(!repo.join("staged_new.txt").exists());
        }
        // Revert untracked (if gio trash works in this environment)
        let untracked_res = revert_changed_file(&repo, "untracked file.txt", "??", true);
        if untracked_res.is_ok() {
            assert!(!repo.join("untracked file.txt").exists());
        }

        // Cleanup worktree before removing temp dir
        git(
            &repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn changes_snapshot_and_revert_spaces_utf8_staged_new_and_worktree_end_to_end() {
        let base = temp_repo_dir("git-utf8");
        let repo = base.join("repo");
        let wt = base.join("wt-utf8");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(repo.join("notes")).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);

        let tracked_rel = "docs/café notes (v1).md";
        std::fs::write(repo.join(tracked_rel), "initial line\n").unwrap();
        git(&repo, &["add", tracked_rel]);
        git(&repo, &["commit", "-m", "initial utf8"]);

        // Worktree with modified tracked, staged-new, and untracked files
        git(
            &repo,
            &["worktree", "add", "--detach", wt.to_str().unwrap(), "HEAD"],
        );
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::create_dir_all(wt.join("notes")).unwrap();
        std::fs::write(wt.join(tracked_rel), "worktree edited line\n").unwrap();
        std::fs::write(wt.join("src/wt staged — α.rs"), "pub fn alpha() {}\n").unwrap();
        git(&wt, &["add", "src/wt staged — α.rs"]);
        std::fs::write(wt.join("notes/wt untracked.txt"), "wt scratch\n").unwrap();

        // Main repo: modified tracked, staged-new, untracked with spaces + UTF-8
        let staged_rel = "src/new module α.rs";
        let untracked_rel = "notes/todo item — β.txt";
        std::fs::write(repo.join(tracked_rel), "main edited line\n").unwrap();
        std::fs::write(repo.join(staged_rel), "pub fn beta() {}\n").unwrap();
        git(&repo, &["add", staged_rel]);
        std::fs::write(repo.join(untracked_rel), "buy coffee\n").unwrap();

        let attr = AgentAttribution::new();
        let snap = collect_changes_snapshot(
            repo.to_str().unwrap(),
            &[("worker-wt".to_string(), wt.clone())],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.entries.len(), 6);

        let main_mod = snap
            .entries
            .iter()
            .find(|e| e.rel_path == tracked_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_mod.status_code, " M");
        assert!(main_mod.diff_text.contains("+main edited line"));

        let main_staged = snap
            .entries
            .iter()
            .find(|e| e.rel_path == staged_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_staged.status_code, "A ");
        assert!(main_staged.diff_text.contains("+pub fn beta() {}"));

        let main_untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == untracked_rel && e.worktree_label.is_none())
            .unwrap();
        assert_eq!(main_untracked.status_code, "??");
        assert!(main_untracked.is_untracked);
        assert!(main_untracked.diff_text.contains("+buy coffee"));

        let wt_staged = snap
            .entries
            .iter()
            .find(|e| {
                e.rel_path == "src/wt staged — α.rs"
                    && e.worktree_label.as_deref() == Some("worker-wt")
            })
            .unwrap();
        assert_eq!(wt_staged.status_code, "A ");
        assert!(wt_staged.diff_text.contains("+pub fn alpha() {}"));

        let wt_untracked = snap
            .entries
            .iter()
            .find(|e| {
                e.rel_path == "notes/wt untracked.txt"
                    && e.worktree_label.as_deref() == Some("worker-wt")
            })
            .unwrap();
        assert!(wt_untracked.is_untracked);

        // Traversal rejection on revert_changed_file
        assert!(revert_changed_file(&repo, "../outside.txt", " M", false).is_err());
        assert!(revert_changed_file(&repo, "/etc/passwd", " M", false).is_err());

        // Revert tracked file with spaces + UTF-8
        revert_changed_file(&repo, tracked_rel, " M", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.join(tracked_rel)).unwrap(),
            "initial line\n"
        );

        // Revert staged-new file with spaces + UTF-8: verify index is unstaged even if gio trash fails on tmpfs
        let _ = revert_changed_file(&repo, staged_rel, "A ", false);
        let status_after = git(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "status",
                "--porcelain=v1",
                "-uall",
            ],
        );
        assert!(
            !status_after
                .lines()
                .any(|l| l.starts_with("A ") && l.contains(staged_rel)),
            "staged-new file should be unstaged from index, got:\n{status_after}"
        );

        git(
            &repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn collect_changes_snapshot_with_base_tracks_worktree_commits_binary_and_untracked() {
        let base = temp_repo_dir("wt-base");
        let repo = base.join("repo");
        let wt = base.join("wt-impl");
        std::fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test User"]);
        std::fs::write(repo.join("lib.rs"), "pub fn v1() {}\n").unwrap();
        std::fs::write(repo.join("blob.bin"), [1u8, 2, 3, 4]).unwrap();
        git(&repo, &["add", "lib.rs", "blob.bin"]);
        git(&repo, &["commit", "-m", "base"]);
        let base_oid = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

        git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                wt.to_str().unwrap(),
                &base_oid,
            ],
        );

        // Committed edit inside detached worktree (only visible when diffing against base_oid)
        std::fs::write(wt.join("lib.rs"), "pub fn v2() {}\n").unwrap();
        git(&wt, &["add", "lib.rs"]);
        git(&wt, &["commit", "-m", "subagent committed change"]);

        // Uncommitted binary edit + untracked UTF-8 file
        std::fs::write(wt.join("blob.bin"), [0u8, 255, 254, 9]).unwrap();
        std::fs::write(wt.join("notes — α.txt"), "new note\n").unwrap();

        let attr = AgentAttribution::new();
        let snap = collect_changes_snapshot_with_base(
            repo.to_str().unwrap(),
            &[(
                "sub-1".to_string(),
                "implementer#1".to_string(),
                wt.clone(),
                Some(base_oid.clone()),
            )],
            &attr,
        );
        assert!(snap.error.is_none());
        assert_eq!(snap.worktrees.len(), 1);
        assert_eq!(snap.worktrees[0].id, "sub-1");
        assert_eq!(snap.worktrees[0].label, "implementer#1");
        assert_eq!(
            snap.worktrees[0].base_oid.as_deref(),
            Some(base_oid.as_str())
        );
        assert_eq!(snap.worktrees[0].changed_count, 3);

        let committed = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "lib.rs")
            .unwrap();
        assert_eq!(committed.worktree_label.as_deref(), Some("implementer#1"));
        assert_eq!(committed.attribution, "implementer#1");
        assert!(committed.diff_text.contains("+pub fn v2() {}"));

        let bin_entry = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "blob.bin")
            .unwrap();
        assert!(bin_entry.diff_text.contains("GIT binary patch"));

        let untracked = snap
            .entries
            .iter()
            .find(|e| e.rel_path == "notes — α.txt")
            .unwrap();
        assert!(untracked.is_untracked);
        assert!(untracked.diff_text.contains("+new note"));

        git(
            &repo,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn snapshot_caps_entries_and_loads_later_diffs_on_demand() {
        let repo = repo_with("many", &[]);
        let body = format!("{}\n", "x".repeat(200)).repeat(400);
        let extra = 7;
        for i in 0..MAX_CHANGE_ENTRIES + extra {
            std::fs::write(repo.join(format!("f{i:04}.txt")), &body).unwrap();
        }
        let snap = collect_changes_snapshot(repo.to_str().unwrap(), &[], &AgentAttribution::new());
        assert_eq!(snap.entries.len(), MAX_CHANGE_ENTRIES);
        assert!(snap.refreshed_label.contains("7 more not shown"));
        assert!(snap.full_diff.starts_with("… 7 more changed files"));
        let loaded: usize = snap
            .entries
            .iter()
            .filter(|e| e.diff_text != DIFF_NOT_LOADED)
            .map(|e| e.diff_text.len())
            .sum();
        assert!(loaded <= MAX_TOTAL_DIFF_BYTES + MAX_UNTRACKED_BYTES * 2);
        let last = snap.entries.last().unwrap();
        assert_eq!(last.diff_text, DIFF_NOT_LOADED);
        assert!(entry_diff_text(&snap, last).contains("+xxxx"));
        let _ = std::fs::remove_dir_all(&repo);
    }
}
