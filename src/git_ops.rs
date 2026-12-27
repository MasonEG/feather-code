//! Git, worktree, and active context file operations.

use crate::backends::home;
use crate::inspector::ChangeEntry;
use crate::platform::RealPath;
use crate::plugins::PluginRegistry;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

// ---------------------------------------------------------------------------
// Path containment
// ---------------------------------------------------------------------------

/// Validate that `rel_or_abs` resolves strictly inside `root` (preventing `..` traversal
/// and symlink escapes) and return the normalized absolute path inside canonical `root`.
pub fn validate_path_inside_root(root: &Path, rel_or_abs: &Path) -> Result<PathBuf, String> {
    let raw_str = rel_or_abs.to_string_lossy();
    if raw_str.trim().is_empty() {
        return Err("Refusing empty file path".to_string());
    }
    if raw_str.contains('\0') {
        return Err("Refusing file path containing NUL".to_string());
    }

    let canon_root = root
        .real_path()
        .map_err(|e| format!("Invalid root directory {}: {e}", root.display()))?;

    let candidate = if rel_or_abs.is_absolute() {
        for comp in rel_or_abs.components() {
            if matches!(comp, Component::ParentDir) {
                return Err(format!(
                    "Refusing '..' path traversal outside root: {}",
                    rel_or_abs.display()
                ));
            }
        }
        // Resolve the deepest existing ancestor via canonicalize to defeat symlink parents.
        let mut probe = rel_or_abs;
        let mut tail_parts: Vec<&std::ffi::OsStr> = Vec::new();
        while std::fs::symlink_metadata(probe).is_err() {
            let Some(name) = probe.file_name() else {
                return Err(format!(
                    "Path has no existing ancestor inside {}: {}",
                    canon_root.display(),
                    rel_or_abs.display()
                ));
            };
            tail_parts.push(name);
            probe = match probe.parent() {
                Some(p) => p,
                None => {
                    return Err(format!(
                        "Path has no valid parent inside {}: {}",
                        canon_root.display(),
                        rel_or_abs.display()
                    ));
                }
            };
        }
        let canon_anc = probe
            .real_path()
            .map_err(|e| format!("Failed to resolve {}: {e}", probe.display()))?;
        if !canon_anc.starts_with(&canon_root) {
            return Err(format!(
                "Refusing path outside {}: {}",
                canon_root.display(),
                rel_or_abs.display()
            ));
        }
        let mut out = canon_anc;
        for part in tail_parts.into_iter().rev() {
            out.push(part);
        }
        out
    } else {
        let mut clean_rel = PathBuf::new();
        let mut has_normal = false;
        for comp in rel_or_abs.components() {
            match comp {
                Component::Normal(p) => {
                    has_normal = true;
                    clean_rel.push(p);
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(format!(
                        "Refusing path traversal outside root: {}",
                        rel_or_abs.display()
                    ));
                }
            }
        }
        if !has_normal {
            return Err("Refusing empty or root-only relative path".to_string());
        }
        let joined = canon_root.join(&clean_rel);

        let mut probe = joined.as_path();
        while std::fs::symlink_metadata(probe).is_err() {
            match probe.parent() {
                Some(p) => probe = p,
                None => {
                    return Err(format!(
                        "Path has no valid ancestor inside {}: {}",
                        canon_root.display(),
                        joined.display()
                    ));
                }
            }
        }
        let canon_anc = probe
            .real_path()
            .map_err(|e| format!("Failed to resolve {}: {e}", probe.display()))?;
        if !canon_anc.starts_with(&canon_root) {
            return Err(format!(
                "Refusing path outside {}: {}",
                canon_root.display(),
                canon_anc.display()
            ));
        }
        joined
    };

    if candidate == canon_root {
        return Err("Refusing root directory itself as file path".to_string());
    }

    if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
        if meta.file_type().is_symlink() {
            let canon_target = candidate.real_path().map_err(|e| {
                format!(
                    "Refusing broken or escaping symlink {}: {e}",
                    candidate.display()
                )
            })?;
            if !canon_target.starts_with(&canon_root) {
                return Err(format!(
                    "Refusing symlink pointing outside {}: {}",
                    canon_root.display(),
                    canon_target.display()
                ));
            }
        }
    }

    Ok(candidate)
}

// ---------------------------------------------------------------------------
// Internal git helpers
// ---------------------------------------------------------------------------

/// `git -C <root>`, set up for a program: file arguments are names, never patterns (`[id].js` is also a glob that
/// matches `i.js`), names print unquoted, nothing asks on a terminal or reads our stdin, `status` and friends do not
/// take the index lock, and an inherited GIT_DIR or GIT_INDEX_FILE cannot point it at another repository.
pub fn git_cmd(root: &Path) -> Command {
    let mut cmd = crate::platform::command("git");
    cmd.args([
        "--literal-pathspecs",
        "--no-optional-locks",
        "-c",
        "core.quotePath=false",
        "-C",
    ])
    .arg(root)
    .env("GIT_TERMINAL_PROMPT", "0")
    .stdin(Stdio::null());
    for v in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_GLOB_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ] {
        cmd.env_remove(v);
    }
    cmd
}

/// `git diff` options for a patch that `git apply` reads back, whatever the person's own diff settings are.
pub const PATCH_FLAGS: &[&str] = &[
    "--binary",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

/// Runs a git command to its end, feeding it `stdin`, and returns its stdout, or its error text when it fails.
pub(crate) fn run_git(mut cmd: Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let name = cmd_name(&cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to run {name}: {e}"))?;
    let pipe = child.stdin.take();
    let out = std::thread::scope(|s| {
        if let (Some(mut pipe), Some(input)) = (pipe, stdin) {
            // Beside the read, so neither side waits on a full pipe. A git that stops early says why on stderr.
            s.spawn(move || pipe.write_all(input).is_ok());
        }
        child.wait_with_output()
    })
    .map_err(|e| format!("Failed waiting on {name}: {e}"))?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("{name} failed with {}", out.status)
    } else {
        stderr
    })
}

/// `git <subcommand>` of a command made by `git_cmd`, for messages.
fn cmd_name(cmd: &Command) -> String {
    let mut args = cmd.get_args().skip_while(|a| *a != "-C").skip(2);
    let mut sub = args.next();
    while sub.is_some_and(|a| a == "-c") {
        args.next();
        sub = args.next();
    }
    format!("git {}", sub.unwrap_or_default().to_string_lossy())
}

fn run_git_bytes(
    root: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let mut cmd = git_cmd(root);
    cmd.args(args);
    run_git(cmd, stdin_bytes)
}

