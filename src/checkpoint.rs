//! Turn checkpoints and rewind rollback.
//!
//! Before each turn the files of the working folder are saved: in a git repository as a tree object plus a copy of the
//! index file, elsewhere as a plain copy of the folder. A rewind puts them back. Its rules:
//! - Only files that were certainly not there at the checkpoint are removed, and they go to the Trash. For that, a
//!   checkpoint also lists what it saw but did not save (ignored, large and unreadable files).
//! - Whatever is overwritten is saved first, so a rewind can be undone.
//! - Files are saved byte for byte. Git's own form of a file can differ from the one on disk (line endings, filters).
//! - Branches, commits and the stash are never touched.

use crate::backends::home;
use crate::git_ops::{git_cmd, run_git};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_SNAPSHOT_FILE_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
const MAX_SNAPSHOT_FILES: usize = 2000;
const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB
/// Files and folders looked at in a folder that is not a git repository.
const MAX_SEEN: usize = 20_000;
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules"];
/// Saved checkpoints kept on disk, over all chats.
const KEEP_CHECKPOINTS: usize = 100;
const KEEP_AGE: Duration = Duration::from_secs(14 * 86400);
/// Filters (by the start of their name) that lose nothing, so git's form of a file is enough: the raw one would put
/// large or secret contents into the repository.
const LOSSLESS_FILTERS: &[&str] = &["lfs", "annex", "git-crypt", "transcrypt", "crypt"];
/// Folders looked at for empty ones. Past that, a restore removes no folders at all.
const MAX_FOLDERS: usize = 50_000;
const BACKUP_REFS: &str = "refs/feather-code/rewind-backup/";
const KEEP_BACKUP_REFS: usize = 10;

static SEQ: AtomicU64 = AtomicU64::new(0);

type TrashFn<'a> = &'a dyn Fn(&[PathBuf]) -> Result<(), String>;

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
        /// Tracked files byte for byte as they were on disk, plus untracked ones that are not ignored.
        worktree_tree_oid: String,
        /// Tree of the staged state; None when there was no index, or while a merge had conflicts.
        index_tree_oid: Option<String>,
        /// This checkpoint's own folder: `index` (a copy of the index file, if there was one) and lists of paths:
        /// `kept` (seen but not saved), `unsaved` (those of them too large or unreadable), `private` (files that
        /// only their owner could read), `filtered` (saved in git's form, not as on disk) and `empty` (folders
        /// with nothing in them; absent when there were too many folders to look). `staged` lists blobs that only the
        /// index refers to.
        dir: PathBuf,
        /// Commit and branch checked out; empty when unborn or detached.
        head: String,
        branch: String,
        /// Whether every folder could be listed. If not, nothing counts as new later.
        complete: bool,
    },
    DirSnapshot {
        /// Copies of the files. The list of everything seen is `manifest`, beside it.
        snapshot_dir: PathBuf,
        root: PathBuf,
    },
    /// Files were not saved, and why.
    Unavailable {
        reason: String,
    },
    None,
}

impl CheckpointStorage {
    pub fn is_usable(&self) -> bool {
        matches!(self, Self::GitTree { .. } | Self::DirSnapshot { .. })
    }

    /// The folder on disk that belongs to this checkpoint alone.
    fn own_dir(&self) -> Option<&Path> {
        match self {
            Self::GitTree { dir, .. } => Some(dir),
            Self::DirSnapshot { snapshot_dir, .. } => snapshot_dir.parent(),
            _ => None,
        }
    }

    /// Deletes what was saved, for a turn that never started.
    pub fn discard(&self) {
        if let Some(d) = self.own_dir() {
            let _ = fs::remove_dir_all(d);
        }
    }

    /// Whether an agent working in `cwd` works on the files this checkpoint would restore.
    pub fn shares_files(&self, cwd: &str) -> bool {
        let Ok(cwd) = Path::new(cwd.trim()).canonicalize() else {
            return false;
        };
        match self {
            Self::GitTree { repo_root, .. } => repo_top(&cwd).is_some_and(|top| top == *repo_root),
            Self::DirSnapshot { root, .. } => cwd.starts_with(root) || root.starts_with(&cwd),
            _ => false,
        }
    }

    /// Why files cannot be restored, if so.
    fn missing(&self) -> Option<String> {
        match self {
            Self::Unavailable { reason } => Some(reason.clone()),
            Self::None => Some("no files were saved for this turn".into()),
            _ if !self.own_dir().is_some_and(Path::is_dir) => {
                Some("the saved files of this turn were cleaned up".into())
            }
            _ => None,
        }
    }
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

/// What a restore would do, for the question asked before it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RestorePreview {
    /// Every file that changes, relative to the folder, sorted.
    pub files: Vec<String>,
    /// How many of them were created since and go to the Trash.
    pub trashed: usize,
    pub warnings: Vec<String>,
    /// Set when files cannot be restored at all.
    pub unavailable: Option<String>,
}

impl RestorePreview {
    /// The part of the confirmation that is about files.
    pub fn text(&self) -> String {
        if let Some(why) = &self.unavailable {
            return format!("Files will NOT be restored: {why}.");
        }
        let mut t = match self.files.len() {
            0 => "No files have changed since.".to_string(),
            1 => "1 file will change".to_string(),
            n => format!("{n} files will change"),
        };
        if !self.files.is_empty() {
            if self.trashed > 0 {
                t.push_str(&format!(
                    " ({} created since, moved to Trash)",
                    self.trashed
                ));
            }
            t.push_str(", including edits made outside this chat:");
            for f in self.files.iter().take(8) {
                t.push_str(&format!("\n  {f}"));
            }
            if self.files.len() > 8 {
                t.push_str(&format!("\n  … and {} more", self.files.len() - 8));
            }
        }
        for w in &self.warnings {
            t.push_str(&format!("\n\n{w}"));
        }
        t
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RestoreReport {
    pub written: usize,
    pub trashed: usize,
    pub notes: Vec<String>,
    /// The state from before the restore: restoring it undoes this one.
    pub undo: Option<CheckpointStorage>,
    /// Set when files were not restored at all.
    pub unavailable: Option<String>,
}

impl RestoreReport {
    /// What happened to the files, for the transcript.
    pub fn text(&self) -> String {
        let mut t = match &self.unavailable {
            Some(why) => format!("Files were not restored: {why}."),
            None if self.written + self.trashed == 0 => "No files needed to change.".into(),
            None => format!(
                "Files restored: {}. Moved to Trash: {}.",
                self.written, self.trashed
            ),
        };
        for n in &self.notes {
            t.push_str(&format!("\n{n}"));
        }
        t
    }
}

#[derive(Clone, Debug)]
pub struct RestoreError {
    pub message: String,
    /// Set when files may have changed already: restoring it brings them back.
    pub undo: Option<Box<CheckpointStorage>>,
}

impl From<String> for RestoreError {
    fn from(message: String) -> Self {
        Self {
            message,
            undo: None,
        }
    }
}

/// Base directory for saved checkpoints: `<XDG_DATA_HOME | ~/.local/share>/feather-code/checkpoints`.
pub fn checkpoints_base_dir() -> PathBuf {
    if cfg!(test) {
        // Tests that send turns without naming a folder must not fill, or prune, the person's own.
        return std::env::temp_dir().join(format!("feather-ckpt-default-{}", std::process::id()));
    }
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local").join("share"))
        .join("feather-code")
        .join("checkpoints")
}

// ---------------------------------------------------------------------------
// Folders of saved checkpoints
// ---------------------------------------------------------------------------

/// A checkpoint folder being filled; deleted again unless `keep` is called.
struct NewDir {
    path: PathBuf,
    keep: bool,
}

impl NewDir {
    /// Creates a folder with a name no other checkpoint has, readable by its owner only.
    fn create(base: &Path) -> Result<Self, String> {
        let fail = |e: std::io::Error| format!("cannot write to {}: {e}", base.display());
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(base)
            .map_err(fail)?;
        let base = base.canonicalize().map_err(fail)?;
        loop {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!("{ms:013}-{}-{n}", std::process::id()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self { path, keep: false }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(fail(e)),
            }
        }
    }

    fn keep(mut self) {
        self.keep = true;
    }
}

impl Drop for NewDir {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Deletes old checkpoint folders: past `max_age`, or more than `keep` of them.
fn prune_checkpoints(base: &Path, keep: usize, max_age: Duration) {
    let Ok(rd) = fs::read_dir(base) else { return };
    let mut dirs: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.is_dir().then(|| e.path())?))
        })
        .collect();
    dirs.sort_by(|a, b| b.cmp(a));
    for (i, (time, dir)) in dirs.iter().enumerate() {
        if i >= keep || time.elapsed().is_ok_and(|age| age > max_age) {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

/// Saves the files of `cwd` before a turn.
pub fn capture_checkpoint_fs(cwd: &str) -> CheckpointStorage {
    capture_checkpoint_fs_in(cwd, &checkpoints_base_dir())
}

/// `capture_checkpoint_fs` with an explicit folder for the saved data.
pub fn capture_checkpoint_fs_in(cwd: &str, base: &Path) -> CheckpointStorage {
    let done =
        capture(cwd, base).unwrap_or_else(|reason| CheckpointStorage::Unavailable { reason });
    prune_checkpoints(base, KEEP_CHECKPOINTS, KEEP_AGE);
    done
}

fn capture(cwd: &str, base: &Path) -> Result<CheckpointStorage, String> {
    let cwd = Path::new(cwd.trim())
        .canonicalize()
        .ok()
        .filter(|p| p.is_dir())
        .ok_or("the working folder does not exist")?;
    let top = repo_top(&cwd);
    let root = top.as_deref().unwrap_or(&cwd);
    // The home folder and what is above it: far more than a project, and nothing to roll back wholesale.
    let home = home();
    if home.canonicalize().unwrap_or(home).starts_with(root) {
        return Err(format!(
            "{} is too broad a folder to save before each turn",
            root.display()
        ));
    }
    let dir = NewDir::create(base)?;
    let storage = match top {
        Some(top) => capture_git(&top, &dir.path)?.storage,
        None => capture_dir(&cwd, &dir.path)?,
    };
    dir.keep();
    Ok(storage)
}

fn repo_top(cwd: &Path) -> Option<PathBuf> {
    let out = run_git(git(cwd, None, &["rev-parse", "--show-toplevel"]), None).ok()?;
    PathBuf::from(OsStr::from_bytes(out.strip_suffix(b"\n")?))
        .canonicalize()
        .ok()
        .filter(|p| p.is_dir())
}

/// A git command that runs none of the repository's hooks or monitors, on `index` instead of the real index if given.
fn git(root: &Path, index: Option<&Path>, args: &[&str]) -> Command {
    let mut cmd = git_cmd(root);
    for opt in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.safecrlf=false",
        "core.splitIndex=false",
    ] {
        cmd.args(["-c", opt]);
    }
    cmd.args(args).env("GIT_NO_LAZY_FETCH", "1");
    if let Some(i) = index {
        cmd.env("GIT_INDEX_FILE", i);
    }
    cmd
}

fn git_text(root: &Path, index: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let out = run_git(git(root, index, args), None)?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

fn split_nul(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes.split(|b| *b == 0).filter(|s| !s.is_empty())
}

fn join_nul<'a>(items: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for i in items {
        out.extend_from_slice(i);
        out.push(0);
    }
    out
}

