//! Subagent git worktrees that outlive their tab. Automatic cleanup removes a worktree only when git proves it
//! holds nothing that is not already in the repository; anything else stays on disk. Each worktree has one small
//! JSON record next to the worktree folder, written before its agent starts, so it can be found after a crash.

use crate::git_ops::git_cmd;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub path: String,
    /// The repository's common git directory. It outlives the checkout the worktree was made from, which for a
    /// nested subagent is itself a worktree.
    pub git_dir: String,
    pub base_oid: Option<String>,
    pub label: String,
    pub created_secs: u64,
    /// The app process using the worktree, with its start time so a reused pid is not mistaken for it.
    pub pid: u32,
    pub pid_start: u64,
    /// Set once the owning tab has closed and left the worktree behind.
    pub kept: bool,
    pub reason: String,
}

/// `$XDG_DATA_HOME/feather-code/worktrees`, by default under `~/.local/share`.
pub fn default_base() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::backends::home().join(".local").join("share"))
        .join("feather-code")
        .join("worktrees")
}

fn records_dir(base: &Path) -> PathBuf {
    base.with_file_name("worktree-records")
}

fn record_path(base: &Path, worktree: &str) -> Option<PathBuf> {
    let name = Path::new(worktree).file_name()?.to_string_lossy();
    Some(records_dir(base).join(format!("{name}.json")))
}

fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may contain spaces, so count fields after its closing parenthesis.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_cmd(dir)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("git {} failed", args[0])
        } else {
            err
        })
    }
}

fn common_dir(worktree: &Path) -> Option<String> {
    git(
        worktree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()
    .filter(|s| !s.is_empty())
}

/// Claims a folder name under `base` that nothing uses yet. An existing folder may hold kept work, so it is
/// never reused.
pub fn claim_dir(base: &Path, name: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(base)
        .map_err(|e| format!("Failed to create worktree base {}: {e}", base.display()))?;
    for n in 1..1000 {
        let dir = base.join(if n == 1 {
            name.to_string()
        } else {
            format!("{name}-{n}")
        });
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("Failed to create worktree {}: {e}", dir.display())),
        }
    }
    Err(format!(
        "No free worktree name for {name} in {}",
        base.display()
    ))
}

fn save(base: &Path, rec: &Record) -> Result<(), String> {
    let path = record_path(base, &rec.path).ok_or("worktree path has no name")?;
    let data = serde_json::to_vec_pretty(rec).map_err(|e| e.to_string())?;
    crate::sys::write_atomic(&path, &data)
}

fn forget(base: &Path, worktree: &str) {
    if let Some(p) = record_path(base, worktree) {
        let _ = std::fs::remove_file(p);
    }
}

/// Records a new worktree as in use by this process.
pub fn register(
    base: &Path,
    path: &str,
    base_oid: Option<String>,
    label: &str,
) -> Result<Record, String> {
    let pid = std::process::id();
    let rec = Record {
        path: path.to_string(),
        git_dir: common_dir(Path::new(path)).unwrap_or_default(),
        base_oid,
        label: label.to_string(),
        created_secs: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        pid,
        pid_start: process_start(pid).unwrap_or(0),
        ..Default::default()
    };
    save(base, &rec)?;
    Ok(rec)
}

/// Worktrees no running tab is using: left behind on close, or by an app that crashed. Oldest first.
pub fn list(base: &Path) -> Vec<Record> {
    let Ok(dir) = std::fs::read_dir(records_dir(base)) else {
        return Vec::new();
    };
    let mut out: Vec<Record> = dir
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok())
        .filter(|r: &Record| r.kept || process_start(r.pid) != Some(r.pid_start))
        .filter(|r| {
            let there = Path::new(&r.path).is_dir();
            if !there {
                forget(base, &r.path);
            }
            there
        })
        .collect();
    out.sort_by(|a, b| (a.created_secs, &a.path).cmp(&(b.created_secs, &b.path)));
    out
}