fn run_git_string(root: &Path, args: &[&str]) -> Result<String, String> {
    let bytes = run_git_bytes(root, args, None)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub(crate) fn git_has_head(root: &Path) -> bool {
    git_cmd(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git_empty_tree_oid(root: &Path) -> Result<String, String> {
    let out = git_cmd(root)
        .args(["hash-object", "-t", "tree", "/dev/null"])
        .output()
        .map_err(|e| format!("Failed to compute empty tree OID: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Ok("4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_string())
    }
}

fn validate_git_ref_arg(value: &str, label: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("Empty {label}"));
    }
    if trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!("Invalid {label}: {trimmed}"));
    }
    Ok(trimmed.to_string())
}

fn ensure_git_repo(root: &Path) -> Result<PathBuf, String> {
    if !root.is_dir() {
        return Err(format!("Directory does not exist: {}", root.display()));
    }
    let top = run_git_string(root, &["rev-parse", "--show-toplevel"])?;
    let trimmed = top.trim();
    if trimmed.is_empty() {
        return Err(format!("Not a git repository: {}", root.display()));
    }
    Path::new(trimmed)
        .real_path()
        .map_err(|e| format!("Invalid git root {trimmed}: {e}"))
}

// ---------------------------------------------------------------------------
// Worktree operations (R2.2)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreePatchResult {
    /// Bytes, not text: a patch holds lines of files in any encoding.
    pub patch: Vec<u8>,
    pub untracked_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub file_count: usize,
}

struct WorktreeDiffParts {
    tracked_patch: Vec<u8>,
    untracked_patch: Vec<u8>,
    tracked_files: Vec<String>,
    untracked_files: Vec<String>,
    deleted_files: Vec<String>,
    file_count: usize,
}

fn parse_name_status_z(bytes: &[u8]) -> (Vec<String>, Vec<String>, usize) {
    let tokens: Vec<String> = bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    let mut tracked_files = Vec::new();
    let mut deleted_files = Vec::new();
    let mut changed_entries = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let status = &tokens[i];
        if status.starts_with('R') || status.starts_with('C') {
            if i + 2 < tokens.len() {
                let old_path = tokens[i + 1].clone();
                let new_path = tokens[i + 2].clone();
                tracked_files.push(old_path);
                tracked_files.push(new_path);
                changed_entries += 1;
                i += 3;
                continue;
            }
        } else if i + 1 < tokens.len() {
            let path = tokens[i + 1].clone();
            if status.starts_with('D') {
                deleted_files.push(path.clone());
            }
            tracked_files.push(path);
            changed_entries += 1;
            i += 2;
            continue;
        }
        i += 1;
    }
    (tracked_files, deleted_files, changed_entries)
}

fn collect_worktree_diff(
    worktree_path: &Path,
    base_oid: Option<&str>,
) -> Result<WorktreeDiffParts, String> {
    let canon_wt = ensure_git_repo(worktree_path)?;

    let base_ref = match base_oid.map(str::trim).filter(|s| !s.is_empty()) {
        Some(oid) => {
            let clean = validate_git_ref_arg(oid, "base_oid")?;
            run_git_string(&canon_wt, &["rev-parse", "--verify", &clean])?;
            clean
        }
        None => {
            if git_has_head(&canon_wt) {
                "HEAD".to_string()
            } else {
                git_empty_tree_oid(&canon_wt)?
            }
        }
    };

    let tracked_patch = run_git_bytes(
        &canon_wt,
        &[&["diff"], PATCH_FLAGS, &[&base_ref, "--"]].concat(),
        None,
    )?;
    let name_status_bytes = run_git_bytes(
        &canon_wt,
        &[
            "diff",
            "--name-status",
            "--no-ext-diff",
            "--no-relative",
            "-z",
            &base_ref,
            "--",
        ],
        None,
    )?;
    let (tracked_files, deleted_files, tracked_count) = parse_name_status_z(&name_status_bytes);

    let untracked_bytes = run_git_bytes(
        &canon_wt,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        None,
    )?;
    let untracked_files: Vec<String> = untracked_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();

    let mut untracked_patch = Vec::new();
    for rel in &untracked_files {
        let abs = validate_path_inside_root(&canon_wt, Path::new(rel))?;
        let meta = std::fs::symlink_metadata(&abs)
            .map_err(|e| format!("Failed to inspect untracked file {rel}: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "Unsupported non-regular untracked file in worktree: {rel}"
            ));
        }
        let out = git_cmd(&canon_wt)
            .args(["diff", "--no-index"])
            .args(PATCH_FLAGS)
            .args(["--", "/dev/null", rel])
            .output()
            .map_err(|e| format!("Failed to diff untracked file {rel}: {e}"))?;
        // git diff --no-index exits with 1 when differences exist (normal), 0 when identical, >1 on error.
        if !out.status.success() && out.status.code() != Some(1) {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(if stderr.is_empty() {
                format!("git diff --no-index failed for {rel}")
            } else {
                stderr
            });
        }
        append_patch(&mut untracked_patch, &out.stdout);
    }

    let file_count = tracked_count + untracked_files.len();
    Ok(WorktreeDiffParts {
        tracked_patch,
        untracked_patch,
        tracked_files,
        untracked_files,
        deleted_files,
        file_count,
    })
}

/// Adds `more` to `patch`, starting on a new line.
fn append_patch(patch: &mut Vec<u8>, more: &[u8]) {
    if !more.is_empty() && patch.last().is_some_and(|b| *b != b'\n') {
        patch.push(b'\n');
    }
    patch.extend_from_slice(more);
}

/// Generate a `git apply`-compatible patch (including binary files and untracked files)
/// representing all changes in `worktree_path` relative to `base_oid` (or `HEAD`).
pub fn generate_worktree_patch(
    worktree_path: &Path,
    base_oid: Option<&str>,
) -> Result<WorktreePatchResult, String> {
    let parts = collect_worktree_diff(worktree_path, base_oid)?;
    let mut patch = parts.tracked_patch;
    append_patch(&mut patch, &parts.untracked_patch);
    Ok(WorktreePatchResult {
        patch,
        untracked_files: parts.untracked_files,
        deleted_files: parts.deleted_files,
        file_count: parts.file_count,
    })
}