/// The path of a file in the git folder of this worktree.
fn git_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    let out = run_git(git(root, None, &["rev-parse", "--git-path", name]), None)?;
    Ok(root.join(OsStr::from_bytes(out.strip_suffix(b"\n").unwrap_or(&out))))
}

/// Copies an index file with its modification time: git compares that with file times to tell which entries it must
/// not trust, so a copy that looked newer would hide edits made just before.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let time = fs::metadata(from)?.modified()?;
    fs::write(to, fs::read(from)?)?;
    fs::File::options()
        .append(true)
        .open(to)?
        .set_modified(time)
}

/// One file in an index.
struct Entry<'a> {
    path: &'a [u8],
    mode: &'a str,
    oid: &'a str,
    /// Part of a merge conflict.
    conflict: bool,
    /// Marked "assume unchanged" or left out by a sparse checkout: git does not look at the file on disk.
    unwatched: bool,
    sparse: bool,
}

fn list_index(root: &Path, index: &Path) -> Result<Vec<u8>, String> {
    if !index.exists() {
        return Ok(Vec::new());
    }
    run_git(
        git(root, Some(index), &["ls-files", "-v", "-s", "-z"]),
        None,
    )
}

/// Reads the answer of `list_index`: "<tag> <mode> <blob> <stage>\t<path>".
fn entries(list: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    split_nul(list).filter_map(|item| {
        let tab = item.iter().position(|b| *b == b'\t')?;
        let mut f = std::str::from_utf8(&item[..tab]).ok()?.split(' ');
        let (tag, mode, oid, stage) = (f.next()?, f.next()?, f.next()?, f.next()?);
        let sparse = tag.eq_ignore_ascii_case("S");
        let unwatched = sparse || tag.starts_with(|c: char| c.is_ascii_lowercase());
        Some(Entry {
            path: &item[tab + 1..],
            mode,
            oid,
            conflict: stage != "0",
            unwatched,
            sparse,
        })
    })
}

/// The length of an object name in this list, 40 (SHA-1) if it is empty.
fn list_oid_len(list: &[u8]) -> usize {
    entries(list).next().map_or(40, |e| e.oid.len())
}

/// The size of each blob, None for those that are not in the repository.
fn blob_sizes(root: &Path, oids: &[&str]) -> Result<Vec<Option<u64>>, String> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let cmd = git(root, None, &["cat-file", "--batch-check=%(objectsize)"]);
    let out = run_git(cmd, Some((oids.join("\n") + "\n").as_bytes()))?;
    let sizes: Vec<_> = String::from_utf8_lossy(&out)
        .lines()
        .map(|l| l.parse().ok())
        .collect();
    if sizes.len() != oids.len() {
        return Err("Unexpected answer from git cat-file".into());
    }
    Ok(sizes)
}

/// Whether anything can make git's form of a file differ from the one on disk: a setting or an attributes file.
fn may_convert<'a>(
    root: &Path,
    config: &[(String, String)],
    mut files: impl Iterator<Item = &'a [u8]>,
) -> bool {
    let on = |v: &str| !matches!(v, "false" | "no" | "off" | "0");
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(".config"), PathBuf::from);
    config
        .iter()
        .any(|(k, v)| k == "core.attributesfile" || (k == "core.autocrlf" && on(v)))
        || files.any(|f| f.rsplit(|b| *b == b'/').next() == Some(b".gitattributes"))
        || git_path(root, "info/attributes").is_ok_and(|p| p.exists())
        || config_home.join("git/attributes").exists()
        || Path::new("/etc/gitattributes").exists()
}

/// The filter of each path that has one. An encoding conversion counts as a filter too.
fn filters(root: &Path, index: &Path, paths: &[&[u8]]) -> Result<HashMap<Vec<u8>, String>, String> {
    let cmd = git(
        root,
        Some(index),
        &[
            "check-attr",
            "-z",
            "--stdin",
            "filter",
            "working-tree-encoding",
        ],
    );
    let out = run_git(cmd, Some(&join_nul(paths.iter().copied())))?;
    // An empty value is an answer too, so do not skip empty fields here.
    let fields: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let mut map = HashMap::new();
    for f in fields.as_chunks::<3>().0 {
        let value = String::from_utf8_lossy(f[2]);
        if !matches!(&*value, "unspecified" | "unset" | "set" | "") {
            map.entry(f[0].to_vec())
                .or_insert_with(|| value.into_owned());
        }
    }
    Ok(map)
}

/// Stores files as they are on disk, untouched by filters. Returns their blobs in the same order.
fn hash_raw(root: &Path, paths: &[&[u8]]) -> Result<Vec<String>, String> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    // One path a line, in quotes, which allows for line breaks in names.
    let mut input = Vec::new();
    for path in paths {
        input.push(b'"');
        for b in *path {
            match b {
                b'\n' => input.extend_from_slice(b"\\n"),
                b'"' | b'\\' => input.extend_from_slice(&[b'\\', *b]),
                _ => input.push(*b),
            }
        }
        input.extend_from_slice(b"\"\n");
    }
    let out = run_git(
        git(
            root,
            None,
            &["hash-object", "-w", "--no-filters", "--stdin-paths"],
        ),
        Some(&input),
    )?;
    let oids: Vec<String> = String::from_utf8_lossy(&out)
        .lines()
        .map(String::from)
        .collect();
    if oids.len() != paths.len() {
        return Err("Unexpected answer from git hash-object".into());
    }
    Ok(oids)
}

/// Folders below `root` that are empty, without entering `skip` (relative, with a slash at the end). None when there
/// are too many folders to look at, or one cannot be read.
fn empty_folders(root: &Path, skip: &HashSet<&[u8]>) -> Option<Vec<PathBuf>> {
    let mut empty = Vec::new();
    let mut looked = 0;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        looked += 1;
        if looked > MAX_FOLDERS {
            return None;
        }
        let mut any = false;
        for e in fs::read_dir(root.join(&rel)).ok()? {
            let e = e.ok()?;
            any = true;
            if e.file_type().ok()?.is_dir() && e.file_name() != ".git" {
                let sub = rel.join(e.file_name());
                if !skip.contains([sub.as_os_str().as_bytes(), b"/"].concat().as_slice()) {
                    stack.push(sub);
                }
            }
        }
        if !any {
            empty.push(rel);
        }
    }
    Some(empty)
}

struct GitCapture {
    storage: CheckpointStorage,
    /// Untracked files left out for their size, or because they cannot be read.
    unsaved: Vec<Vec<u8>>,
}