/// Whether a git-ignored path is build output or a cache that its tool can make again.
fn is_regenerable(path: &str) -> bool {
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/').any(|part| {
        matches!(
            part,
            "target"
                | "node_modules"
                | "__pycache__"
                | ".venv"
                | "venv"
                | "dist"
                | "build"
                | ".cache"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | ".tox"
                | ".nox"
                | ".gradle"
                | ".next"
                | ".nuxt"
                | ".svelte-kit"
                | ".turbo"
                | ".parcel-cache"
                | "CMakeFiles"
                | ".eggs"
        ) || part.ends_with(".egg-info")
    }) || name == ".DS_Store"
        || name.ends_with(".pyc")
}

/// Ok only when the worktree provably holds nothing of its own; otherwise why it must stay. Git's own
/// `worktree remove` deletes ignored files without a word, so an agent's .env or report is looked for here.
fn check_clean(worktree: &Path, base_oid: Option<&str>) -> Result<(), String> {
    let unreadable = |e: String| format!("git could not check it: {e}");
    // Without its .git file, git would answer for whatever repository encloses the folder.
    let top = git(worktree, &["rev-parse", "--show-toplevel"]).map_err(unreadable)?;
    if Path::new(&top).canonicalize().ok() != worktree.canonicalize().ok() {
        return Err("it is no longer a git worktree".into());
    }
    let status = git(
        worktree,
        &[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--ignored=matching",
            "--ignore-submodules=none",
        ],
    )
    .map_err(unreadable)?;
    let mut ignored = Vec::new();
    for entry in status.split('\0').filter(|e| !e.is_empty()) {
        match entry.strip_prefix("!! ") {
            Some(path) if is_regenerable(path) => {}
            Some(path) => ignored.push(path),
            None => return Err("it has uncommitted changes".into()),
        }
    }
    if let Some(first) = ignored.first() {
        let more = match ignored.len() - 1 {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        return Err(format!("it has files that git ignores: {first}{more}"));
    }
    let base = base_oid.ok_or("its starting commit is unknown")?;
    if git(worktree, &["rev-parse", "--verify", "HEAD"]).map_err(unreadable)? != base {
        return Err("it has new commits".into());
    }
    // Commits made and then checked out of are only in this worktree's own reflog.
    let visited = git(worktree, &["log", "-g", "--format=%H", "HEAD"]).map_err(unreadable)?;
    if visited.lines().any(|oid| oid != base) {
        return Err("it has new commits".into());
    }
    Ok(())
}

/// Waits until every process group in `pids` has ended. False if one is still alive at `deadline`.
pub fn wait_for_exit(pids: &[u32], deadline: Instant) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let alive = |pid: u32| {
        // Signal 0 only checks; a permission error still means the group exists.
        pid > 1
            && (unsafe { kill(-(pid as i32), 0) } == 0
                || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied)
    };
    while pids.iter().any(|p| alive(*p)) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Automatic cleanup: removes the worktree if it is provably clean, else marks it kept and returns its record.
/// `busy` means its agent may still be writing.
pub fn release(base: &Path, mut rec: Record, busy: bool) -> Option<Record> {
    let path = PathBuf::from(&rec.path);
    if !path.exists() {
        forget(base, &rec.path);
        return None;
    }
    let result = if busy {
        Err("its agent was still running".to_string())
    } else {
        // No --force: git repeats the check itself and refuses if something changed in between.
        check_clean(&path, rec.base_oid.as_deref()).and_then(|()| {
            git(Path::new(&rec.git_dir), &["worktree", "remove", &rec.path]).map(|_| ())
        })
    };
    match result {
        Ok(()) => {
            forget(base, &rec.path);
            None
        }
        Err(reason) => {
            rec.kept = true;
            rec.reason = reason;
            if let Err(e) = save(base, &rec) {
                eprintln!("warning: cannot record kept worktree {}: {e}", rec.path);
            }
            Some(rec)
        }
    }
}

/// Deletes a worktree and everything in it. Only for an explicit Discard by the user.
pub fn discard(base: &Path, rec: &Record) -> Result<(), String> {
    let path = Path::new(&rec.path);
    if path.exists() {
        let git_dir = if rec.git_dir.is_empty() {
            common_dir(path).unwrap_or_default()
        } else {
            rec.git_dir.clone()
        };
        if Path::new(&git_dir).is_dir() {
            crate::git_ops::discard_worktree(Path::new(&git_dir), path)?;
        } else {
            // The repository is gone, so only the folder is left. Records are plain files: never follow one
            // out of our own folder.
            let ours = path.parent().and_then(|p| p.canonicalize().ok());
            if ours.is_none() || ours != base.canonicalize().ok() {
                return Err(format!(
                    "{} is not in the worktree folder; delete it yourself",
                    rec.path
                ));
            }
            std::fs::remove_dir_all(path)
                .map_err(|e| format!("Failed to remove {}: {e}", rec.path))?;
        }
    }
    forget(base, &rec.path);
    Ok(())
}

/// What the user is told when closing a tab leaves worktrees behind.
pub fn summary(kept: &[Record]) -> String {
    let mut text = if kept.len() == 1 {
        "Kept 1 subagent worktree that may hold work you have not applied:".to_string()
    } else {
        format!(
            "Kept {} subagent worktrees that may hold work you have not applied:",
            kept.len()
        )
    };
    for r in kept.iter().take(8) {
        text.push_str(&format!("\n\n{} ({})\n{}", r.label, r.reason, r.path));
    }
    if kept.len() > 8 {
        text.push_str(&format!("\n\nand {} more", kept.len() - 8));
    }
    text.push_str("\n\nTo open or discard them later, choose Kept worktrees… in the command palette (Ctrl+K).");
    text
}

/// Tells the user which worktrees were left behind, if any.
pub fn announce(kept: &[Record]) {
    if !kept.is_empty() {
        let text = summary(kept);
        eprintln!("{text}");
        fltk::dialog::message_default(&crate::theme::safe_dialog_text(&text));
    }
}

/// The Kept worktrees picker: open one in the file manager, or discard it.
pub fn manage(theme: &crate::theme::Theme) -> Result<(), String> {
    let base = default_base();
    loop {
        let kept = list(&base);
        if kept.is_empty() {
            fltk::dialog::message_default("There are no kept worktrees.");
            return Ok(());
        }
        let entries: Vec<crate::palette::Entry> = kept
            .iter()
            .map(|r| crate::palette::Entry {
                title: r.label.clone(),
                group: String::new(),
                shortcut: r.path.clone(),
                tag: r.path.clone(),
            })
            .collect();
        let Some(tag) = crate::palette::pick("Kept worktrees", &entries, theme) else {
            return Ok(());
        };
        let Some(rec) = kept.iter().find(|r| r.path == tag) else {
            return Ok(());
        };
        let why = if rec.reason.is_empty() {
            "the app stopped before cleaning up"
        } else {
            &rec.reason
        };
        let text = format!(
            "{}\n{}\n\nKept because {why}.\n\nDiscard deletes the folder and all changes in it for good.",
            rec.label, rec.path
        );
        let text = crate::theme::safe_dialog_text(&text);
        match fltk::dialog::choice2_default(&text, "Cancel", "Open folder", "Discard") {
            Some(1) => return crate::sys::reveal(Path::new(&rec.path)),
            Some(2) => discard(&base, rec)?,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("feather-worktrees-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init"]).unwrap();
        git(&repo, &["config", "user.email", "test@example.com"]).unwrap();
        git(&repo, &["config", "user.name", "Test User"]).unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        std::fs::write(
            repo.join(".gitignore"),
            "target\n__pycache__\n.env\nreports/\n*.csv\n",
        )
        .unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-m", "init"]).unwrap();
        let base = root.join("worktrees");
        (root, repo, base)
    }

    fn add(repo: &Path, base: &Path, name: &str) -> Record {
        let dir = claim_dir(base, name).unwrap();
        let path = dir.to_string_lossy().into_owned();
        git(repo, &["worktree", "add", "--detach", &path, "HEAD"]).unwrap();
        register(base, &path, git(repo, &["rev-parse", "HEAD"]).ok(), name).unwrap()
    }

    #[test]
    fn release_removes_only_provably_clean_worktrees() {
        let (root, repo, base) = setup("release");

        let clean = add(&repo, &base, "clean");
        std::fs::create_dir(Path::new(&clean.path).join("target")).unwrap();
        std::fs::write(Path::new(&clean.path).join("target/out.o"), "x").unwrap();
        std::fs::create_dir_all(Path::new(&clean.path).join("pkg/__pycache__")).unwrap();
        std::fs::write(Path::new(&clean.path).join("pkg/__pycache__/m.pyc"), "x").unwrap();
        assert_eq!(release(&base, clean.clone(), false), None);
        assert!(!Path::new(&clean.path).exists());

        let kept = |name: &str, change: &dyn Fn(&Path)| {
            let rec = add(&repo, &base, name);
            change(Path::new(&rec.path));
            let kept =
                release(&base, rec.clone(), false).unwrap_or_else(|| panic!("{name} was removed"));
            assert!(Path::new(&rec.path).is_dir(), "{name}");
            kept.reason
        };
        kept("modified", &|p| {
            std::fs::write(p.join("a.txt"), "two\n").unwrap()
        });
        // Ignored files are work too, unless a tool can make them again.
        let env = kept("ignored-file", &|p| {
            std::fs::write(p.join(".env"), "KEY=1\n").unwrap()
        });
        assert_eq!(env, "it has files that git ignores: .env");
        let two = kept("ignored-more", &|p| {
            for dir in ["target", "reports", "data dir"] {
                std::fs::create_dir(p.join(dir)).unwrap();
                std::fs::write(p.join(dir).join("out.csv"), "1\n").unwrap();
            }
        });
        assert!(two.ends_with(" and 1 more"), "{two}");
        // A user setting that hides untracked files must not hide them from this check.
        git(&repo, &["config", "status.showUntrackedFiles", "no"]).unwrap();
        kept("untracked", &|p| {
            std::fs::write(p.join("new.txt"), "n\n").unwrap()
        });
        let commit = |p: &Path| {
            std::fs::write(p.join("a.txt"), "three\n").unwrap();
            git(p, &["commit", "-am", "work"]).unwrap();
        };
        assert_eq!(kept("committed", &commit), "it has new commits");
        let left = kept("commit-left", &|p| {
            commit(p);
            git(p, &["checkout", "--detach", "HEAD~1"]).unwrap();
        });
        assert_eq!(left, "it has new commits");
        kept("broken", &|p| std::fs::remove_file(p.join(".git")).unwrap());

        let busy = add(&repo, &base, "busy");
        assert!(release(&base, busy.clone(), true).is_some());
        assert!(Path::new(&busy.path).is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn kept_and_crashed_worktrees_are_listed_until_discarded() {
        let (root, repo, base) = setup("list");
        let live = add(&repo, &base, "live");
        assert!(list(&base).is_empty(), "a worktree in use is not listed");

        // A crash leaves the record with an owner that no longer runs (or a reused pid).
        let mut crashed = add(&repo, &base, "crashed");
        crashed.pid_start = crashed.pid_start.wrapping_add(1);
        save(&base, &crashed).unwrap();
        std::fs::write(Path::new(&live.path).join("a.txt"), "two\n").unwrap();
        let kept = release(&base, live, false).unwrap();
        let found: Vec<String> = list(&base).into_iter().map(|r| r.path).collect();
        assert_eq!(found.len(), 2);
        assert!(found.contains(&kept.path) && found.contains(&crashed.path));
        assert!(summary(std::slice::from_ref(&kept)).contains(&kept.path));

        // The name of a kept worktree is never handed out again.
        assert_ne!(claim_dir(&base, "live").unwrap(), PathBuf::from(&kept.path));

        discard(&base, &kept).unwrap();
        assert!(!Path::new(&kept.path).exists());
        // Discard still works when the repository has been deleted, but only inside our folder.
        std::fs::remove_dir_all(&repo).unwrap();
        discard(&base, &crashed).unwrap();
        assert!(!Path::new(&crashed.path).exists());
        assert!(list(&base).is_empty());
        let outside = root.join("precious");
        std::fs::create_dir(&outside).unwrap();
        let forged = Record {
            path: outside.to_string_lossy().into(),
            ..Default::default()
        };
        assert!(discard(&base, &forged).is_err());
        assert!(outside.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