/// Validate and atomically apply changes from `worktree_path` (since `base_oid`) into `repo_root`.
/// Returns the number of files applied.
pub fn apply_worktree_changes(
    repo_root: &Path,
    worktree_path: &Path,
    base_oid: Option<&str>,
) -> Result<usize, String> {
    let canon_repo = ensure_git_repo(repo_root)?;
    let canon_wt = ensure_git_repo(worktree_path)?;
    let parts = collect_worktree_diff(&canon_wt, base_oid)?;

    if parts.tracked_patch.is_empty() && parts.untracked_files.is_empty() {
        return Ok(0);
    }

    // 1. Validate containment of every touched path in both worktree_path and repo_root.
    for rel in parts
        .tracked_files
        .iter()
        .chain(parts.untracked_files.iter())
    {
        validate_path_inside_root(&canon_wt, Path::new(rel))?;
        validate_path_inside_root(&canon_repo, Path::new(rel))?;
    }

    // 2. Pre-flight: check tracked/binary patch against repo_root without mutating anything.
    if !parts.tracked_patch.is_empty() {
        run_git_bytes(
            &canon_repo,
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "--whitespace=nowarn",
                "--check",
                "-",
            ],
            Some(&parts.tracked_patch),
        )
        .map_err(|e| format!("Worktree patch conflict check failed: {e}"))?;
    }

    // 3. Pre-flight: check untracked destination collisions before mutating anything.
    let mut untracked_copies: Vec<(PathBuf, PathBuf, Vec<u8>)> = Vec::new();
    for rel in &parts.untracked_files {
        let src = validate_path_inside_root(&canon_wt, Path::new(rel))?;
        let dst = validate_path_inside_root(&canon_repo, Path::new(rel))?;
        let src_meta = std::fs::symlink_metadata(&src)
            .map_err(|e| format!("Cannot read worktree untracked file {rel}: {e}"))?;
        if src_meta.file_type().is_symlink() || !src_meta.is_file() {
            return Err(format!("Refusing non-regular untracked file {rel}"));
        }
        let src_bytes = std::fs::read(&src).map_err(|e| format!("Failed reading {rel}: {e}"))?;

        if let Ok(dst_meta) = std::fs::symlink_metadata(&dst) {
            if dst_meta.file_type().is_symlink() || !dst_meta.is_file() {
                return Err(format!(
                    "Destination collision: {rel} already exists as non-file in target repository"
                ));
            }
            let dst_bytes =
                std::fs::read(&dst).map_err(|e| format!("Failed reading existing {rel}: {e}"))?;
            if dst_bytes != src_bytes {
                return Err(format!(
                    "Destination collision: {rel} already exists with different content"
                ));
            }
        } else {
            // Ensure no ancestor directory component in repo_root is blocked by a regular file/symlink.
            let mut ancestor = dst.parent();
            while let Some(anc) = ancestor {
                if anc == canon_repo {
                    break;
                }
                if let Ok(anc_meta) = std::fs::symlink_metadata(anc) {
                    if anc_meta.file_type().is_symlink() || !anc_meta.is_dir() {
                        return Err(format!(
                            "Destination collision: parent {} is not a directory",
                            anc.display()
                        ));
                    }
                    break;
                }
                ancestor = anc.parent();
            }
        }
        untracked_copies.push((src, dst, src_bytes));
    }

    // 4. Apply tracked/binary patch.
    if !parts.tracked_patch.is_empty() {
        run_git_bytes(
            &canon_repo,
            &[
                "-c",
                "apply.ignoreWhitespace=no",
                "apply",
                "--whitespace=nowarn",
                "-",
            ],
            Some(&parts.tracked_patch),
        )
        .map_err(|e| format!("Failed to apply worktree patch: {e}"))?;
    }

    // 5. Copy untracked files atomically.
    for (src, dst, bytes) in untracked_copies {
        crate::sys::write_atomic(&dst, &bytes)?;
        if let Ok(meta) = std::fs::metadata(&src) {
            let _ = crate::platform::set_mode(&dst, crate::platform::MetadataExt::mode(&meta));
        }
    }

    Ok(parts.file_count)
}

/// Remove a git worktree (`git worktree remove --force` + `prune`) with safe non-root fallback.
pub fn discard_worktree(repo_root: &Path, worktree_path: &Path) -> Result<(), String> {
    if worktree_path.as_os_str().is_empty() {
        return Err("Refusing empty worktree path".to_string());
    }
    let canon_repo = repo_root
        .real_path()
        .map_err(|e| format!("Invalid repository root {}: {e}", repo_root.display()))?;
    let canon_wt = worktree_path
        .real_path()
        .unwrap_or_else(|_| worktree_path.to_path_buf());

    if canon_wt == canon_repo || canon_repo.starts_with(&canon_wt) {
        return Err(format!(
            "Refusing to discard repository root or ancestor: {}",
            canon_wt.display()
        ));
    }
    if canon_wt == Path::new("/") || canon_wt == home() {
        return Err(format!(
            "Refusing to discard protected path: {}",
            canon_wt.display()
        ));
    }

    let wt_str = worktree_path.to_string_lossy();
    let rm_res = run_git_string(&canon_repo, &["worktree", "remove", "--force", &wt_str]);
    let _ = run_git_string(&canon_repo, &["worktree", "prune"]);

    if worktree_path.exists() {
        let is_git_worktree_dir = worktree_path.join(".git").is_file();
        let is_empty_dir = std::fs::read_dir(worktree_path)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false);
        if rm_res.is_ok() || is_git_worktree_dir || is_empty_dir {
            std::fs::remove_dir_all(worktree_path).map_err(|e| {
                format!("Failed to remove worktree {}: {e}", worktree_path.display())
            })?;
            let _ = run_git_string(&canon_repo, &["worktree", "prune"]);
        } else {
            rm_res?;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Git actions (R4.1)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommitSummary {
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
    pub author: String,
    pub relative_time: String,
}

/// Makes `root` a repository, with the person's own default branch name. Nothing is staged or committed.
pub fn init_repository(root: &Path) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!("Directory does not exist: {}", root.display()));
    }
    run_git_string(root, &["init", "--quiet"])?;
    Ok(())
}

/// Stage a single file path inside `root`.
pub fn stage_file(root: &Path, rel_path: &str) -> Result<(), String> {
    let canon_root = ensure_git_repo(root)?;
    validate_path_inside_root(&canon_root, Path::new(rel_path))?;
    run_git_string(&canon_root, &["add", "-A", "--", rel_path])?;
    Ok(())
}

/// Unstage a single file path inside `root` (handles unborn `HEAD` via `git rm --cached`).
pub fn unstage_file(root: &Path, rel_path: &str) -> Result<(), String> {
    let canon_root = ensure_git_repo(root)?;
    validate_path_inside_root(&canon_root, Path::new(rel_path))?;
    if git_has_head(&canon_root) {
        run_git_string(&canon_root, &["reset", "HEAD", "--", rel_path])?;
    } else {
        run_git_string(&canon_root, &["rm", "--cached", "-f", "--", rel_path])?;
    }
    Ok(())
}

/// Stage all changes in `root`.
pub fn stage_all(root: &Path) -> Result<(), String> {
    let canon_root = ensure_git_repo(root)?;
    run_git_string(&canon_root, &["add", "-A"])?;
    Ok(())
}