fn capture_git(root: &Path, dir: &Path) -> Result<GitCapture, String> {
    let head = git_text(root, None, &["rev-parse", "--verify", "-q", "HEAD"]).unwrap_or_default();
    let branch =
        git_text(root, None, &["symbolic-ref", "-q", "--short", "HEAD"]).unwrap_or_default();

    // Work on a copy of the index. It carries the file times git knows, so unchanged files are not read again.
    let saved = dir.join("index");
    let work = dir.join("work");
    let has_index = match copy_index(&git_path(root, "index")?, &saved) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot read the git index: {e}")),
    };
    // `--missing-ok`: a partial clone does not have every blob.
    let mut index_tree_oid = None;
    let mut changed = Vec::new();
    if has_index {
        copy_index(&saved, &work).map_err(|e| e.to_string())?;
        index_tree_oid = git_text(root, Some(&work), &["write-tree", "--missing-ok"]).ok();
        changed = run_git(
            git(
                root,
                Some(&saved),
                &["diff-files", "--name-only", "--no-relative", "-z"],
            ),
            None,
        )?;
    }
    let changed: HashSet<&[u8]> = split_nul(&changed).collect();
    let config = run_git(
        git(
            root,
            None,
            &[
                "config",
                "-z",
                "--get-regexp",
                "^core\\.(autocrlf|attributesfile|filemode)$",
            ],
        ),
        None,
    )
    .unwrap_or_default();
    let config: Vec<(String, String)> = split_nul(&config)
        .filter_map(|l| {
            String::from_utf8_lossy(l)
                .split_once('\n')
                .map(|(k, v)| (k.into(), v.to_ascii_lowercase()))
        })
        .collect();
    let modes_count = !config
        .iter()
        .rev()
        .find(|(k, _)| k == "core.filemode")
        .is_some_and(|(_, v)| v == "false");

    let (mut unsaved, mut kept, mut private) = (Vec::new(), Vec::new(), Vec::new());
    // Files to save, as (path, mode in the tree, size); links; files that git takes for unchanged, with their blob.
    let (mut take, mut links, mut gone, mut same) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let tree_mode = |meta: &fs::Metadata, tracked: Option<&str>| match tracked {
        Some(m) if !modes_count && m.starts_with("100") => m.to_string(),
        _ if modes_count && meta.mode() & 0o100 != 0 => "100755".into(),
        _ => "100644".into(),
    };
    let list = list_index(root, &saved)?;
    let mut last: &[u8] = b"";
    for e in entries(&list).filter(|e| !e.unwatched && e.mode != "160000") {
        if e.path == last {
            continue; // another side of a conflict
        }
        last = e.path;
        let touched = e.conflict || changed.contains(e.path);
        match fs::symlink_metadata(root.join(OsStr::from_bytes(e.path))) {
            Ok(m) if m.is_file() => {
                if m.mode() & 0o077 == 0 {
                    private.push(e.path);
                }
                if touched {
                    take.push((e.path, tree_mode(&m, Some(e.mode)), m.len()));
                } else {
                    same.push((e, m.len()));
                }
            }
            Ok(m) if m.is_symlink() => {
                if touched {
                    links.push(e.path);
                }
            }
            _ => gone.push(e.path),
        }
    }

    // Untracked files. The size limits keep a stray dataset or disk image out of the repository's object store.
    let mut cmd = git(
        root,
        Some(&saved),
        &["ls-files", "--others", "--exclude-standard", "-z"],
    );
    let out = cmd
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let complete = !String::from_utf8_lossy(&out.stderr).contains("could not open directory");
    let mut total = 0u64;
    for rel in split_nul(&out.stdout) {
        if rel.ends_with(b"/") {
            kept.push(rel); // another repository inside this one
            continue;
        }
        let path = root.join(OsStr::from_bytes(rel));
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            links.push(rel);
            continue;
        }
        let size = meta.len();
        if size > MAX_SNAPSHOT_FILE_BYTES
            || total + size > MAX_SNAPSHOT_TOTAL_BYTES
            || fs::File::open(&path).is_err()
        {
            unsaved.push(rel);
            continue;
        }
        total += size;
        if meta.mode() & 0o077 == 0 {
            private.push(rel);
        }
        take.push((rel, tree_mode(&meta, None), size));
    }

    // Where git converts files, its blob of an unchanged file need not be what is on disk. Line endings always show in
    // the size; for a filter only the contents tell.
    let mut filtered = Vec::new();
    let paths = || {
        take.iter()
            .map(|t| t.0)
            .chain(same.iter().map(|(e, _)| e.path))
    };
    if may_convert(root, &config, paths()) {
        let filter = filters(root, &saved, &paths().collect::<Vec<_>>())?;
        let by_git = |path: &[u8], size: u64| {
            filter.get(path).is_some_and(|f| {
                size > MAX_SNAPSHOT_FILE_BYTES || LOSSLESS_FILTERS.iter().any(|l| f.starts_with(l))
            })
        };
        let sizes = blob_sizes(root, &same.iter().map(|(e, _)| e.oid).collect::<Vec<_>>())?;
        for ((e, size), blob_size) in same.iter().zip(sizes) {
            if by_git(e.path, *size) {
                filtered.push(e.path);
            } else if filter.contains_key(e.path) || blob_size != Some(*size) {
                take.push((e.path, e.mode.to_string(), *size));
            }
        }
        take.retain(|(path, _, size)| {
            let git_does = by_git(path, *size);
            if git_does {
                filtered.push(path);
                links.push(path); // goes the same way as links: `update-index` reads it
            }
            !git_does
        });
    }
    let blobs = hash_raw(root, &take.iter().map(|t| t.0).collect::<Vec<_>>())?;
    let mut lines = Vec::new();
    let zero = "0".repeat(list_oid_len(&list));
    for (mode, oid, path) in gone.iter().map(|p| ("0", &zero, *p)).chain(
        take.iter()
            .zip(&blobs)
            .map(|((p, mode, _), oid)| (mode.as_str(), oid, *p)),
    ) {
        lines.extend_from_slice(format!("{mode} {oid}\t").as_bytes());
        lines.extend_from_slice(path);
        lines.push(0);
    }
    let update = |args: &[&str], input: &[u8]| {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        run_git(
            git(
                root,
                Some(&work),
                &[
                    &["update-index", "--add", "--remove", "--replace", "-z"],
                    args,
                ]
                .concat(),
            ),
            Some(input),
        )
    };
    update(&["--index-info"], &lines)?;
    update(&["--stdin"], &join_nul(links))?;
    let tree = git_text(root, Some(&work), &["write-tree", "--missing-ok"])?;
    let _ = fs::remove_file(&work);

    // Blobs that no commit holds: `git gc` may drop them once nothing is staged any more. Those that are missing
    // already (partial clones) are not this checkpoint's concern.
    let staged = if head.is_empty() || !has_index {
        Vec::new()
    } else {
        run_git(
            git(
                root,
                Some(&saved),
                &[
                    "diff-index",
                    "--cached",
                    "--raw",
                    "--no-abbrev",
                    "--no-renames",
                    "-z",
                    "HEAD",
                ],
            ),
            None,
        )?
    };
    let mut staged: Vec<&str> = split_nul(&staged)
        .filter(|l| l.starts_with(b":"))
        .filter_map(|l| std::str::from_utf8(l).ok()?.split(' ').nth(3))
        .chain(
            entries(&list)
                .filter(|e| e.conflict || head.is_empty())
                .map(|e| e.oid),
        )
        .filter(|oid| oid.bytes().any(|b| b != b'0'))
        .collect();
    staged.sort_unstable();
    staged.dedup();
    let sizes = blob_sizes(root, &staged)?;
    let staged: Vec<&[u8]> = staged
        .iter()
        .zip(sizes)
        .filter(|(_, s)| s.is_some())
        .map(|(o, _)| o.as_bytes())
        .collect();

    // What else is there. Ignored folders are named as a whole, so this does not list node_modules. A folder that is
    // not ignored itself but only holds ignored files comes before those files; skip it, or new files in it would
    // count as old.
    let ignored = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ];
    let ignored = run_git(git(root, Some(&saved), &ignored), None)?;
    let mut ignored = split_nul(&ignored).peekable();
    while let Some(rel) = ignored.next() {
        if !(rel.ends_with(b"/") && ignored.peek().is_some_and(|n| n.starts_with(rel))) {
            kept.push(rel);
        }
    }
    kept.extend(&unsaved);
    let write = |name: &str, list: &[&[u8]]| {
        fs::write(dir.join(name), join_nul(list.iter().copied()))
            .map_err(|e| format!("cannot save the checkpoint: {e}"))
    };
    write("kept", &kept)?;
    write("unsaved", &unsaved)?;
    write("private", &private)?;
    write("filtered", &filtered)?;
    write("staged", &staged)?;
    if let Some(empty) = empty_folders(root, &kept.iter().copied().collect()) {
        write(
            "empty",
            &empty
                .iter()
                .map(|p| p.as_os_str().as_bytes())
                .collect::<Vec<_>>(),
        )?;
    }

    Ok(GitCapture {
        storage: CheckpointStorage::GitTree {
            repo_root: root.to_path_buf(),
            worktree_tree_oid: tree,
            index_tree_oid,
            dir: dir.to_path_buf(),
            head,
            branch,
            complete,
        },
        unsaved: unsaved.iter().map(|r| r.to_vec()).collect(),
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    /// A regular file whose contents are saved.
    Saved,
    /// A regular file that is too large or cannot be read.
    Unsaved,
    Folder,
    /// Links, special files and folders that are not entered.
    Other,
}

struct SeenFile {
    rel: PathBuf,
    kind: Seen,
    mode: u32,
    /// A plain file or a link, which is what may go to the Trash.
    file_or_link: bool,
}

/// Everything below `root` except `skip`, and whether all folders could be listed. `None` past `MAX_SEEN` entries, or,
/// with `to_save`, as soon as there is more to copy than a snapshot takes.
fn walk(root: &Path, skip: &Path, to_save: bool) -> Option<(Vec<SeenFile>, bool)> {
    let mut seen = Vec::new();
    let mut complete = true;
    let (mut files, mut bytes) = (0usize, 0u64);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for entry in rd {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            let path = entry.path();
            if path == skip {
                continue;
            }
            // Without metadata it still was there, so it is listed either way.
            let meta = fs::symlink_metadata(&path).ok();
            let is_file = meta.as_ref().is_some_and(fs::Metadata::is_file);
            let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
            let size = meta.as_ref().map_or(0, fs::Metadata::len);
            let mut kind = Seen::Other;
            if is_dir
                && !path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|n| SKIP_DIRS.contains(&n))
            {
                kind = Seen::Folder;
                stack.push(path.clone());
            } else if is_file && size > MAX_SNAPSHOT_FILE_BYTES {
                kind = Seen::Unsaved;
            } else if is_file {
                kind = Seen::Saved;
                files += 1;
                bytes += size;
            }
            seen.push(SeenFile {
                rel: path.strip_prefix(root).ok()?.to_path_buf(),
                kind,
                mode: meta.as_ref().map_or(0, |m| m.mode() & 0o7777),
                file_or_link: is_file || meta.as_ref().is_some_and(fs::Metadata::is_symlink),
            });
            if seen.len() > MAX_SEEN
                || (to_save && (files > MAX_SNAPSHOT_FILES || bytes > MAX_SNAPSHOT_TOTAL_BYTES))
            {
                return None;
            }
        }
    }
    Some((seen, complete))
}

fn capture_dir(root: &Path, dir: &Path) -> Result<CheckpointStorage, String> {
    let (mut seen, complete) = walk(root, dir.parent().unwrap_or(dir), true).ok_or_else(|| {
        format!(
            "the folder is too large to save before each turn (over {MAX_SNAPSHOT_FILES} files or {} MB); \
             a git repository has no such limit",
            MAX_SNAPSHOT_TOTAL_BYTES >> 20
        )
    })?;
    let files = dir.join("files");
    let fail = |e: std::io::Error| format!("cannot save the checkpoint: {e}");
    fs::create_dir(&files).map_err(fail)?;
    let mut manifest = format!("{}\0", if complete { "complete" } else { "partial" }).into_bytes();
    for f in &mut seen {
        if f.kind == Seen::Saved {
            let to = files.join(&f.rel);
            fs::create_dir_all(to.parent().unwrap_or(&files)).map_err(fail)?;
            if fs::copy(root.join(&f.rel), &to).is_err() {
                let _ = fs::remove_file(&to);
                f.kind = Seen::Unsaved;
            }
        }
        let kind = match f.kind {
            Seen::Saved => 'f',
            Seen::Unsaved => 'u',
            Seen::Folder => 'd',
            Seen::Other => 'o',
        };
        manifest.extend_from_slice(format!("{kind} {:o} ", f.mode).as_bytes());
        manifest.extend_from_slice(f.rel.as_os_str().as_bytes());
        manifest.push(0);
    }
    fs::write(dir.join("manifest"), manifest).map_err(fail)?;
    Ok(CheckpointStorage::DirSnapshot {
        snapshot_dir: files,
        root: root.to_path_buf(),
    })
}

type Manifest = HashMap<PathBuf, (Seen, u32)>;

/// The files a folder snapshot saw, and whether that is all there was.
fn read_manifest(snapshot_dir: &Path) -> Result<(Manifest, bool), String> {
    let path = snapshot_dir.with_file_name("manifest");
    let data = fs::read(&path)
        .map_err(|e| format!("The checkpoint cannot be read: {}: {e}", path.display()))?;
    let bad = || format!("The checkpoint is damaged: {}", path.display());
    let mut items = split_nul(&data);
    let complete = items.next().ok_or_else(bad)? == b"complete";
    let mut map = HashMap::new();
    for item in items {
        let mut f = item.splitn(3, |b| *b == b' ');
        let kind = match f.next() {
            Some(b"f") => Seen::Saved,
            Some(b"u") => Seen::Unsaved,
            Some(b"d") => Seen::Folder,
            Some(b"o") => Seen::Other,
            _ => return Err(bad()),
        };
        let mode = f
            .next()
            .and_then(|m| u32::from_str_radix(std::str::from_utf8(m).ok()?, 8).ok())
            .ok_or_else(bad)?;
        map.insert(
            PathBuf::from(OsStr::from_bytes(f.next().ok_or_else(bad)?)),
            (kind, mode),
        );
    }
    Ok((map, complete))
}

// ---------------------------------------------------------------------------
// Restore
// ---------------------------------------------------------------------------

/// The changes a restore makes. Paths are absolute, below `root`.
#[derive(Default)]
struct Plan {
    root: PathBuf,
    /// Files to put back.
    write: Vec<PathBuf>,
    /// Files created since the checkpoint.
    trash: Vec<PathBuf>,
    /// Files in the way of `write` that the backup does not hold, so they go to the Trash too.
    replaced: Vec<PathBuf>,
    /// Files whose contents stay, but that others can read now and could not before.
    lock_down: Vec<PathBuf>,
    /// Mode and blob for each file in `write` (git only).
    blobs: Vec<(String, String)>,
    /// Folders that were there at the checkpoint, so they stay even when they end up empty. None: unknown, keep all.
    old_dirs: Option<HashSet<PathBuf>>,
    warnings: Vec<String>,
}

extern "C" {
    fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
}

impl Plan {
    fn preview(&self) -> RestorePreview {
        let mut files: Vec<String> = self
            .write
            .iter()
            .chain(&self.trash)
            .chain(&self.lock_down)
            .map(|p| {
                p.strip_prefix(&self.root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        files.sort();
        RestorePreview {
            files,
            trashed: self.trash.len(),
            warnings: self.warnings.clone(),
            unavailable: None,
        }
    }

    fn warn_unsaved(&mut self, n: usize) {
        if n > 0 {
            self.warnings.push(format!("Not saved with this checkpoint, so left as they are: {n} large or unreadable files."));
        }
    }

    /// Finds what would make the restore fail half-way, while nothing has changed yet.
    fn check(&self) -> Result<(), String> {
        let leaving: HashSet<&Path> = self
            .trash
            .iter()
            .chain(&self.replaced)
            .map(PathBuf::as_path)
            .collect();
        let in_the_way = |p: &Path| {
            format!(
                "{} is in the way of a file to restore. Move it, then try again.",
                p.display()
            )
        };
        for path in &self.write {
            let rel = path
                .strip_prefix(&self.root)
                .map_err(|_| in_the_way(path))?;
            if rel.as_os_str().is_empty()
                || rel.components().any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(format!(
                    "Refusing the path {} in a checkpoint",
                    rel.display()
                ));
            }
            // Parents: folders, or files that leave first. Never through a link.
            let mut at = self.root.clone();
            for part in rel.parent().into_iter().flat_map(Path::components) {
                at.push(part);
                match fs::symlink_metadata(&at) {
                    Ok(m) if m.is_dir() => {}
                    Ok(_) if !leaving.contains(at.as_path()) => return Err(in_the_way(&at)),
                    _ => break,
                }
            }
            // A folder where the file goes: every file in it must be leaving.
            let mut stack = vec![path.clone()];
            while let Some(p) = stack.pop() {
                let Ok(m) = fs::symlink_metadata(&p) else {
                    continue;
                };
                if m.is_dir() {
                    let rd = fs::read_dir(&p).map_err(|_| in_the_way(&p))?;
                    stack.extend(rd.flatten().map(|e| e.path()));
                } else if p != *path && !leaving.contains(p.as_path()) {
                    return Err(in_the_way(&p));
                }
            }
        }
        // Replacing or moving a file takes write access to its folder.
        let mut dirs = HashSet::new();
        for path in self.write.iter().chain(&self.trash).chain(&self.replaced) {
            let dir = path
                .ancestors()
                .skip(1)
                .find(|d| d.is_dir())
                .unwrap_or(&self.root);
            if dirs.insert(dir) {
                let c = std::ffi::CString::new(dir.as_os_str().as_bytes())
                    .map_err(|e| e.to_string())?;
                // SAFETY: a valid C string; 3 is W_OK | X_OK.
                if unsafe { access(c.as_ptr(), 3) } != 0 {
                    return Err(format!("The folder {} is not writable", dir.display()));
                }
            }
        }
        Ok(())
    }

    /// Moves what must leave to the Trash, and removes folders created since that end up empty.
    fn clear(&self, trash_fn: TrashFn) -> Result<(), String> {
        let all: Vec<PathBuf> = self.trash.iter().chain(&self.replaced).cloned().collect();
        if all.is_empty() {
            return Ok(());
        }
        trash_fn(&all).map_err(|e| {
            format!(
                "Rewind stopped before restoring any file: {e}. Files it moved are in the Trash."
            )
        })?;
        let Some(old_dirs) = &self.old_dirs else {
            return Ok(());
        };
        for p in &all {
            for d in p
                .ancestors()
                .skip(1)
                .take_while(|d| *d != self.root && d.starts_with(&self.root))
            {
                if old_dirs.contains(d) || fs::remove_dir(d).is_err() {
                    break;
                }
            }
        }
        Ok(())
    }
}

/// What restoring `storage` would change. Fails when the restore would.
pub fn preview_restore(storage: &CheckpointStorage) -> Result<RestorePreview, String> {
    if let Some(reason) = storage.missing() {
        return Ok(RestorePreview {
            unavailable: Some(reason),
            ..Default::default()
        });
    }
    let plan = match storage {
        CheckpointStorage::DirSnapshot { snapshot_dir, root } => plan_dir(snapshot_dir, root)?.0,
        _ => {
            let now = NewDir::create(
                storage
                    .own_dir()
                    .and_then(Path::parent)
                    .ok_or("The checkpoint has no folder")?,
            )?;
            plan_git(storage, &now.path)?.0
        }
    };
    plan.check()?;
    Ok(plan.preview())
}

/// Puts the files of `storage` back; files created since go to the Trash.
pub fn restore(storage: &CheckpointStorage) -> Result<RestoreReport, RestoreError> {
    restore_with_trash(storage, &crate::sys::trash)
}

pub fn restore_with_trash(
    storage: &CheckpointStorage,
    trash_fn: TrashFn,
) -> Result<RestoreReport, RestoreError> {
    if let Some(reason) = storage.missing() {
        return Ok(RestoreReport {
            unavailable: Some(reason),
            ..Default::default()
        });
    }
    let base = storage
        .own_dir()
        .and_then(Path::parent)
        .ok_or_else(|| "The checkpoint has no folder".to_string())?;
    let now = NewDir::create(base)?;
    match storage {
        CheckpointStorage::DirSnapshot { snapshot_dir, root } => {
            restore_dir(snapshot_dir, root, now, trash_fn)
        }
        _ => restore_git(storage, now, trash_fn),
    }
}

/// Holds git's own lock on the index, so no other git command changes it meanwhile.
struct IndexLock {
    index: PathBuf,
    lock: PathBuf,
    held: bool,
}

impl IndexLock {
    fn take(index: PathBuf) -> Result<Self, String> {
        let mut lock = OsString::from(&index);
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        match fs::File::options().write(true).create_new(true).open(&lock) {
            Ok(_) => Ok(Self { index, lock, held: true }),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(format!(
                "Another git command is using this repository. Wait for it to finish, then try again. \
                 If none is running, delete {}.",
                lock.display()
            )),
            Err(e) => Err(format!("Cannot lock the git index: {e}")),
        }
    }

    /// Replaces the index by the saved copy, or removes it when there was none.
    fn install(mut self, saved: &Path) -> std::io::Result<()> {
        if !saved.exists() {
            return match fs::remove_file(&self.index) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        copy_index(saved, &self.lock)?;
        if let Ok(m) = fs::metadata(&self.index) {
            fs::set_permissions(&self.lock, m.permissions())?;
        }
        fs::rename(&self.lock, &self.index)?;
        self.held = false;
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        if self.held {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

/// Compares the repository with a checkpoint. Saves the present state into `now_dir` on the way: it is the backup.
fn plan_git(
    storage: &CheckpointStorage,
    now_dir: &Path,
) -> Result<(Plan, CheckpointStorage), String> {
    let CheckpointStorage::GitTree {
        repo_root,
        worktree_tree_oid,
        dir,
        head,
        branch,
        complete,
        ..
    } = storage
    else {
        return Err("Not a git checkpoint".into());
    };
    if repo_top(repo_root).as_ref() != Some(repo_root) {
        return Err(format!(
            "The repository {} no longer exists",
            repo_root.display()
        ));
    }
    let list = |name: &str| {
        fs::read(dir.join(name)).map_err(|e| format!("The checkpoint is damaged: {name}: {e}"))
    };
    let kept_list = list("kept")?;
    let kept: HashSet<&[u8]> = split_nul(&kept_list).collect();
    let was_there = |rel: &[u8]| {
        kept.contains(rel)
            || rel
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'/' && kept.contains(&rel[..=i]))
    };

    let now = capture_git(repo_root, now_dir)?;
    let CheckpointStorage::GitTree {
        worktree_tree_oid: now_tree,
        head: now_head,
        branch: now_branch,
        ..
    } = &now.storage
    else {
        return Err("Not a git checkpoint".into());
    };

    let mut plan = Plan {
        root: repo_root.clone(),
        ..Default::default()
    };
    // A folder with saved files gets them back in any case; what matters here is the others.
    if let Ok(empty) = fs::read(dir.join("empty")) {
        plan.old_dirs = Some(
            split_nul(&empty)
                .chain(kept.iter().copied())
                .flat_map(|rel| Path::new(OsStr::from_bytes(rel)).ancestors())
                .map(|d| repo_root.join(d))
                .collect(),
        );
    }
    if head != now_head || branch != now_branch {
        let name = |branch: &str, head: &str| match (branch, head.get(..7)) {
            ("", Some(h)) => format!("commit {h}"),
            (b, Some(h)) => format!("{b} at {h}"),
            (b, None) => format!("{b} without commits"),
        };
        plan.warnings.push(format!(
            "Commits or the branch changed since: it was {}, now {}. Those stay as they are; only files and staged \
             changes go back.",
            name(branch, head),
            name(now_branch, now_head)
        ));
    }
    plan.warn_unsaved(split_nul(&list("unsaved")?).count());

    let (then_list, now_list) = (
        list_index(repo_root, &dir.join("index"))?,
        list_index(repo_root, &now_dir.join("index"))?,
    );
    let sparse: HashSet<&[u8]> = entries(&then_list)
        .filter(|e| e.sparse)
        .map(|e| e.path)
        .collect();
    let unwatched_now: HashSet<&[u8]> = entries(&now_list)
        .filter(|e| e.unwatched)
        .map(|e| e.path)
        .collect();
    let abs = |rel: &[u8]| repo_root.join(OsStr::from_bytes(rel));
    let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
    let mut writes: HashSet<&[u8]> = HashSet::new();
    let mut left = 0usize;
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--raw",
        "--no-renames",
        "--no-abbrev",
        now_tree,
        worktree_tree_oid,
    ];
    let diff = run_git(git(repo_root, None, &args), None)
        .map_err(|e| format!("The checkpoint is no longer in the repository: {e}"))?;
    let mut items = split_nul(&diff);
    // ":<mode now> <mode then> <blob now> <blob then> <status>", then the path.
    while let (Some(info), Some(rel)) = (items.next(), items.next()) {
        let info = String::from_utf8_lossy(info);
        let f: Vec<&str> = info.trim_start_matches(':').split(' ').collect();
        let [mode_now, mode_then, _, blob, status] = f[..] else {
            return Err("Unexpected answer from git diff-tree".into());
        };
        let path = abs(rel);
        if mode_now == "160000" || mode_then == "160000" {
            left += 1; // a submodule or a repository inside this one
        } else if status == "D" {
            if exists(&path) {
                if *complete && !was_there(rel) {
                    plan.trash.push(path);
                } else {
                    left += 1;
                }
            }
        } else if !sparse.contains(rel) {
            // On disk but not in the backup: ignored, too large, or marked for git not to look at.
            if (status == "A" || unwatched_now.contains(rel))
                && fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir())
            {
                plan.replaced.push(path.clone());
            }
            plan.blobs.push((mode_then.to_string(), blob.to_string()));
            writes.insert(rel);
            plan.write.push(path);
        }
    }
    // New files that are too large for the backup are not in either tree.
    for rel in now
        .unsaved
        .iter()
        .filter(|r| !writes.contains(r.as_slice()))
    {
        if *complete && !was_there(rel) {
            plan.trash.push(abs(rel));
        }
    }
    if left > 0 {
        plan.warnings.push(format!(
            "Left as they are: {left} changed items that may be older than this turn, or are repositories of their own."
        ));
    }

    // Private files with the same contents: git does not see that others can read them now.
    for rel in
        split_nul(&list("private")?).filter(|r| !writes.contains(r) && !unwatched_now.contains(r))
    {
        let path = abs(rel);
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.mode() & 0o077 != 0) {
            plan.lock_down.push(path);
        }
    }

    // Everything needed must still be in the repository (`git gc` may have dropped it).
    let staged = list("staged")?;
    let mut need: Vec<&str> = plan.blobs.iter().map(|b| b.1.as_str()).collect();
    need.extend(split_nul(&staged).filter_map(|o| std::str::from_utf8(o).ok()));
    if blob_sizes(repo_root, &need)?.contains(&None) {
        return Err(
            "Git has cleaned up part of this checkpoint, so its files cannot be restored".into(),
        );
    }
    Ok((plan, now.storage))
}

/// Records `storage` as a commit under a private ref, so it survives `git gc` and this app. Returns the ref.
fn backup_ref(storage: &CheckpointStorage) -> Result<String, String> {
    let CheckpointStorage::GitTree {
        repo_root,
        worktree_tree_oid,
        index_tree_oid,
        head,
        ..
    } = storage
    else {
        return Err("Not a git checkpoint".into());
    };
    let commit = |tree: &str, parents: &[&str], message: &str| {
        let mut cmd = git(repo_root, None, &["commit-tree", tree, "-m", message]);
        for p in parents.iter().filter(|p| !p.is_empty()) {
            cmd.args(["-p", p]);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "feather-code")
                .env(format!("GIT_{who}_EMAIL"), "feather-code@localhost");
        }
        run_git(cmd, None).map(|o| String::from_utf8_lossy(&o).trim().to_string())
    };
    let staged = match index_tree_oid {
        Some(tree) => commit(
            tree,
            &[head],
            "Staged changes before a rewind in feather-code",
        )?,
        None => String::new(),
    };
    let files = commit(
        worktree_tree_oid,
        &[head, &staged],
        "Files before a rewind in feather-code",
    )?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let name = format!(
        "{BACKUP_REFS}{ms:013}-{}",
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    git_text(repo_root, None, &["update-ref", &name, &files])?;
    if let Ok(refs) = git_text(
        repo_root,
        None,
        &[
            "for-each-ref",
            "--sort=-refname",
            "--format=%(refname)",
            BACKUP_REFS,
        ],
    ) {
        for old in refs.lines().skip(KEEP_BACKUP_REFS) {
            let _ = git_text(repo_root, None, &["update-ref", "-d", old]);
        }
    }
    Ok(name)
}

fn restore_git(
    storage: &CheckpointStorage,
    now: NewDir,
    trash_fn: TrashFn,
) -> Result<RestoreReport, RestoreError> {
    let CheckpointStorage::GitTree {
        repo_root,
        worktree_tree_oid,
        dir,
        ..
    } = storage
    else {
        return Err("Not a git checkpoint".to_string().into());
    };
    let lock = IndexLock::take(git_path(repo_root, "index")?)?;
    let (plan, backup) = plan_git(storage, &now.path)?;
    plan.check()?;
    // Files saved in git's form are written by git, from an index of their own. The others are written as they are.
    let names = |name: &str| -> HashSet<PathBuf> {
        let list = fs::read(dir.join(name)).unwrap_or_default();
        split_nul(&list)
            .map(|r| repo_root.join(OsStr::from_bytes(r)))
            .collect()
    };
    let (filtered, private) = (names("filtered"), names("private"));
    let by_git: Vec<&[u8]> = plan
        .write
        .iter()
        .filter(|p| filtered.contains(*p))
        .filter_map(|p| Some(p.strip_prefix(repo_root).ok()?.as_os_str().as_bytes()))
        .collect();
    let target = now.path.join("target");
    if !by_git.is_empty() {
        git_text(repo_root, Some(&target), &["read-tree", worktree_tree_oid])?;
    }
    let name = backup_ref(&backup)
        .map_err(|e| format!("Cannot save the present files, so nothing was changed: {e}"))?;
    now.keep();

    // From here on files change.
    let how = format!(
        "Your files from before the rewind are saved in git as {name}. To get them back, choose \"Undo last rewind\" in \
         the command palette, or run: git restore --source={name} --worktree -- ."
    );
    let failed = |e: String| RestoreError {
        message: format!("{e}\n\n{how}"),
        undo: Some(Box::new(backup.clone())),
    };
    plan.clear(trash_fn).map_err(failed)?;

    let modes: Vec<Option<u32>> = plan
        .write
        .iter()
        .map(|p| {
            fs::symlink_metadata(p)
                .ok()
                .filter(fs::Metadata::is_file)
                .map(|m| m.mode() & 0o7777)
        })
        .collect();
    let part_way = |e: String| failed(format!("The rewind stopped part-way: {e}"));
    let raw: Vec<_> = plan
        .write
        .iter()
        .zip(&plan.blobs)
        .filter(|(p, _)| !filtered.contains(*p))
        .collect();
    write_blobs(repo_root, &raw).map_err(part_way)?;
    // After the others, since those may include the .gitattributes that tell how.
    if !by_git.is_empty() {
        let mut cmd = git(
            repo_root,
            Some(&target),
            &["-c", "core.sparseCheckout=false"],
        );
        cmd.args(["checkout-index", "-f", "-z", "--stdin"]);
        run_git(cmd, Some(&join_nul(by_git))).map_err(part_way)?;
        let _ = fs::remove_file(&target);
    }
    for ((path, (tree_mode, _)), old) in plan.write.iter().zip(&plan.blobs).zip(modes) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Err(part_way(format!("{} was not written", path.display())));
        };
        if !meta.is_file() {
            continue;
        }
        // Git only knows "executable or not". Keep the rest of the mode, above all "nobody else may read this".
        let mode = if tree_mode == "100755" { 0o777 } else { 0o666 } & !umask();
        let want = match old {
            _ if private.contains(path) => mode & 0o700,
            Some(o) if (o & 0o111 == 0) == (mode & 0o111 == 0) => o,
            Some(o) if o & 0o077 == 0 => mode & 0o700,
            _ => mode,
        };
        if want != meta.mode() & 0o7777 {
            fs::set_permissions(path, fs::Permissions::from_mode(want))
                .map_err(|e| part_way(format!("{}: {e}", path.display())))?;
        }
    }
    for path in &plan.lock_down {
        if let Ok(m) = fs::symlink_metadata(path) {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(m.mode() & 0o700));
        }
    }
    lock.install(&dir.join("index"))
        .map_err(|e| failed(format!("Files are restored, but not what was staged: {e}")))?;
    let _ = git_text(repo_root, None, &["update-index", "-q", "--refresh"]);

    let mut notes = plan.warnings.clone();
    notes.push(how.clone());
    Ok(RestoreReport {
        written: plan.write.len() + plan.lock_down.len(),
        trashed: plan.trash.len(),
        notes,
        undo: Some(backup),
        unavailable: None,
    })
}