/// Unstage all staged changes in `root` (handles unborn `HEAD`).
pub fn unstage_all(root: &Path) -> Result<(), String> {
    let canon_root = ensure_git_repo(root)?;
    if git_has_head(&canon_root) {
        run_git_string(&canon_root, &["reset", "HEAD"])?;
    } else {
        run_git_string(&canon_root, &["read-tree", "--empty"])?;
    }
    Ok(())
}

/// Return the most recent commits in `root` (empty `Vec` on unborn `HEAD`).
pub fn recent_commits(root: &Path, limit: usize) -> Result<Vec<CommitSummary>, String> {
    let canon_root = ensure_git_repo(root)?;
    if limit == 0 || !git_has_head(&canon_root) {
        return Ok(Vec::new());
    }
    let lim = limit.to_string();
    let raw = run_git_string(
        &canon_root,
        &["log", "-n", &lim, "--format=%H%x09%h%x09%s%x09%an%x09%cr"],
    )?;
    let mut commits = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(5, '\t');
        let hash = parts.next().unwrap_or("").to_string();
        let short_hash = parts.next().unwrap_or("").to_string();
        let subject = parts.next().unwrap_or("").to_string();
        let author = parts.next().unwrap_or("").to_string();
        let relative_time = parts.next().unwrap_or("").to_string();
        if !hash.is_empty() {
            commits.push(CommitSummary {
                hash,
                short_hash,
                subject,
                author,
                relative_time,
            });
        }
    }
    Ok(commits)
}

/// Return `git show --stat --patch` for a validated commit `hash`.
pub fn commit_diff(root: &Path, hash: &str) -> Result<String, String> {
    let canon_root = ensure_git_repo(root)?;
    let trimmed = hash.trim();
    if trimmed.len() < 4 || trimmed.len() > 64 || !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Invalid commit hash: {hash}"));
    }
    crate::inspector::show_commit_capped(&canon_root, trimmed)
}

/// Deterministically draft a conventional commit message from changed entries and diff text.
pub fn draft_commit_message(entries: &[ChangeEntry], diff_text: &str) -> String {
    let mut paths: Vec<String> = entries
        .iter()
        .map(|e| e.rel_path.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();

    if paths.is_empty() {
        let mut seen = HashSet::new();
        for line in diff_text.lines() {
            if let Some(rest) = line.strip_prefix("+++ ") {
                let p = rest.strip_prefix("b/").unwrap_or(rest).trim();
                if !p.is_empty() && p != "/dev/null" && seen.insert(p.to_string()) {
                    paths.push(p.to_string());
                }
            }
        }
    }

    if paths.is_empty() && diff_text.trim().is_empty() {
        return String::new();
    }

    let is_doc_path = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower.ends_with(".md")
            || lower.ends_with(".txt")
            || lower.ends_with(".rst")
            || lower.starts_with("docs/")
            || lower.contains("/docs/")
            || lower.starts_with("readme")
            || lower.starts_with("license")
    };
    let is_test_path = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower.starts_with("tests/")
            || lower.contains("/tests/")
            || lower.contains("_test.")
            || lower.contains(".test.")
            || lower.contains(".spec.")
    };
    let is_chore_path = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower == "cargo.toml"
            || lower == "cargo.lock"
            || lower == "package.json"
            || lower == "package-lock.json"
            || lower.ends_with(".yml")
            || lower.ends_with(".yaml")
            || lower.ends_with(".toml")
            || lower.starts_with(".github/")
            || lower.starts_with(".gitignore")
    };

    let all_docs = !paths.is_empty() && paths.iter().all(|p| is_doc_path(p));
    let all_tests = !paths.is_empty() && paths.iter().all(|p| is_test_path(p));
    let all_chore = !paths.is_empty() && paths.iter().all(|p| is_chore_path(p));

    let added_lines: Vec<&str> = diff_text
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
        .collect();
    let removed_lines: Vec<&str> = diff_text
        .lines()
        .filter(|l| l.starts_with('-') && !l.starts_with("---"))
        .collect();
    let added_lower = added_lines.join("\n").to_ascii_lowercase();

    let has_new_file = entries
        .iter()
        .any(|e| e.is_untracked || e.status_code.starts_with('A') || e.status_code == "??")
        || diff_text.contains("new file mode");

    let has_fix_signal = [
        "fix", "bug", "error", "panic", "crash", "prevent", "guard", "validate",
    ]
    .iter()
    .any(|kw| added_lower.contains(kw));

    let kind = if all_docs {
        "docs"
    } else if all_tests {
        "test"
    } else if all_chore {
        "chore"
    } else if has_new_file && !has_fix_signal {
        "feat"
    } else if has_fix_signal {
        "fix"
    } else if !removed_lines.is_empty() && added_lines.len() <= removed_lines.len() {
        "refactor"
    } else {
        "feat"
    };

    let scope = if paths.len() == 1 {
        Path::new(&paths[0])
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty() && s.len() <= 24)
            .map(str::to_string)
    } else {
        let parents: HashSet<String> = paths
            .iter()
            .filter_map(|p| Path::new(p).parent())
            .filter_map(|d| d.to_str())
            .filter(|d| !d.is_empty() && *d != ".")
            .map(str::to_string)
            .collect();
        if parents.len() == 1 {
            parents
                .into_iter()
                .next()
                .and_then(|d| {
                    Path::new(&d)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
                .filter(|s| !s.is_empty() && s.len() <= 24)
        } else {
            None
        }
    };

    let verb = if all_docs {
        "update documentation"
    } else if all_tests {
        "add or update tests"
    } else if has_new_file
        && entries
            .iter()
            .all(|e| e.is_untracked || e.status_code.starts_with('A') || e.status_code == "??")
    {
        "add"
    } else if kind == "fix" {
        "fix"
    } else if kind == "refactor" {
        "refactor"
    } else {
        "update"
    };

    let target = if paths.len() == 1 {
        Path::new(&paths[0])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&paths[0])
            .to_string()
    } else if paths.is_empty() {
        "changes".to_string()
    } else {
        format!("{} files", paths.len())
    };

    let mut subject = match scope {
        Some(sc)
            if !(paths.len() == 1
                && (verb == "update documentation" || verb == "add or update tests")) =>
        {
            format!("{kind}({sc}): {verb} {target}")
        }
        _ if verb == "update documentation" || verb == "add or update tests" => {
            if paths.len() == 1 {
                format!("{kind}: {verb} in {target}")
            } else {
                format!("{kind}: {verb} across {target}")
            }
        }
        _ => format!("{kind}: {verb} {target}"),
    };
    if subject.len() > 72 {
        let mut cut = 71;
        while !subject.is_char_boundary(cut) {
            cut -= 1;
        }
        subject.truncate(cut);
        subject.push('…');
    }

    if entries.len() > 1 || paths.len() > 1 {
        let mut msg = subject;
        msg.push('\n');
        for (idx, p) in paths.iter().take(6).enumerate() {
            let status_tag = entries
                .get(idx)
                .map(|e| e.status_code.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("M");
            msg.push_str(&format!("\n- [{status_tag}] {p}"));
        }
        if paths.len() > 6 {
            msg.push_str(&format!("\n- ... and {} more files", paths.len() - 6));
        }
        msg
    } else {
        subject
    }
}

/// Commit staged changes in `root` with `message`, returning a short commit summary.
pub fn git_commit(root: &Path, message: &str) -> Result<String, String> {
    let canon_root = ensure_git_repo(root)?;
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err("Commit message cannot be empty".to_string());
    }

    let staged_check = git_cmd(&canon_root)
        .args(["diff", "--cached", "--quiet", "--no-ext-diff"])
        .output()
        .map_err(|e| format!("Failed to check staged changes: {e}"))?;

    match staged_check.status.code() {
        Some(0) => return Err("No staged changes to commit".to_string()),
        Some(1) => {} // staged changes exist
        _ => {
            let stderr = String::from_utf8_lossy(&staged_check.stderr)
                .trim()
                .to_string();
            return Err(if stderr.is_empty() {
                "Failed to check staged changes".to_string()
            } else {
                stderr
            });
        }
    }

    run_git_string(&canon_root, &["commit", "-m", trimmed])?;
    let summary = run_git_string(&canon_root, &["log", "-1", "--format=%h %s"])?;
    Ok(summary.trim().to_string())
}