/// The permissions that new files do not get.
fn umask() -> u32 {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mask = status.lines().find_map(|l| l.strip_prefix("Umask:"));
    mask.and_then(|m| u32::from_str_radix(m.trim(), 8).ok())
        .unwrap_or(0o022)
}

/// Writes blobs to files and links exactly as they are, one at a time. The files are private until their mode is set.
fn write_blobs(root: &Path, files: &[(&PathBuf, &(String, String))]) -> Result<(), String> {
    use std::io::{BufRead, Read, Write};
    if files.is_empty() {
        return Ok(());
    }
    let mut child = git(root, None, &["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let (Some(mut input), Some(out)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("cannot talk to git".into());
    };
    let done = std::thread::scope(|s| {
        s.spawn(move || {
            files
                .iter()
                .try_for_each(|(_, (_, oid))| writeln!(input, "{oid}"))
                .is_ok()
        });
        let mut out = std::io::BufReader::new(out);
        files.iter().try_for_each(|(path, (mode, oid))| {
            let fail = |e: std::io::Error| format!("{}: {e}", path.display());
            // "<blob> blob <size>", the contents, a line break.
            let mut head = String::new();
            out.read_line(&mut head).map_err(fail)?;
            let size: u64 = match head.trim_end().split(' ').collect::<Vec<_>>()[..] {
                [_, "blob", size] => size
                    .parse()
                    .map_err(|_| "Unexpected answer from git cat-file")?,
                _ => return Err(format!("{}: git has no blob {oid}", path.display())),
            };
            let mut data = Vec::new();
            (&mut out).take(size).read_to_end(&mut data).map_err(fail)?;
            let mut end = [0];
            out.read_exact(&mut end).map_err(fail)?;
            if data.len() as u64 != size {
                return Err(format!("{}: git stopped early", path.display()));
            }
            // A link here now is in the backup. Take it away, so that nothing is written through it.
            match fs::symlink_metadata(path) {
                Ok(m) if m.is_dir() => remove_empty_dirs(path).map_err(fail)?,
                Ok(m) if m.is_symlink() || mode == "120000" => {
                    fs::remove_file(path).map_err(fail)?
                }
                _ => {}
            }
            if mode == "120000" {
                fs::create_dir_all(path.parent().unwrap_or(root)).map_err(fail)?;
                std::os::unix::fs::symlink(OsStr::from_bytes(&data), path).map_err(fail)
            } else {
                crate::sys::write_atomic_private(path, &data)
                    .map_err(|e| format!("{}: {e}", path.display()))
            }
        })
        // Dropping `out` here lets git, and with it the thread above, end after an error.
    });
    let _ = child.wait();
    done
}

/// Compares a folder with its snapshot. Also returns the mode each file of `write` gets.
fn plan_dir(snapshot_dir: &Path, root: &Path) -> Result<(Plan, Vec<u32>), String> {
    if root.canonicalize().ok().as_deref() != Some(root) || !root.is_dir() {
        return Err(format!("The folder {} no longer exists", root.display()));
    }
    let (manifest, complete) = read_manifest(snapshot_dir)?;
    let mut plan = Plan {
        root: root.to_path_buf(),
        ..Default::default()
    };
    plan.old_dirs = complete.then(|| {
        manifest
            .iter()
            .filter(|(_, (k, _))| *k == Seen::Folder)
            .map(|(rel, _)| root.join(rel))
            .collect()
    });
    let mut writes = Vec::new();
    for (rel, (kind, mode)) in &manifest {
        if *kind != Seen::Saved {
            continue;
        }
        let path = root.join(rel);
        let saved = snapshot_dir.join(rel);
        let saved_len = fs::metadata(&saved)
            .map_err(|e| format!("The checkpoint is damaged: {}: {e}", rel.display()))?
            .len();
        let same = fs::symlink_metadata(&path).is_ok_and(|m| {
            m.is_file()
                && m.len() == saved_len
                && m.mode() & 0o7777 == *mode
                && matches!((fs::read(&path), fs::read(&saved)), (Ok(a), Ok(b)) if a == b)
        });
        if !same {
            writes.push((path, *mode));
        }
    }
    writes.sort();
    let mut modes = Vec::new();
    for (path, mode) in writes {
        plan.write.push(path);
        modes.push(mode);
    }
    plan.warn_unsaved(
        manifest
            .values()
            .filter(|(k, _)| *k == Seen::Unsaved)
            .count(),
    );
    let base = snapshot_dir.ancestors().nth(2).unwrap_or(snapshot_dir);
    match walk(root, base, false) {
        Some((now, _)) if complete => {
            plan.trash = now
                .into_iter()
                .filter(|f| f.file_or_link && !manifest.contains_key(&f.rel))
                .map(|f| root.join(f.rel))
                .collect();
            plan.trash.sort();
        }
        _ => plan.warnings.push(
            "The folder could not be listed completely, so files created since are left in place."
                .into(),
        ),
    }
    Ok((plan, modes))
}

fn restore_dir(
    snapshot_dir: &Path,
    root: &Path,
    now: NewDir,
    trash_fn: TrashFn,
) -> Result<RestoreReport, RestoreError> {
    let (mut plan, modes) = plan_dir(snapshot_dir, root)?;
    if plan.write.is_empty() && plan.trash.is_empty() {
        return Ok(RestoreReport {
            notes: plan.warnings,
            ..Default::default()
        });
    }
    let backup = capture_dir(root, &now.path).ok();
    let backed_up = match &backup {
        Some(CheckpointStorage::DirSnapshot { snapshot_dir, .. }) => read_manifest(snapshot_dir)?.0,
        _ => Manifest::new(),
    };
    for path in &plan.write {
        let held = path
            .strip_prefix(root)
            .is_ok_and(|r| backed_up.get(r).is_some_and(|(k, _)| *k == Seen::Saved));
        if !held && fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()) {
            plan.replaced.push(path.clone());
        }
    }
    plan.check()?;
    if backup.is_some() {
        now.keep();
    }

    // From here on files change.
    let how = if backup.is_some() {
        "To get the files from before the rewind back, choose \"Undo last rewind\" in the command palette."
    } else {
        "The files it replaced are in the Trash."
    };
    let failed = |e: String| RestoreError {
        message: format!("{e}\n\n{how}"),
        undo: backup.clone().map(Box::new),
    };
    plan.clear(trash_fn).map_err(failed)?;
    for (path, mode) in plan.write.iter().zip(&modes) {
        let write = || -> Result<(), String> {
            let data =
                fs::read(snapshot_dir.join(path.strip_prefix(root).map_err(|e| e.to_string())?))
                    .map_err(|e| e.to_string())?;
            if path.is_dir() {
                remove_empty_dirs(path).map_err(|e| e.to_string())?;
            }
            crate::sys::write_atomic_private(path, &data)?;
            fs::set_permissions(path, fs::Permissions::from_mode(*mode)).map_err(|e| e.to_string())
        };
        write().map_err(|e| {
            failed(format!(
                "The rewind stopped part-way at {}: {e}",
                path.display()
            ))
        })?;
    }
    let mut notes = plan.warnings.clone();
    notes.push(how.into());
    Ok(RestoreReport {
        written: plan.write.len(),
        trashed: plan.trash.len(),
        notes,
        undo: backup.clone(),
        unavailable: None,
    })
}

/// Removes a folder that holds nothing but folders; anything else makes it fail.
fn remove_empty_dirs(dir: &Path) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        remove_empty_dirs(&e?.path())?;
    }
    fs::remove_dir(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn make_temp_dir(name: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-ckpt-test-{}-{}-{seq}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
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

        let base = make_temp_dir("git-preserve-base");
        let storage = capture_checkpoint_fs_in(&repo.to_string_lossy(), &base);
        match &storage {
            CheckpointStorage::GitTree {
                index_tree_oid,
                worktree_tree_oid,
                ..
            } => {
                assert!(index_tree_oid.is_some());
                let saved = run_git(&repo, &["ls-tree", "-r", "--name-only", worktree_tree_oid]);
                assert!(saved.contains("pre_untracked.txt"));
                assert!(!saved.contains("debug.log"));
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
        let report = restore_with_trash(&storage, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!((report.written, report.trashed), (3, 1));

        // Verify working tree restored
        assert_eq!(
            std::fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "v2\n"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("staged.txt")).unwrap(),
            "s3\n"
        );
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
        assert!(
            status.contains("?? pre_untracked.txt"),
            "status was: {status}"
        );
        assert!(!status.contains("added.txt"), "status was: {status}");

        let trashed = trashed.lock().unwrap();
        assert_eq!(trashed.len(), 1);
        assert!(trashed[0].ends_with("sub/added.txt"));
        assert!(!repo.join("sub").exists());

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn git_checkpoint_unborn_head_empty_index() {
        let repo = make_temp_dir("git-unborn");
        init_git_repo(&repo);
        std::fs::write(repo.join("first.txt"), "hello\n").unwrap();

        let base = make_temp_dir("git-unborn-base");
        let storage = capture_checkpoint_fs_in(&repo.to_string_lossy(), &base);
        match &storage {
            CheckpointStorage::GitTree {
                index_tree_oid,
                worktree_tree_oid,
                ..
            } => {
                assert!(index_tree_oid.is_none());
                assert_eq!(
                    run_git(&repo, &["ls-tree", "-r", "--name-only", worktree_tree_oid]),
                    "first.txt"
                );
            }
            other => panic!("expected GitTree, got {other:?}"),
        }

        // Modify first.txt and stage an extra file after checkpoint
        std::fs::write(repo.join("first.txt"), "mutated\n").unwrap();
        std::fs::write(repo.join("second.txt"), "extra\n").unwrap();
        run_git(&repo, &["add", "second.txt"]);

        let trashed: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        restore_with_trash(&storage, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("first.txt")).unwrap(),
            "hello\n"
        );
        assert!(!repo.join("second.txt").exists());
        let cached = run_git(&repo, &["ls-files", "--cached"]);
        assert!(cached.is_empty(), "expected empty index, got {cached}");
        // It was staged; that used to delete it outright.
        assert_eq!(*trashed.lock().unwrap(), vec![repo.join("second.txt")]);

        let _ = std::fs::remove_dir_all(&repo);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dir_snapshot_capture_and_restore_with_trash() {
        let root = make_temp_dir("nongit-root");
        let snap_base = make_temp_dir("nongit-snaps");

        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(root.join("src/main.txt"), "original\n").unwrap();
        std::fs::write(root.join("node_modules/pkg/dep.js"), "ignored\n").unwrap();

        let storage = capture_checkpoint_fs_in(&root.to_string_lossy(), &snap_base);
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
        let restored = restore_with_trash(&storage, &|paths| {
            let mut g = trashed.lock().unwrap();
            for p in paths {
                g.push(p.clone());
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!((restored.written, restored.trashed), (1, 1));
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
        // Nothing saved: says so instead of claiming success.
        let report = restore_with_trash(&parsed.storage, &|_| Ok(())).unwrap();
        assert!(
            report.unavailable.is_some() && report.text().starts_with("Files were not restored")
        );
    }

    /// A work folder, a folder for checkpoints and one that stands in for the Trash.
    struct Lab {
        repo: PathBuf,
        base: PathBuf,
        bin: PathBuf,
    }

    impl Lab {
        /// With a repository that has one commit.
        fn new(name: &str) -> Lab {
            let lab = Self::plain(name);
            init_git_repo(&lab.repo);
            lab.write("a.txt", "a1\n");
            lab.write("b.txt", "b1\n");
            lab.write(".gitignore", "*.log\nout/\n");
            lab.git(&["add", "-A"]);
            lab.git(&["commit", "-qm", "base"]);
            lab
        }

        fn plain(name: &str) -> Lab {
            let dir = |part: &str| make_temp_dir(&format!("{name}-{part}"));
            Lab {
                repo: dir("work"),
                base: dir("base"),
                bin: dir("bin"),
            }
        }

        fn git(&self, args: &[&str]) -> String {
            run_git(&self.repo, args)
        }

        fn write(&self, rel: &str, text: impl AsRef<[u8]>) {
            let p = self.repo.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.repo.join(rel)).unwrap_or_else(|e| format!("<{e}>"))
        }

        fn chmod(&self, rel: &str, mode: u32) {
            fs::set_permissions(self.repo.join(rel), fs::Permissions::from_mode(mode)).unwrap();
        }

        fn mode(&self, rel: &str) -> u32 {
            fs::metadata(self.repo.join(rel)).unwrap().mode() & 0o777
        }

        fn save(&self) -> CheckpointStorage {
            let s = capture_checkpoint_fs_in(&self.repo.to_string_lossy(), &self.base);
            assert!(s.is_usable(), "{s:?}");
            s
        }

        fn restore(&self, s: &CheckpointStorage) -> Result<RestoreReport, RestoreError> {
            restore_with_trash(s, &|paths| {
                for p in paths {
                    let rel = p
                        .strip_prefix(&self.repo)
                        .unwrap()
                        .to_string_lossy()
                        .replace('/', "+");
                    fs::rename(p, self.bin.join(rel)).map_err(|e| e.to_string())?;
                }
                Ok(())
            })
        }

        fn binned(&self) -> Vec<String> {
            let mut v: Vec<_> = fs::read_dir(&self.bin)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            for d in [&self.repo, &self.base, &self.bin] {
                let _ = fs::remove_dir_all(d);
            }
        }
    }

    #[test]
    fn git_rewind_trashes_new_files_only_and_can_be_undone() {
        let lab = Lab::new("undo");
        lab.write("old.log", "ignored, from before\n");
        lab.write("out/old.bin", "ignored folder, from before\n");
        lab.write("notes/x.log", "only ignored files in here\n");
        lab.write("[id].js", "v1\n");
        let cp = lab.save();

        // Files made since: staged, committed, untracked. Older ignored files are force-added.
        lab.write("staged.txt", "s\n");
        lab.git(&["add", "staged.txt"]);
        lab.git(&["add", "-f", "old.log", "out/old.bin"]);
        lab.write("a.txt", "a2\n");
        lab.git(&["commit", "-qam", "agent"]);
        lab.write("notes/new.txt", "n\n");
        lab.write("b.txt", "b2\n");
        lab.write("[id].js", "v2\n");
        lab.write("i.js", "new\n");
        let status = lab.git(&["status", "--porcelain"]);
        let head = lab.git(&["rev-parse", "HEAD"]);

        let preview = preview_restore(&cp).unwrap();
        assert_eq!(
            preview.files,
            [
                "[id].js",
                "a.txt",
                "b.txt",
                "i.js",
                "notes/new.txt",
                "staged.txt"
            ]
        );
        assert_eq!(preview.trashed, 3);
        assert!(
            preview
                .warnings
                .iter()
                .any(|w| w.starts_with("Commits or the branch changed")),
            "{preview:?}"
        );
        assert!(preview
            .text()
            .contains("6 files will change (3 created since, moved to Trash)"));
        assert_eq!(
            lab.git(&["status", "--porcelain"]),
            status,
            "a preview changes nothing"
        );

        let report = lab.restore(&cp).unwrap();
        assert_eq!((report.written, report.trashed), (3, 3));
        assert_eq!(lab.binned(), ["i.js", "notes+new.txt", "staged.txt"]);
        for (file, text) in [
            ("a.txt", "a1\n"),
            ("b.txt", "b1\n"),
            ("[id].js", "v1\n"),
            ("old.log", "ignored, from before\n"),
            ("out/old.bin", "ignored folder, from before\n"),
        ] {
            assert_eq!(lab.read(file), text, "{file}");
        }
        assert_eq!(lab.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(
            lab.git(&["for-each-ref", "refs/heads", "refs/stash"])
                .lines()
                .count(),
            1
        );

        // The note names a ref that holds everything.
        let name = lab.git(&["for-each-ref", "--format=%(refname)", BACKUP_REFS]);
        assert!(report.text().contains(&name));
        assert_eq!(lab.git(&["show", &format!("{name}:staged.txt")]), "s");
        assert_eq!(lab.git(&["show", &format!("{name}:b.txt")]), "b2");

        lab.restore(&report.undo.unwrap()).unwrap();
        assert_eq!(lab.git(&["status", "--porcelain"]), status);
        for (file, text) in [
            ("b.txt", "b2\n"),
            ("staged.txt", "s\n"),
            ("notes/new.txt", "n\n"),
        ] {
            assert_eq!(lab.read(file), text, "{file}");
        }
    }

    #[test]
    fn git_index_comes_back_as_it_was() {
        let lab = Lab::new("index");
        lab.write("todo.txt", "intent\n");
        lab.git(&["add", "-N", "todo.txt"]);
        lab.git(&["update-index", "--skip-worktree", "b.txt"]);
        fs::remove_file(lab.repo.join("b.txt")).unwrap();
        lab.write("a.txt", "staged\n");
        lab.git(&["add", "a.txt"]);
        lab.write("a.txt", "edited\n");
        let look = || {
            [
                &["ls-files", "-v", "-s"][..],
                &["status", "--porcelain"],
                &["diff", "--cached"],
            ]
            .map(|a| lab.git(a))
        };
        let before = look();
        let cp = lab.save();
        assert_eq!(look(), before);

        lab.git(&["update-index", "--no-skip-worktree", "b.txt"]);
        lab.write("b.txt", "materialized\n");
        lab.write("a.txt", "agent\n");
        lab.git(&["add", "-A"]);
        lab.restore(&cp).unwrap();
        assert_eq!(look(), before);
        assert_eq!(lab.read("a.txt"), "edited\n");
        assert_eq!(lab.read("todo.txt"), "intent\n");
    }

    #[test]
    fn git_large_files_modes_and_quick_edits() {
        let lab = Lab::new("large");
        let big = vec![b'x'; MAX_SNAPSHOT_FILE_BYTES as usize + 1];
        lab.write("old.iso", &big);
        lab.write(".env", "KEY=1\n");
        lab.write("run.sh", "one\n");
        lab.chmod(".env", 0o600);
        lab.chmod("run.sh", 0o755);
        // Same size and very likely the same time stamp as the commit: must not pass for unchanged.
        lab.write("a.txt", "a9\n");
        let cp = lab.save();
        let CheckpointStorage::GitTree {
            worktree_tree_oid, ..
        } = &cp
        else {
            panic!()
        };
        assert_eq!(
            lab.git(&["show", &format!("{worktree_tree_oid}:a.txt")]),
            "a9"
        );
        assert!(!lab
            .git(&["ls-tree", "--name-only", worktree_tree_oid])
            .contains("old.iso"));

        lab.write("new.iso", &big);
        lab.write("a.txt", "zz\n");
        fs::remove_file(lab.repo.join(".env")).unwrap();
        lab.write("run.sh", "two\n");
        let report = lab.restore(&cp).unwrap();
        assert_eq!(lab.binned(), ["new.iso"]);
        assert!(lab.repo.join("old.iso").exists());
        assert!(
            report.text().contains("1 large or unreadable"),
            "{}",
            report.text()
        );
        assert_eq!(
            [lab.read("a.txt"), lab.read(".env"), lab.read("run.sh")],
            ["a9\n", "KEY=1\n", "one\n"]
        );
        assert_eq!((lab.mode(".env"), lab.mode("run.sh")), (0o600, 0o755));
    }

    #[test]
    fn git_files_come_back_byte_for_byte() {
        // Each converts or hides line endings, or drops part of a file, in its own way.
        for (name, config, attributes) in [
            ("input", "input", ""),
            ("true", "true", ""),
            ("auto", "false", "* text=auto\n"),
            ("ident", "false", "*.txt text=auto ident\n"),
            ("filter", "false", "*.txt filter=redact\n"),
        ] {
            let lab = Lab::plain(&format!("bytes-{name}"));
            init_git_repo(&lab.repo);
            lab.git(&["config", "core.autocrlf", config]);
            lab.git(&["config", "filter.redact.clean", "sed s/[0-9]/x/g"]); // same size, other bytes
            if !attributes.is_empty() {
                lab.write(".gitattributes", attributes);
            }
            let crlf = "one 1\r\ntwo $Id: 1234 $\r\n";
            for f in ["clean.txt", "edited.txt", "endings.txt", "lf.txt"] {
                lab.write(f, if f == "lf.txt" { "l 5\n" } else { crlf });
            }
            lab.git(&["add", "-A"]);
            lab.git(&["commit", "-qm", "base"]);
            lab.write("new.txt", "n 7\r\n");
            let status = lab.git(&["status", "--porcelain"]);
            assert_eq!(status, "?? new.txt", "{name}");
            let cp = lab.save();
            assert!(preview_restore(&cp).unwrap().files.is_empty(), "{name}");

            let after = [
                ("edited.txt", "agent 2\r\n"),
                ("endings.txt", &crlf.replace('\r', "")),
                ("new.txt", "n 8\n"),
            ];
            for (f, text) in after {
                lab.write(f, text);
            }
            fs::remove_file(lab.repo.join("lf.txt")).unwrap();
            assert_eq!(
                preview_restore(&cp).unwrap().files,
                ["edited.txt", "endings.txt", "lf.txt", "new.txt"],
                "{name}"
            );
            let undo = lab.restore(&cp).unwrap().undo.unwrap();
            for f in ["clean.txt", "edited.txt", "endings.txt"] {
                assert_eq!(lab.read(f), crlf, "{name}: {f}");
            }
            assert_eq!(
                [lab.read("lf.txt"), lab.read("new.txt")],
                ["l 5\n", "n 7\r\n"],
                "{name}"
            );
            assert_eq!(lab.git(&["status", "--porcelain"]), status, "{name}");
            lab.restore(&undo).unwrap();
            for (f, text) in after {
                assert_eq!(lab.read(f), text, "{name}: {f}");
            }
            assert!(!lab.repo.join("lf.txt").exists());
        }
    }

    #[test]
    fn git_files_and_folders_can_swap_places() {
        let lab = Lab::new("swap");
        lab.write("dir/x", "x\n");
        lab.git(&["add", "-A"]);
        lab.git(&["commit", "-qm", "dir"]);
        let cp = lab.save();
        fs::remove_file(lab.repo.join("a.txt")).unwrap();
        lab.write("a.txt/inner", "i\n");
        fs::remove_dir_all(lab.repo.join("dir")).unwrap();
        lab.write("dir", "file\n");
        fs::remove_file(lab.repo.join("b.txt")).unwrap();
        std::os::unix::fs::symlink("elsewhere", lab.repo.join("b.txt")).unwrap();
        let status = lab.git(&["status", "--porcelain"]);

        let undo = lab.restore(&cp).unwrap().undo.unwrap();
        assert_eq!(
            [lab.read("a.txt"), lab.read("dir/x"), lab.read("b.txt")],
            ["a1\n", "x\n", "b1\n"]
        );
        assert_eq!(lab.git(&["status", "--porcelain"]), "");
        lab.restore(&undo).unwrap();
        assert_eq!(
            [lab.read("a.txt/inner"), lab.read("dir")],
            ["i\n", "file\n"]
        );
        assert_eq!(
            fs::read_link(lab.repo.join("b.txt")).unwrap(),
            Path::new("elsewhere")
        );
        assert_eq!(lab.git(&["status", "--porcelain"]), status);
    }

    #[test]
    fn git_lossless_filters_stay_in_charge() {
        let lab = Lab::new("lfs");
        // The repository only gets a changed form. Not named "lfs": a machine with Git LFS installed
        // sets filter.lfs.process system-wide, which wins over the clean and smudge set here.
        lab.git(&["config", "filter.git-crypt.clean", "tr a-z A-Z"]);
        lab.git(&["config", "filter.git-crypt.smudge", "tr A-Z a-z"]);
        lab.write(".gitattributes", "*.bin filter=git-crypt\n");
        lab.write("x.bin", "secret\n");
        lab.git(&["add", "-A"]);
        lab.git(&["commit", "-qm", "lfs"]);
        let cp = lab.save();
        lab.write("x.bin", "other\n");
        let undo = lab.restore(&cp).unwrap().undo.unwrap();
        assert_eq!(
            (
                lab.read("x.bin").as_str(),
                lab.git(&["status", "--porcelain"]).as_str()
            ),
            ("secret\n", "")
        );
        for s in [&cp, &undo] {
            let CheckpointStorage::GitTree {
                worktree_tree_oid, ..
            } = s
            else {
                panic!()
            };
            let blob = lab.git(&["show", &format!("{worktree_tree_oid}:x.bin")]);
            assert_eq!(blob, blob.to_uppercase(), "raw contents were stored");
        }
    }

    #[test]
    fn git_partial_sparse_clone_can_be_rewound() {
        let origin = Lab::new("origin");
        origin.write("in/a.txt", "a\n");
        origin.write("out-of-cone/b.txt", "only on the server\n");
        origin.git(&["add", "-A"]);
        origin.git(&["commit", "-qm", "more"]);
        origin.git(&["config", "uploadpack.allowFilter", "true"]);
        let lab = Lab::plain("partial-clone");
        let url = format!("file://{}", origin.repo.display());
        lab.git(&["clone", "-q", "--filter=blob:none", "--sparse", &url, "."]);
        lab.git(&["sparse-checkout", "set", "in"]);
        let blob = lab.git(&["rev-parse", "HEAD:out-of-cone/b.txt"]);
        let missing = || {
            lab.git(&["rev-list", "--objects", "--all", "--missing=print"])
                .contains(&format!("?{blob}"))
        };
        assert!(missing());
        let cp = lab.save();
        lab.write("in/a.txt", "agent\n");
        lab.write("in/new.txt", "n\n");
        let report = lab.restore(&cp).unwrap();
        assert_eq!((report.written, report.trashed), (1, 1));
        assert_eq!(
            (
                lab.read("in/a.txt").as_str(),
                lab.git(&["status", "--porcelain"]).as_str()
            ),
            ("a\n", "")
        );
        assert!(!lab.repo.join("out-of-cone").exists() && missing());
    }

    #[test]
    fn git_private_tracked_files_and_old_folders_stay_as_they_were() {
        let lab = Lab::new("private");
        for f in ["gone.key", "replaced.key", "opened.key"] {
            lab.write(f, "k\n");
            lab.chmod(f, 0o600);
        }
        lab.git(&["add", "-A"]);
        lab.git(&["commit", "-qm", "keys"]);
        // The chat works in a folder that is still empty.
        let cwd = lab.repo.join("a/work");
        fs::create_dir_all(&cwd).unwrap();
        let cp = capture_checkpoint_fs_in(&cwd.to_string_lossy(), &lab.base);

        fs::remove_file(lab.repo.join("gone.key")).unwrap();
        fs::remove_file(lab.repo.join("replaced.key")).unwrap();
        lab.write("replaced.key", "other\n");
        lab.chmod("opened.key", 0o644);
        lab.write("a/work/new/deep/f.txt", "n\n");
        assert_eq!(
            preview_restore(&cp).unwrap().files,
            [
                "a/work/new/deep/f.txt",
                "gone.key",
                "opened.key",
                "replaced.key"
            ]
        );
        lab.restore(&cp).unwrap();
        for f in ["gone.key", "replaced.key", "opened.key"] {
            assert_eq!((lab.read(f).as_str(), lab.mode(f)), ("k\n", 0o600), "{f}");
        }
        assert!(cwd.is_dir() && !cwd.join("new").exists());
        assert_eq!(lab.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn git_restore_that_cannot_work_changes_nothing() {
        let lab = Lab::new("preflight");
        lab.write("dir/file.txt", "1\n");
        let cp = lab.save();
        lab.write("a.txt", "a2\n");

        // Another git command is running.
        let lock = lab.repo.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        assert!(lab
            .restore(&cp)
            .unwrap_err()
            .message
            .contains("Another git command"));
        assert!(lock.exists());
        fs::remove_file(&lock).unwrap();

        // An ignored file, which is not ours to move, sits where a file belongs.
        fs::remove_dir_all(lab.repo.join("dir")).unwrap();
        lab.write("dir/file.txt/precious.log", "p\n");
        assert!(preview_restore(&cp).unwrap_err().contains("in the way"));
        assert!(lab.restore(&cp).unwrap_err().message.contains("in the way"));
        assert_eq!(
            [lab.read("a.txt"), lab.read("dir/file.txt/precious.log")],
            ["a2\n", "p\n"]
        );
        fs::remove_dir_all(lab.repo.join("dir")).unwrap();

        // The Trash does not work.
        lab.write("new.txt", "n\n");
        let err = restore_with_trash(&cp, &|_| Err("no trash".into())).unwrap_err();
        assert!(err.message.contains("no trash") && err.undo.is_some());
        assert_eq!([lab.read("a.txt"), lab.read("new.txt")], ["a2\n", "n\n"]);

        // A link in place of a folder is replaced, not followed.
        let outside = make_temp_dir("preflight-outside");
        std::os::unix::fs::symlink(&outside, lab.repo.join("dir")).unwrap();
        lab.restore(&cp).unwrap();
        assert_eq!(lab.read("dir/file.txt"), "1\n");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert!(!lock.exists());
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn git_backups_and_checkpoints_are_bounded() {
        let lab = Lab::new("bounded");
        let cp = lab.save();
        assert_ne!(
            cp.own_dir(),
            lab.save().own_dir(),
            "each checkpoint has its own folder"
        );
        for i in 0..KEEP_BACKUP_REFS + 2 {
            lab.write("a.txt", format!("{i}\n"));
            lab.restore(&cp).unwrap();
        }
        assert_eq!(
            lab.git(&["for-each-ref", BACKUP_REFS]).lines().count(),
            KEEP_BACKUP_REFS
        );
        assert_eq!(
            fs::metadata(cp.own_dir().unwrap()).unwrap().mode() & 0o777,
            0o700
        );

        prune_checkpoints(&lab.base, 3, KEEP_AGE);
        assert_eq!(fs::read_dir(&lab.base).unwrap().count(), 3);
        prune_checkpoints(&lab.base, 3, Duration::ZERO);
        assert_eq!(fs::read_dir(&lab.base).unwrap().count(), 0);
        assert!(preview_restore(&cp)
            .unwrap()
            .unavailable
            .unwrap()
            .contains("cleaned up"));
        assert!(lab.restore(&cp).unwrap().unavailable.is_some());
    }

    #[test]
    fn dir_restore_never_trashes_what_was_there() {
        let lab = Lab::plain("dir");
        let big = vec![b'x'; MAX_SNAPSHOT_FILE_BYTES as usize + 1];
        lab.write("big.bin", &big);
        lab.write("shrinks.bin", &big);
        lab.write("secret", "1\n");
        lab.chmod("secret", 0o600);
        std::os::unix::fs::symlink("secret", lab.repo.join("link")).unwrap();
        lab.write("sub/keep.txt", "k\n");
        fs::create_dir(lab.repo.join("empty")).unwrap();
        let cp = lab.save();

        lab.write("shrinks.bin", "now small enough to be saved\n");
        lab.write("secret", "2\n");
        lab.chmod("secret", 0o644);
        lab.write("new/file.txt", "n\n");
        lab.write("empty/file.txt", "n\n");
        // A file replaced by a link: the file it points to must not be written.
        fs::remove_file(lab.repo.join("sub/keep.txt")).unwrap();
        std::os::unix::fs::symlink("../big.bin", lab.repo.join("sub/keep.txt")).unwrap();

        assert_eq!(
            preview_restore(&cp).unwrap().files,
            ["empty/file.txt", "new/file.txt", "secret", "sub/keep.txt"]
        );
        let report = lab.restore(&cp).unwrap();
        assert_eq!(
            lab.binned(),
            ["empty+file.txt", "new+file.txt", "sub+keep.txt"]
        );
        assert!(!lab.repo.join("new").exists() && lab.repo.join("empty").is_dir());
        assert_eq!(lab.read("shrinks.bin"), "now small enough to be saved\n");
        assert_eq!(
            fs::metadata(lab.repo.join("big.bin")).unwrap().len(),
            big.len() as u64
        );
        assert_eq!(
            [lab.read("secret"), lab.read("sub/keep.txt")],
            ["1\n", "k\n"]
        );
        assert_eq!(lab.mode("secret"), 0o600);
        assert!(lab.repo.join("link").is_symlink());

        lab.restore(&report.undo.unwrap()).unwrap();
        assert_eq!(
            [lab.read("secret"), lab.read("new/file.txt")],
            ["2\n", "n\n"]
        );
        assert_eq!(lab.mode("secret"), 0o644);
    }

    #[test]
    fn broad_and_large_folders_are_not_saved() {
        let lab = Lab::plain("refuse");
        for dir in [
            home(),
            PathBuf::from("/"),
            home().parent().unwrap_or(Path::new("/")).to_path_buf(),
        ] {
            let s = capture_checkpoint_fs_in(&dir.to_string_lossy(), &lab.base);
            assert!(
                matches!(&s, CheckpointStorage::Unavailable { reason } if reason.contains("too broad")),
                "{s:?}"
            );
        }
        for i in 0..=MAX_SNAPSHOT_FILES {
            lab.write(&i.to_string(), "");
        }
        let s = capture_checkpoint_fs_in(&lab.repo.to_string_lossy(), &lab.base);
        assert!(
            matches!(&s, CheckpointStorage::Unavailable { reason } if reason.contains("too large")),
            "{s:?}"
        );
        assert_eq!(
            fs::read_dir(&lab.base).unwrap().count(),
            0,
            "nothing is left on disk"
        );
        assert!(lab.restore(&s).unwrap().unavailable.is_some() && lab.binned().is_empty());
        assert!(preview_restore(&s)
            .unwrap()
            .text()
            .contains("NOT be restored"));
    }

    #[test]
    fn an_incomplete_listing_trashes_nothing() {
        let lab = Lab::plain("partial");
        lab.write("a.txt", "1\n");
        let cp = lab.save();
        let manifest = cp.own_dir().unwrap().join("manifest");
        let data = fs::read(&manifest).unwrap();
        fs::write(
            &manifest,
            [
                b"partial".as_slice(),
                data.strip_prefix(b"complete").unwrap(),
            ]
            .concat(),
        )
        .unwrap();
        lab.write("a.txt", "2\n");
        lab.write("unknown.txt", "?\n");
        let report = lab.restore(&cp).unwrap();
        assert_eq!((report.written, report.trashed), (1, 0));
        assert_eq!([lab.read("a.txt"), lab.read("unknown.txt")], ["1\n", "?\n"]);
    }

    #[test]
    fn chats_share_files_by_repository_or_folder() {
        let shares = |cp: &CheckpointStorage, dir: PathBuf| cp.shares_files(&dir.to_string_lossy());
        let lab = Lab::new("share");
        lab.write("sub/x", "");
        lab.write("other/y", "");
        run_git(&lab.repo.join("other"), &["init", "-q"]);
        let cp = lab.save();
        assert!(shares(&cp, lab.repo.join("sub")));
        assert!(!shares(&cp, lab.repo.join("other")));
        assert!(!shares(&cp, lab.base.clone()));

        let plain = Lab::plain("share-dir");
        plain.write("sub/x", "");
        let cp = plain.save();
        assert!(shares(&cp, plain.repo.join("sub")));
        assert!(!shares(&cp, plain.bin.clone()));
    }
}