// ---------------------------------------------------------------------------
// Active context & rules discovery (R4.2)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContextKind {
    Rules,
    Skill,
    Command,
    Agent,
}

impl ContextKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContextKind::Rules => "rules",
            ContextKind::Skill => "skill",
            ContextKind::Command => "command",
            ContextKind::Agent => "agent",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub label: String,
    pub kind: ContextKind,
    pub scope: String,
    pub path: PathBuf,
    pub active_for_backend: bool,
    pub size_bytes: u64,
}

fn push_context_file(
    out: &mut Vec<ContextEntry>,
    seen: &mut HashSet<PathBuf>,
    label: String,
    kind: ContextKind,
    scope: &str,
    path: PathBuf,
    active_for_backend: bool,
) {
    if !path.is_file() {
        return;
    }
    let key = path.real_path().unwrap_or_else(|_| path.clone());
    if !seen.insert(key) {
        return;
    }
    let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    out.push(ContextEntry {
        label,
        kind,
        scope: scope.to_string(),
        path,
        active_for_backend,
        size_bytes,
    });
}

/// Discover active instruction/rules files and enabled plugin skills/commands/agents for `cwd` and `backend`.
pub fn discover_active_context(
    cwd: &str,
    backend: &str,
    registry: &PluginRegistry,
) -> Vec<ContextEntry> {
    discover_active_context_with_home(cwd, backend, registry, &home())
}

/// Testable variant of [`discover_active_context`] accepting an explicit `home_dir`.
pub fn discover_active_context_with_home(
    cwd: &str,
    backend: &str,
    registry: &PluginRegistry,
    home_dir: &Path,
) -> Vec<ContextEntry> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let b = backend.trim().to_ascii_lowercase();

    let is_claude = b == "claude";
    let is_agents_md =
        matches!(b.as_str(), "codex" | "acp") || crate::backends::api::is_api_backend(&b);
    let is_antigravity = b == "antigravity";

    let canon_home = home_dir
        .real_path()
        .unwrap_or_else(|_| home_dir.to_path_buf());

    // 1. Walk ancestors from cwd up to (excluding) home_dir.
    let trimmed_cwd = cwd.trim();
    if !trimmed_cwd.is_empty() {
        let cwd_path = Path::new(trimmed_cwd);
        let start_dir = cwd_path
            .real_path()
            .unwrap_or_else(|_| cwd_path.to_path_buf());
        let mut cur = Some(start_dir.as_path());
        let mut is_cwd = true;

        while let Some(dir) = cur {
            if dir == canon_home || dir == home_dir || dir.as_os_str().is_empty() {
                break;
            }
            let scope = if is_cwd { "project" } else { "ancestor" };
            let prefix = if is_cwd {
                String::new()
            } else {
                let name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("parent");
                format!("{name}/")
            };

            let candidates = [
                ("CLAUDE.md", is_claude),
                (".claude/CLAUDE.md", is_claude),
                ("CLAUDE.local.md", is_claude),
                ("AGENTS.md", is_agents_md || is_antigravity),
                ("AGENTS.override.md", is_agents_md),
                ("GEMINI.md", is_antigravity),
                (".agents/AGENTS.md", is_antigravity),
                (".agents/GEMINI.md", is_antigravity),
            ];
            for (rel, active) in candidates {
                let p = dir.join(rel);
                push_context_file(
                    &mut out,
                    &mut seen,
                    format!("{prefix}{rel}"),
                    ContextKind::Rules,
                    scope,
                    p,
                    active,
                );
            }

            let rules_dir = dir.join(".feather-code").join("rules");
            if let Ok(rd) = std::fs::read_dir(&rules_dir) {
                let mut rule_files: BTreeSet<PathBuf> = BTreeSet::new();
                for entry in rd.flatten() {
                    let p = entry.path();
                    if p.is_file() && p.extension().is_some_and(|e| e == "md") {
                        rule_files.insert(p);
                    }
                }
                for p in rule_files {
                    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("rule.md");
                    push_context_file(
                        &mut out,
                        &mut seen,
                        format!("{prefix}.feather-code/rules/{fname}"),
                        ContextKind::Rules,
                        scope,
                        p,
                        true,
                    );
                }
            }

            is_cwd = false;
            cur = dir.parent();
        }
    }

    // 2. User home rule files.
    let home_candidates = [
        (
            "~/.claude/CLAUDE.md",
            home_dir.join(".claude/CLAUDE.md"),
            is_claude,
        ),
        (
            "~/.codex/AGENTS.md",
            home_dir.join(".codex/AGENTS.md"),
            is_agents_md,
        ),
        (
            "~/.gemini/AGENTS.md",
            home_dir.join(".gemini/AGENTS.md"),
            is_antigravity,
        ),
        (
            "~/.gemini/GEMINI.md",
            home_dir.join(".gemini/GEMINI.md"),
            is_antigravity,
        ),
        (
            "~/.gemini/config/AGENTS.md",
            home_dir.join(".gemini/config/AGENTS.md"),
            is_antigravity,
        ),
        (
            "~/.gemini/config/GEMINI.md",
            home_dir.join(".gemini/config/GEMINI.md"),
            is_antigravity,
        ),
    ];
    for (label, path, active) in home_candidates {
        push_context_file(
            &mut out,
            &mut seen,
            label.to_string(),
            ContextKind::Rules,
            "user",
            path,
            active,
        );
    }

    // 3. Enabled plugin skills, commands, and agents (reading only existing PluginRegistry fields).
    for plugin in registry.enabled_plugins() {
        let scope = format!("plugin:{}", plugin.id);
        for skill in &plugin.skills {
            let path = if skill.path.as_os_str().is_empty() {
                plugin
                    .root
                    .join("skills")
                    .join(&skill.name)
                    .join("SKILL.md")
            } else {
                skill.path.clone()
            };
            push_context_file(
                &mut out,
                &mut seen,
                skill.qualified_name.clone(),
                ContextKind::Skill,
                &scope,
                path,
                true,
            );
        }
        for cmd in &plugin.commands {
            let path = if cmd.path.as_os_str().is_empty() {
                plugin
                    .root
                    .join("commands")
                    .join(format!("{}.md", cmd.name))
            } else {
                cmd.path.clone()
            };
            push_context_file(
                &mut out,
                &mut seen,
                format!("/{}", cmd.qualified_name),
                ContextKind::Command,
                &scope,
                path,
                true,
            );
        }
        for agent in &plugin.agents {
            let path = if agent.path.as_os_str().is_empty() {
                plugin
                    .root
                    .join("agents")
                    .join(format!("{}.md", agent.name))
            } else {
                agent.path.clone()
            };
            push_context_file(
                &mut out,
                &mut seen,
                agent.qualified_name.clone(),
                ContextKind::Agent,
                &scope,
                path,
                true,
            );
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentDef;
    use crate::plugins::{CommandDef, Plugin, PluginManifest, PluginScope, SkillDef};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(name: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-gitops-test-{}-{}-{seq}",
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

    fn init_repo(dir: &Path) {
        run_git(dir, &["init"]);
        run_git(dir, &["config", "user.name", "Test User"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
    }

    #[test]
    fn path_containment_rejects_traversal_and_escapes() {
        let root = make_temp_dir("contain");
        let outside = make_temp_dir("outside");
        std::fs::write(root.join("ok.txt"), "ok").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();

        assert!(validate_path_inside_root(&root, Path::new("ok.txt")).is_ok());
        assert!(validate_path_inside_root(&root, Path::new("sub/new.txt")).is_ok());
        assert!(validate_path_inside_root(&root, Path::new("")).is_err());
        assert!(validate_path_inside_root(&root, Path::new(".")).is_err());
        assert!(validate_path_inside_root(&root, Path::new("../outside/secret.txt")).is_err());
        assert!(validate_path_inside_root(&root, &outside.join("secret.txt")).is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();
            assert!(validate_path_inside_root(&root, Path::new("link.txt")).is_err());
            std::os::unix::fs::symlink(&outside, root.join("link_dir")).unwrap();
            assert!(validate_path_inside_root(&root, Path::new("link_dir/escape.txt")).is_err());
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn worktree_committed_untracked_and_binary_patch_apply_and_discard() {
        let repo = make_temp_dir("wt-repo");
        let wt = make_temp_dir("wt-checkout");
        let _ = std::fs::remove_dir_all(&wt);
        init_repo(&repo);

        std::fs::write(repo.join("tracked.txt"), "line1\n").unwrap();
        std::fs::write(repo.join("to_delete.txt"), "bye\n").unwrap();
        run_git(&repo, &["add", "tracked.txt", "to_delete.txt"]);
        run_git(&repo, &["commit", "-m", "base commit"]);
        let base_oid = run_git(&repo, &["rev-parse", "HEAD"]);

        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                &wt.to_string_lossy(),
                &base_oid,
            ],
        );

        // Make a committed change + deletion in the worktree (testing base_oid diff!)
        std::fs::write(wt.join("tracked.txt"), "line1\nline2 committed\n").unwrap();
        std::fs::remove_file(wt.join("to_delete.txt")).unwrap();
        run_git(&wt, &["add", "-A"]);
        run_git(&wt, &["commit", "-m", "worker commit"]);

        // Make an uncommitted binary edit + untracked text + untracked binary file
        std::fs::write(wt.join("bin_tracked.dat"), [0u8, 1, 2, 255, 254]).unwrap();
        run_git(&wt, &["add", "bin_tracked.dat"]);
        std::fs::write(wt.join("new_untracked.txt"), "hello untracked\n").unwrap();
        std::fs::write(wt.join("new_untracked.bin"), [9u8, 0, 8, 7]).unwrap();

        let patch_res = generate_worktree_patch(&wt, Some(&base_oid)).unwrap();
        let patch_text = String::from_utf8_lossy(&patch_res.patch);
        assert!(patch_text.contains("line2 committed"));
        assert!(patch_text.contains("new_untracked.txt"));
        assert!(patch_text.contains("GIT binary patch"));
        assert!(patch_res
            .untracked_files
            .contains(&"new_untracked.txt".to_string()));
        assert!(patch_res
            .untracked_files
            .contains(&"new_untracked.bin".to_string()));
        assert!(patch_res
            .deleted_files
            .contains(&"to_delete.txt".to_string()));
        assert_eq!(patch_res.file_count, 5);

        // Apply to repo_root
        let applied = apply_worktree_changes(&repo, &wt, Some(&base_oid)).unwrap();
        assert_eq!(applied, 5);
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "line1\nline2 committed\n"
        );
        assert!(!repo.join("to_delete.txt").exists());
        assert_eq!(
            std::fs::read(repo.join("bin_tracked.dat")).unwrap(),
            vec![0u8, 1, 2, 255, 254]
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("new_untracked.txt")).unwrap(),
            "hello untracked\n"
        );
        assert_eq!(
            std::fs::read(repo.join("new_untracked.bin")).unwrap(),
            vec![9u8, 0, 8, 7]
        );

        // Discard worktree
        discard_worktree(&repo, &wt).unwrap();
        assert!(!wt.exists());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn apply_worktree_detects_untracked_and_patch_conflicts_without_mutating() {
        let repo = make_temp_dir("wt-conflict-repo");
        let wt = make_temp_dir("wt-conflict-wt");
        let _ = std::fs::remove_dir_all(&wt);
        init_repo(&repo);

        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-m", "base"]);
        let base_oid = run_git(&repo, &["rev-parse", "HEAD"]);

        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                &wt.to_string_lossy(),
                &base_oid,
            ],
        );
        std::fs::write(wt.join("a.txt"), "from worktree\n").unwrap();
        std::fs::write(wt.join("collide.txt"), "wt version\n").unwrap();

        // Create conflicting untracked file in repo_root -> must error and NOT touch a.txt!
        std::fs::write(repo.join("collide.txt"), "repo dirty version\n").unwrap();
        let err = apply_worktree_changes(&repo, &wt, Some(&base_oid)).unwrap_err();
        assert!(err.contains("collision"), "unexpected err: {err}");
        assert_eq!(
            std::fs::read_to_string(repo.join("a.txt")).unwrap(),
            "base\n"
        );

        // Now make collide.txt identical, but conflict on a.txt -> git apply --check must catch it!
        std::fs::write(repo.join("collide.txt"), "wt version\n").unwrap();
        std::fs::write(repo.join("a.txt"), "conflicting repo edit\n").unwrap();
        let err2 = apply_worktree_changes(&repo, &wt, Some(&base_oid)).unwrap_err();
        assert!(err2.contains("conflict"), "unexpected err2: {err2}");

        discard_worktree(&repo, &wt).unwrap();
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn file_names_are_not_patterns() {
        let repo = make_temp_dir("literal");
        init_repo(&repo);
        for f in ["[id].js", "i.js"] {
            std::fs::write(repo.join(f), "a\n").unwrap();
        }
        stage_file(&repo, "[id].js").unwrap();
        assert_eq!(run_git(&repo, &["ls-files", "--cached"]), "[id].js");
        stage_all(&repo).unwrap();
        unstage_file(&repo, "[id].js").unwrap();
        assert_eq!(run_git(&repo, &["ls-files", "--cached"]), "i.js");
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-m", "base"]);
        for f in ["[id].js", "i.js"] {
            std::fs::write(repo.join(f), "b\n").unwrap();
        }
        stage_all(&repo).unwrap();
        unstage_file(&repo, "[id].js").unwrap();
        assert_eq!(run_git(&repo, &["diff", "--cached", "--name-only"]), "i.js");
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn patches_keep_bytes_and_ignore_diff_settings() {
        let repo = make_temp_dir("bytes-repo");
        let wt = make_temp_dir("bytes-wt");
        let _ = std::fs::remove_dir_all(&wt);
        init_repo(&repo);
        std::fs::write(repo.join("latin1.txt"), b"caf\xe9\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-m", "base"]);
        run_git(
            &repo,
            &["worktree", "add", "--detach", &wt.to_string_lossy()],
        );
        for (k, v) in [
            ("diff.noprefix", "true"),
            ("color.diff", "always"),
            ("diff.external", "false"),
            ("apply.whitespace", "fix"),
        ] {
            run_git(&repo, &["config", k, v]);
        }
        let want = b"caf\xe9\nna\xefve \n";
        std::fs::write(wt.join("latin1.txt"), want).unwrap();
        std::fs::write(wt.join("new.txt"), b"\xfc \n").unwrap();

        let patch = generate_worktree_patch(&wt, None).unwrap().patch;
        assert!(patch.windows(5).any(|w| w == b"na\xefve"));
        run_git_bytes(&repo, &["apply", "--check", "-"], Some(&patch)).unwrap();
        assert_eq!(apply_worktree_changes(&repo, &wt, None).unwrap(), 2);
        assert_eq!(std::fs::read(repo.join("latin1.txt")).unwrap(), want);
        assert_eq!(std::fs::read(repo.join("new.txt")).unwrap(), b"\xfc \n");
        let _ = std::fs::remove_dir_all(&wt);
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn git_stage_unstage_commits_draft_and_commit() {
        let repo = make_temp_dir("git-actions");
        init_repo(&repo);

        // Unborn HEAD: recent_commits empty, commit on empty fails, unstage handles unborn HEAD
        assert!(recent_commits(&repo, 10).unwrap().is_empty());
        assert!(git_commit(&repo, "init").is_err());

        std::fs::write(repo.join("alpha.rs"), "pub fn hello() {}\n").unwrap();
        stage_file(&repo, "alpha.rs").unwrap();
        assert_eq!(run_git(&repo, &["ls-files", "--cached"]), "alpha.rs");

        unstage_file(&repo, "alpha.rs").unwrap();
        assert!(run_git(&repo, &["ls-files", "--cached"]).is_empty());

        stage_all(&repo).unwrap();
        let entries = vec![ChangeEntry {
            status_code: "A ".into(),
            rel_path: "alpha.rs".into(),
            abs_path: repo.join("alpha.rs"),
            root: repo.clone(),
            worktree_label: None,
            attribution: String::new(),
            diff_text: "+pub fn hello() {}\n".into(),
            is_untracked: false,
        }];
        let draft = draft_commit_message(&entries, "new file mode 100644\n+pub fn hello() {}\n");
        assert!(draft.starts_with("feat(alpha):"), "draft was: {draft}");

        let summary = git_commit(&repo, &draft).unwrap();
        assert!(summary.contains("feat(alpha):"));

        let commits = recent_commits(&repo, 5).unwrap();
        assert_eq!(commits.len(), 1);
        assert!(commits[0].subject.starts_with("feat(alpha):"));

        let diff = commit_diff(&repo, &commits[0].hash).unwrap();
        assert!(diff.contains("alpha.rs"));
        assert!(commit_diff(&repo, "--bad").is_err());

        // Test unstage_all on committed repo
        std::fs::write(repo.join("alpha.rs"), "pub fn hello() { /* fix bug */ }\n").unwrap();
        stage_all(&repo).unwrap();
        unstage_all(&repo).unwrap();
        let status = run_git(&repo, &["status", "--porcelain"]);
        assert!(status.starts_with(" M alpha.rs"), "status was: {status}");

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn discover_active_context_walks_ancestors_home_and_plugins() {
        let home_dir = make_temp_dir("ctx-home");
        let parent_dir = home_dir.join("work");
        let proj_dir = parent_dir.join("app");
        std::fs::create_dir_all(proj_dir.join(".claude")).unwrap();
        std::fs::create_dir_all(proj_dir.join(".feather-code/rules")).unwrap();
        std::fs::create_dir_all(home_dir.join(".claude")).unwrap();
        std::fs::create_dir_all(home_dir.join(".codex")).unwrap();

        std::fs::write(parent_dir.join("AGENTS.md"), "parent agents").unwrap();
        std::fs::write(proj_dir.join("CLAUDE.md"), "project claude").unwrap();
        std::fs::write(proj_dir.join(".claude/CLAUDE.md"), "dot claude").unwrap();
        std::fs::write(proj_dir.join(".feather-code/rules/rust.md"), "rust rules").unwrap();
        std::fs::write(home_dir.join(".claude/CLAUDE.md"), "user claude").unwrap();
        std::fs::write(home_dir.join(".codex/AGENTS.md"), "user codex").unwrap();

        let plugin_root = proj_dir.join(".feather-code/plugins/demo");
        std::fs::create_dir_all(plugin_root.join("skills/s1")).unwrap();
        std::fs::create_dir_all(plugin_root.join("commands")).unwrap();
        std::fs::create_dir_all(plugin_root.join("agents")).unwrap();
        let skill_path = plugin_root.join("skills/s1/SKILL.md");
        let cmd_path = plugin_root.join("commands/c1.md");
        let agent_path = plugin_root.join("agents/a1.md");
        std::fs::write(&skill_path, "skill").unwrap();
        std::fs::write(&cmd_path, "cmd").unwrap();
        std::fs::write(&agent_path, "agent").unwrap();

        let registry = PluginRegistry {
            plugins: vec![
                Plugin {
                    id: "demo".into(),
                    manifest: PluginManifest::default(),
                    root: plugin_root.clone(),
                    scope: PluginScope::Project,
                    enabled: true,
                    skills: vec![SkillDef {
                        plugin_id: "demo".into(),
                        name: "s1".into(),
                        qualified_name: "demo:s1".into(),
                        path: skill_path,
                        ..Default::default()
                    }],
                    commands: vec![CommandDef {
                        plugin_id: "demo".into(),
                        name: "c1".into(),
                        qualified_name: "demo:c1".into(),
                        path: cmd_path,
                        ..Default::default()
                    }],
                    agents: vec![AgentDef {
                        name: "a1".into(),
                        qualified_name: "demo:a1".into(),
                        path: agent_path,
                        ..Default::default()
                    }],
                    hooks: vec![],
                    mcp_servers: vec![],
                    warnings: vec![],
                    ..Default::default()
                },
                Plugin {
                    id: "disabled-plug".into(),
                    manifest: PluginManifest::default(),
                    root: plugin_root,
                    scope: PluginScope::User,
                    enabled: false,
                    skills: vec![SkillDef {
                        plugin_id: "disabled-plug".into(),
                        name: "skip".into(),
                        qualified_name: "disabled-plug:skip".into(),
                        path: proj_dir.join("CLAUDE.md"),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let claude_entries = discover_active_context_with_home(
            &proj_dir.to_string_lossy(),
            "claude",
            &registry,
            &home_dir,
        );
        assert!(claude_entries
            .iter()
            .any(|e| e.label == "CLAUDE.md" && e.active_for_backend));
        assert!(claude_entries
            .iter()
            .any(|e| e.label == ".claude/CLAUDE.md" && e.active_for_backend));
        assert!(claude_entries
            .iter()
            .any(|e| e.label == ".feather-code/rules/rust.md" && e.active_for_backend));
        assert!(claude_entries
            .iter()
            .any(|e| e.label == "~/.claude/CLAUDE.md" && e.active_for_backend));
        assert!(claude_entries
            .iter()
            .any(|e| e.label == "~/.codex/AGENTS.md" && !e.active_for_backend));
        assert!(claude_entries.iter().any(|e| e.label == "work/AGENTS.md"
            && e.scope == "ancestor"
            && !e.active_for_backend));
        assert!(claude_entries
            .iter()
            .any(|e| e.kind == ContextKind::Skill && e.label == "demo:s1"));
        assert!(claude_entries
            .iter()
            .any(|e| e.kind == ContextKind::Command && e.label == "/demo:c1"));
        assert!(claude_entries
            .iter()
            .any(|e| e.kind == ContextKind::Agent && e.label == "demo:a1"));
        assert!(!claude_entries
            .iter()
            .any(|e| e.label == "disabled-plug:skip"));

        let codex_entries = discover_active_context_with_home(
            &proj_dir.to_string_lossy(),
            "codex",
            &registry,
            &home_dir,
        );
        assert!(codex_entries
            .iter()
            .any(|e| e.label == "~/.codex/AGENTS.md" && e.active_for_backend));
        assert!(codex_entries
            .iter()
            .any(|e| e.label == "CLAUDE.md" && !e.active_for_backend));

        // Antigravity reads both names, in the folder, in `.agents` and in its own home folder.
        for (dir, file) in [
            (&proj_dir, "GEMINI.md"),
            (&proj_dir, ".agents/AGENTS.md"),
            (&home_dir, ".gemini/AGENTS.md"),
            (&home_dir, ".gemini/config/GEMINI.md"),
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "rules").unwrap();
        }
        let active = |backend: &str| -> Vec<String> {
            discover_active_context_with_home(
                &proj_dir.to_string_lossy(),
                backend,
                &PluginRegistry::default(),
                &home_dir,
            )
            .into_iter()
            .filter(|e| e.active_for_backend)
            .map(|e| e.label)
            .collect()
        };
        assert_eq!(
            active("antigravity"),
            [
                "GEMINI.md",
                ".agents/AGENTS.md",
                ".feather-code/rules/rust.md",
                "work/AGENTS.md",
                "~/.gemini/AGENTS.md",
                "~/.gemini/config/GEMINI.md",
            ]
        );
        assert_eq!(
            active("codex"),
            [
                ".feather-code/rules/rust.md",
                "work/AGENTS.md",
                "~/.codex/AGENTS.md"
            ]
        );

        let _ = std::fs::remove_dir_all(&home_dir);
    }

    #[test]
    fn draft_commit_message_heuristics_and_stage_traversal_guard() {
        let doc_entry = vec![ChangeEntry {
            status_code: " M".into(),
            rel_path: "docs/guide.md".into(),
            ..Default::default()
        }];
        let doc_msg = draft_commit_message(&doc_entry, "+Added docs\n");
        assert!(doc_msg.starts_with("docs:"), "was: {doc_msg}");

        let test_entry = vec![ChangeEntry {
            status_code: " M".into(),
            rel_path: "tests/smoke_test.rs".into(),
            ..Default::default()
        }];
        let test_msg = draft_commit_message(&test_entry, "+assert!(true);\n");
        assert!(test_msg.starts_with("test:"), "was: {test_msg}");

        let fix_entry = vec![ChangeEntry {
            status_code: " M".into(),
            rel_path: "src/parser.rs".into(),
            ..Default::default()
        }];
        let fix_msg = draft_commit_message(&fix_entry, "+// fix panic when empty\n");
        assert!(fix_msg.starts_with("fix(parser):"), "was: {fix_msg}");

        assert!(draft_commit_message(&[], "").is_empty());

        let repo = make_temp_dir("stage-guard");
        init_repo(&repo);
        assert!(stage_file(&repo, "../outside.txt").is_err());
        assert!(unstage_file(&repo, "../outside.txt").is_err());
        assert!(recent_commits(&repo, 0).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&repo);
    }
}
