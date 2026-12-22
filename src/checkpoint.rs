//! Turn checkpoints and rewind rollback.
//!
//! Before each turn the files of the working folder are saved: in a git repository as a tree object plus a copy of the
//! index file, elsewhere as a plain copy of the folder. A rewind puts them back. Its rules:
//! - Only files that were certainly not there at the checkpoint are removed, and they go to the Trash. For that, a
//!   checkpoint also lists what it saw but did not save (ignored, large and unreadable files).
//! - Whatever is overwritten is saved first, so a rewind can be undone.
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
use std::process::Command;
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
        /// Tracked files as they were on disk, plus untracked ones that are not ignored.
        worktree_tree_oid: String,
        /// Tree of the staged state; None when there was no index, or while a merge had conflicts.
        index_tree_oid: Option<String>,
        /// This checkpoint's own folder: `index` (a copy of the index file, if there was one) and lists of paths:
        /// `kept` (seen but not saved), `unsaved` (those of them too large or unreadable) and `private` (saved
        /// files that only their owner could read).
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
    Unavailable { reason: String },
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
        let Ok(cwd) = Path::new(cwd.trim()).canonicalize() else { return false };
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
                t.push_str(&format!(" ({} created since, moved to Trash)", self.trashed));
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
            None => format!("Files restored: {}. Moved to Trash: {}.", self.written, self.trashed),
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
    pub undo: Option<CheckpointStorage>,
}

impl From<String> for RestoreError {
    fn from(message: String) -> Self {
        Self { message, undo: None }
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
        fs::DirBuilder::new().recursive(true).mode(0o700).create(base).map_err(fail)?;
        let base = base.canonicalize().map_err(fail)?;
        loop {
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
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
    let done = capture(cwd, base).unwrap_or_else(|reason| CheckpointStorage::Unavailable { reason });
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
        return Err(format!("{} is too broad a folder to save before each turn", root.display()));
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
    PathBuf::from(OsStr::from_bytes(out.strip_suffix(b"\n")?)).canonicalize().ok().filter(|p| p.is_dir())
}

/// A git command that runs none of the repository's hooks or monitors, on `index` instead of the real index if given.
fn git(root: &Path, index: Option<&Path>, args: &[&str]) -> Command {
    let mut cmd = git_cmd(root);
    for opt in ["core.hooksPath=/dev/null", "core.fsmonitor=false", "core.safecrlf=false", "core.splitIndex=false"] {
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

/// The path of the index file of this worktree.
fn index_path(root: &Path) -> Result<PathBuf, String> {
    let out = run_git(git(root, None, &["rev-parse", "--git-path", "index"]), None)?;
    Ok(root.join(OsStr::from_bytes(out.strip_suffix(b"\n").unwrap_or(&out))))
}

/// Copies an index file with its modification time: git compares that with file times to tell which entries it must
/// not trust, so a copy that looked newer would hide edits made just before.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let time = fs::metadata(from)?.modified()?;
    fs::write(to, fs::read(from)?)?;
    fs::File::options().append(true).open(to)?.set_modified(time)
}

struct GitCapture {
    storage: CheckpointStorage,
    /// Untracked files left out for their size, or because they cannot be read.
    unsaved: Vec<Vec<u8>>,
}

fn capture_git(root: &Path, dir: &Path) -> Result<GitCapture, String> {
    let head = git_text(root, None, &["rev-parse", "--verify", "-q", "HEAD"]).unwrap_or_default();
    let branch = git_text(root, None, &["symbolic-ref", "-q", "--short", "HEAD"]).unwrap_or_default();

    // Work on a copy of the index. It carries the file times git knows, so unchanged files are not read again.
    let saved = dir.join("index");
    let work = dir.join("work");
    let has_index = match copy_index(&index_path(root)?, &saved) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot read the git index: {e}")),
    };
    let mut index_tree_oid = None;
    if has_index {
        copy_index(&saved, &work).map_err(|e| e.to_string())?;
        index_tree_oid = git_text(root, Some(&work), &["write-tree"]).ok();
        run_git(git(root, Some(&work), &["add", "-u"]), None)?;
    }

    // Untracked files. The size limits keep a stray dataset or disk image out of the repository's object store.
    let mut list = git(root, Some(&work), &["ls-files", "--others", "--exclude-standard", "-z"]);
    let out = list.env("LC_ALL", "C").output().map_err(|e| format!("cannot run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let complete = !String::from_utf8_lossy(&out.stderr).contains("could not open directory");
    let (mut add, mut unsaved, mut kept, mut private) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut total = 0u64;
    for rel in split_nul(&out.stdout) {
        if rel.ends_with(b"/") {
            kept.push(rel); // another repository inside this one
            continue;
        }
        let path = root.join(OsStr::from_bytes(rel));
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let size = if meta.is_file() { meta.len() } else { 0 };
        let fits = size <= MAX_SNAPSHOT_FILE_BYTES && total + size <= MAX_SNAPSHOT_TOTAL_BYTES;
        if !fits || (meta.is_file() && fs::File::open(&path).is_err()) {
            unsaved.push(rel);
            continue;
        }
        total += size;
        if meta.is_file() && meta.mode() & 0o077 == 0 {
            private.push(rel);
        }
        add.push(rel);
    }
    if !add.is_empty() {
        let cmd = git(root, Some(&work), &["update-index", "--add", "--remove", "-z", "--stdin"]);
        run_git(cmd, Some(&join_nul(add)))?;
    }
    let tree = git_text(root, Some(&work), &["write-tree"])?;
    let _ = fs::remove_file(&work);

    // What else is there. Ignored folders are named as a whole, so this does not list node_modules. A folder that is
    // not ignored itself but only holds ignored files comes before those files; skip it, or new files in it would
    // count as old.
    let ignored = ["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"];
    let ignored = run_git(git(root, Some(&saved), &ignored), None)?;
    let mut ignored = split_nul(&ignored).peekable();
    while let Some(rel) = ignored.next() {
        if !(rel.ends_with(b"/") && ignored.peek().is_some_and(|n| n.starts_with(rel))) {
            kept.push(rel);
        }
    }
    kept.extend(&unsaved);
    let write = |name: &str, list: &[&[u8]]| {
        fs::write(dir.join(name), join_nul(list.iter().copied())).map_err(|e| format!("cannot save the checkpoint: {e}"))
    };
    write("kept", &kept)?;
    write("unsaved", &unsaved)?;
    write("private", &private)?;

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
            if is_dir && !path.file_name().and_then(OsStr::to_str).is_some_and(|n| SKIP_DIRS.contains(&n)) {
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
            if seen.len() > MAX_SEEN || (to_save && (files > MAX_SNAPSHOT_FILES || bytes > MAX_SNAPSHOT_TOTAL_BYTES)) {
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
    Ok(CheckpointStorage::DirSnapshot { snapshot_dir: files, root: root.to_path_buf() })
}

type Manifest = HashMap<PathBuf, (Seen, u32)>;

/// The files a folder snapshot saw, and whether that is all there was.
fn read_manifest(snapshot_dir: &Path) -> Result<(Manifest, bool), String> {
    let path = snapshot_dir.with_file_name("manifest");
    let data = fs::read(&path).map_err(|e| format!("The checkpoint cannot be read: {}: {e}", path.display()))?;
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
        let mode = f.next().and_then(|m| u32::from_str_radix(std::str::from_utf8(m).ok()?, 8).ok()).ok_or_else(bad)?;
        map.insert(PathBuf::from(OsStr::from_bytes(f.next().ok_or_else(bad)?)), (kind, mode));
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
            .map(|p| p.strip_prefix(&self.root).unwrap_or(p).to_string_lossy().into_owned())
            .collect();
        files.sort();
        RestorePreview { files, trashed: self.trash.len(), warnings: self.warnings.clone(), unavailable: None }
    }

    fn warn_unsaved(&mut self, n: usize) {
        if n > 0 {
            self.warnings.push(format!("Not saved with this checkpoint, so left as they are: {n} large or unreadable files."));
        }
    }

    /// Finds what would make the restore fail half-way, while nothing has changed yet.
    fn check(&self) -> Result<(), String> {
        let leaving: HashSet<&Path> = self.trash.iter().chain(&self.replaced).map(PathBuf::as_path).collect();
        let in_the_way = |p: &Path| format!("{} is in the way of a file to restore. Move it, then try again.", p.display());
        for path in &self.write {
            let rel = path.strip_prefix(&self.root).map_err(|_| in_the_way(path))?;
            if rel.as_os_str().is_empty() || rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(format!("Refusing the path {} in a checkpoint", rel.display()));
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
                let Ok(m) = fs::symlink_metadata(&p) else { continue };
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
            let dir = path.ancestors().skip(1).find(|d| d.is_dir()).unwrap_or(&self.root);
            if dirs.insert(dir) {
                let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
                // SAFETY: a valid C string; 3 is W_OK | X_OK.
                if unsafe { access(c.as_ptr(), 3) } != 0 {
                    return Err(format!("The folder {} is not writable", dir.display()));
                }
            }
        }
        Ok(())
    }

    /// Moves what must leave to the Trash, along with folders that end up empty.
    fn clear(&self, trash_fn: TrashFn) -> Result<(), String> {
        let all: Vec<PathBuf> = self.trash.iter().chain(&self.replaced).cloned().collect();
        if all.is_empty() {
            return Ok(());
        }
        trash_fn(&all).map_err(|e| format!("Rewind stopped before restoring any file: {e}. Files it moved are in the Trash."))?;
        for p in &all {
            for d in p.ancestors().skip(1).take_while(|d| *d != self.root && d.starts_with(&self.root)) {
                if fs::remove_dir(d).is_err() {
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
        return Ok(RestorePreview { unavailable: Some(reason), ..Default::default() });
    }
    let plan = match storage {
        CheckpointStorage::DirSnapshot { snapshot_dir, root } => plan_dir(snapshot_dir, root)?.0,
        _ => {
            let now = NewDir::create(storage.own_dir().and_then(Path::parent).ok_or("The checkpoint has no folder")?)?;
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

pub fn restore_with_trash(storage: &CheckpointStorage, trash_fn: TrashFn) -> Result<RestoreReport, RestoreError> {
    if let Some(reason) = storage.missing() {
        return Ok(RestoreReport { unavailable: Some(reason), ..Default::default() });
    }
    let base = storage.own_dir().and_then(Path::parent).ok_or_else(|| "The checkpoint has no folder".to_string())?;
    let now = NewDir::create(base)?;
    match storage {
        CheckpointStorage::DirSnapshot { snapshot_dir, root } => restore_dir(snapshot_dir, root, now, trash_fn),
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

/// Paths in an index that git does not compare with the disk: `(sparse, all)`, where sparse ones need not be there.
fn unwatched(root: &Path, index: &Path) -> Result<(HashSet<Vec<u8>>, HashSet<Vec<u8>>), String> {
    let (mut sparse, mut all) = (HashSet::new(), HashSet::new());
    if index.exists() {
        for item in split_nul(&run_git(git(root, Some(index), &["ls-files", "-v", "-z"]), None)?) {
            let (Some(tag), Some(path)) = (item.first(), item.get(2..)) else { continue };
            if tag.eq_ignore_ascii_case(&b'S') {
                sparse.insert(path.to_vec());
            }
            if *tag == b'S' || tag.is_ascii_lowercase() {
                all.insert(path.to_vec());
            }
        }
    }
    Ok((sparse, all))
}

/// Compares the repository with a checkpoint. Saves the present state into `now_dir` on the way: it is the backup.
fn plan_git(storage: &CheckpointStorage, now_dir: &Path) -> Result<(Plan, CheckpointStorage), String> {
    let CheckpointStorage::GitTree { repo_root, worktree_tree_oid, dir, head, branch, complete, .. } = storage else {
        return Err("Not a git checkpoint".into());
    };
    if repo_top(repo_root).as_ref() != Some(repo_root) {
        return Err(format!("The repository {} no longer exists", repo_root.display()));
    }
    let list = |name: &str| fs::read(dir.join(name)).map_err(|e| format!("The checkpoint is damaged: {name}: {e}"));
    let kept_list = list("kept")?;
    let kept: HashSet<&[u8]> = split_nul(&kept_list).collect();
    let was_there = |rel: &[u8]| {
        kept.contains(rel) || rel.iter().enumerate().any(|(i, b)| *b == b'/' && kept.contains(&rel[..=i]))
    };

    let now = capture_git(repo_root, now_dir)?;
    let CheckpointStorage::GitTree { worktree_tree_oid: now_tree, head: now_head, branch: now_branch, .. } = &now.storage
    else {
        return Err("Not a git checkpoint".into());
    };

    let mut plan = Plan { root: repo_root.clone(), ..Default::default() };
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

    let (sparse, _) = unwatched(repo_root, &dir.join("index"))?;
    let (_, unwatched_now) = unwatched(repo_root, &now_dir.join("index"))?;
    let abs = |rel: &[u8]| repo_root.join(OsStr::from_bytes(rel));
    let exists = |p: &Path| fs::symlink_metadata(p).is_ok();
    let mut writes: HashSet<&[u8]> = HashSet::new();
    let mut blobs = Vec::new();
    let mut left = 0usize;
    let args = ["diff-tree", "-r", "-z", "--raw", "--no-renames", "--no-abbrev", now_tree, worktree_tree_oid];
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
            if (status == "A" || unwatched_now.contains(rel)) && fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
                plan.replaced.push(path.clone());
            }
            blobs.push(blob.to_string());
            writes.insert(rel);
            plan.write.push(path);
        }
    }
    // New files that are too large for the backup are not in either tree.
    for rel in now.unsaved.iter().filter(|r| !writes.contains(r.as_slice())) {
        if *complete && !was_there(rel) {
            plan.trash.push(abs(rel));
        }
    }
    if left > 0 {
        plan.warnings.push(format!(
            "Left as they are: {left} changed items that may be older than this turn, or are repositories of their own."
        ));
    }

    // Everything needed must still be in the repository (`git gc` may have dropped it).
    let index = dir.join("index");
    if index.exists() {
        let staged = run_git(git(repo_root, Some(&index), &["ls-files", "-s", "-z"]), None)
            .map_err(|e| format!("The saved index cannot be read: {e}"))?;
        blobs.extend(split_nul(&staged).filter(|l| !l.starts_with(b"160000")).filter_map(|l| {
            Some(String::from_utf8_lossy(l.split(|b| *b == b' ').nth(1)?).into_owned())
        }));
    }
    blobs.sort();
    blobs.dedup();
    if !blobs.is_empty() {
        let input = blobs.join("\n") + "\n";
        let cmd = git(repo_root, None, &["cat-file", "--batch-check=%(objecttype)"]);
        let out = run_git(cmd, Some(input.as_bytes()))?;
        if String::from_utf8_lossy(&out).lines().any(|l| l.ends_with("missing")) {
            return Err("Git has cleaned up part of this checkpoint, so its files cannot be restored".into());
        }
    }
    Ok((plan, now.storage))
}

/// Records `storage` as a commit under a private ref, so it survives `git gc` and this app. Returns the ref.
fn backup_ref(storage: &CheckpointStorage) -> Result<String, String> {
    let CheckpointStorage::GitTree { repo_root, worktree_tree_oid, index_tree_oid, head, .. } = storage else {
        return Err("Not a git checkpoint".into());
    };
    let commit = |tree: &str, parents: &[&str], message: &str| {
        let mut cmd = git(repo_root, None, &["commit-tree", tree, "-m", message]);
        for p in parents.iter().filter(|p| !p.is_empty()) {
            cmd.args(["-p", p]);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "feather-code").env(format!("GIT_{who}_EMAIL"), "feather-code@localhost");
        }
        run_git(cmd, None).map(|o| String::from_utf8_lossy(&o).trim().to_string())
    };
    let staged = match index_tree_oid {
        Some(tree) => commit(tree, &[head], "Staged changes before a rewind in feather-code")?,
        None => String::new(),
    };
    let files = commit(worktree_tree_oid, &[head, &staged], "Files before a rewind in feather-code")?;
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let name = format!("{BACKUP_REFS}{ms:013}-{}", SEQ.fetch_add(1, Ordering::Relaxed));
    git_text(repo_root, None, &["update-ref", &name, &files])?;
    if let Ok(refs) = git_text(repo_root, None, &["for-each-ref", "--sort=-refname", "--format=%(refname)", BACKUP_REFS]) {
        for old in refs.lines().skip(KEEP_BACKUP_REFS) {
            let _ = git_text(repo_root, None, &["update-ref", "-d", old]);
        }
    }
    Ok(name)
}

fn restore_git(storage: &CheckpointStorage, now: NewDir, trash_fn: TrashFn) -> Result<RestoreReport, RestoreError> {
    let CheckpointStorage::GitTree { repo_root, worktree_tree_oid, dir, .. } = storage else {
        return Err("Not a git checkpoint".to_string().into());
    };
    let lock = IndexLock::take(index_path(repo_root)?)?;
    let (plan, backup) = plan_git(storage, &now.path)?;
    plan.check()?;
    // The files to write, from an index of their own.
    let target = now.path.join("target");
    git_text(repo_root, Some(&target), &["read-tree", worktree_tree_oid])?;
    let name = backup_ref(&backup).map_err(|e| format!("Cannot save the present files, so nothing was changed: {e}"))?;
    now.keep();

    // From here on files change.
    let how = format!(
        "Your files from before the rewind are saved in git as {name}. To get them back, choose \"Undo last rewind\" in \
         the command palette, or run: git restore --source={name} --worktree -- ."
    );
    let failed = |e: String| RestoreError { message: format!("{e}\n\n{how}"), undo: Some(backup.clone()) };
    plan.clear(trash_fn).map_err(failed)?;

    let modes: Vec<Option<u32>> = plan
        .write
        .iter()
        .map(|p| fs::symlink_metadata(p).ok().filter(fs::Metadata::is_file).map(|m| m.mode() & 0o7777))
        .collect();
    let private_list = fs::read(dir.join("private")).unwrap_or_default();
    let private: HashSet<&[u8]> = split_nul(&private_list).collect();
    let rels: Vec<&[u8]> =
        plan.write.iter().filter_map(|p| Some(p.strip_prefix(repo_root).ok()?.as_os_str().as_bytes())).collect();
    if !rels.is_empty() {
        let mut cmd = git(repo_root, Some(&target), &["-c", "core.sparseCheckout=false"]);
        cmd.args(["checkout-index", "-f", "-z", "--stdin"]);
        run_git(cmd, Some(&join_nul(rels.iter().copied())))
            .map_err(|e| failed(format!("The rewind stopped part-way: {e}")))?;
    }
    let _ = fs::remove_file(&target);
    for ((path, rel), old) in plan.write.iter().zip(&rels).zip(modes) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Err(failed(format!("The rewind stopped part-way: git did not write {}", path.display())));
        };
        if !meta.is_file() {
            continue;
        }
        // Git only knows "executable or not". Keep the rest of the mode, above all "nobody else may read this".
        let mode = meta.mode() & 0o7777;
        let want = match old {
            Some(o) if (o & 0o111 == 0) == (mode & 0o111 == 0) => o,
            Some(o) if o & 0o077 == 0 => mode & 0o700,
            _ if private.contains(rel) => mode & 0o700,
            _ => mode,
        };
        if want != mode {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(want));
        }
    }
    lock.install(&dir.join("index")).map_err(|e| failed(format!("Files are restored, but not what was staged: {e}")))?;
    let _ = git_text(repo_root, None, &["update-index", "-q", "--refresh"]);

    let mut notes = plan.warnings.clone();
    notes.push(how.clone());
    Ok(RestoreReport {
        written: plan.write.len(),
        trashed: plan.trash.len(),
        notes,
        undo: Some(backup),
        unavailable: None,
    })
}

/// Compares a folder with its snapshot. Also returns the mode each file of `write` gets.
fn plan_dir(snapshot_dir: &Path, root: &Path) -> Result<(Plan, Vec<u32>), String> {
    if root.canonicalize().ok().as_deref() != Some(root) || !root.is_dir() {
        return Err(format!("The folder {} no longer exists", root.display()));
    }
    let (manifest, complete) = read_manifest(snapshot_dir)?;
    let mut plan = Plan { root: root.to_path_buf(), ..Default::default() };
    let mut writes = Vec::new();
    for (rel, (kind, mode)) in &manifest {
        if *kind != Seen::Saved {
            continue;
        }
        let path = root.join(rel);
        let saved = snapshot_dir.join(rel);
        let saved_len = fs::metadata(&saved).map_err(|e| format!("The checkpoint is damaged: {}: {e}", rel.display()))?.len();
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
    plan.warn_unsaved(manifest.values().filter(|(k, _)| *k == Seen::Unsaved).count());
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
            "The folder could not be listed completely, so files created since are left in place.".into(),
        ),
    }
    Ok((plan, modes))
}

fn restore_dir(snapshot_dir: &Path, root: &Path, now: NewDir, trash_fn: TrashFn) -> Result<RestoreReport, RestoreError> {
    let (mut plan, modes) = plan_dir(snapshot_dir, root)?;
    if plan.write.is_empty() && plan.trash.is_empty() {
        return Ok(RestoreReport { notes: plan.warnings, ..Default::default() });
    }
    let backup = capture_dir(root, &now.path).ok();
    let backed_up = match &backup {
        Some(CheckpointStorage::DirSnapshot { snapshot_dir, .. }) => read_manifest(snapshot_dir)?.0,
        _ => Manifest::new(),
    };
    for path in &plan.write {
        let held = path.strip_prefix(root).is_ok_and(|r| backed_up.get(r).is_some_and(|(k, _)| *k == Seen::Saved));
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
    let failed = |e: String| RestoreError { message: format!("{e}\n\n{how}"), undo: backup.clone() };
    plan.clear(trash_fn).map_err(failed)?;
    for (path, mode) in plan.write.iter().zip(&modes) {
        let write = || -> Result<(), String> {
            let data = fs::read(snapshot_dir.join(path.strip_prefix(root).map_err(|e| e.to_string())?))
                .map_err(|e| e.to_string())?;
            if path.is_dir() {
                remove_empty_dirs(path).map_err(|e| e.to_string())?;
            }
            crate::sys::write_atomic_private(path, &data)?;
            fs::set_permissions(path, fs::Permissions::from_mode(*mode)).map_err(|e| e.to_string())
        };
        write().map_err(|e| failed(format!("The rewind stopped part-way at {}: {e}", path.display())))?;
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
                assert_eq!(run_git(&repo, &["ls-tree", "-r", "--name-only", worktree_tree_oid]), "first.txt");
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

        assert_eq!(std::fs::read_to_string(repo.join("first.txt")).unwrap(), "hello\n");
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

        let storage = capture_checkpoint_fs_in(
            &root.to_string_lossy(),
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
        assert!(report.unavailable.is_some() && report.text().starts_with("Files were not restored"));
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
            Lab { repo: dir("work"), base: dir("base"), bin: dir("bin") }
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
                    let rel = p.strip_prefix(&self.repo).unwrap().to_string_lossy().replace('/', "+");
                    fs::rename(p, self.bin.join(rel)).map_err(|e| e.to_string())?;
                }
                Ok(())
            })
        }

        fn binned(&self) -> Vec<String> {
            let mut v: Vec<_> =
                fs::read_dir(&self.bin).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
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
        assert_eq!(preview.files, ["[id].js", "a.txt", "b.txt", "i.js", "notes/new.txt", "staged.txt"]);
        assert_eq!(preview.trashed, 3);
        assert!(preview.warnings.iter().any(|w| w.starts_with("Commits or the branch changed")), "{preview:?}");
        assert!(preview.text().contains("6 files will change (3 created since, moved to Trash)"));
        assert_eq!(lab.git(&["status", "--porcelain"]), status, "a preview changes nothing");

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
        assert_eq!(lab.git(&["for-each-ref", "refs/heads", "refs/stash"]).lines().count(), 1);

        // The note names a ref that holds everything.
        let name = lab.git(&["for-each-ref", "--format=%(refname)", BACKUP_REFS]);
        assert!(report.text().contains(&name));
        assert_eq!(lab.git(&["show", &format!("{name}:staged.txt")]), "s");
        assert_eq!(lab.git(&["show", &format!("{name}:b.txt")]), "b2");

        lab.restore(&report.undo.unwrap()).unwrap();
        assert_eq!(lab.git(&["status", "--porcelain"]), status);
        for (file, text) in [("b.txt", "b2\n"), ("staged.txt", "s\n"), ("notes/new.txt", "n\n")] {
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
            [&["ls-files", "-v", "-s"][..], &["status", "--porcelain"], &["diff", "--cached"]].map(|a| lab.git(a))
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
        let CheckpointStorage::GitTree { worktree_tree_oid, .. } = &cp else { panic!() };
        assert_eq!(lab.git(&["show", &format!("{worktree_tree_oid}:a.txt")]), "a9");
        assert!(!lab.git(&["ls-tree", "--name-only", worktree_tree_oid]).contains("old.iso"));

        lab.write("new.iso", &big);
        lab.write("a.txt", "zz\n");
        fs::remove_file(lab.repo.join(".env")).unwrap();
        lab.write("run.sh", "two\n");
        let report = lab.restore(&cp).unwrap();
        assert_eq!(lab.binned(), ["new.iso"]);
        assert!(lab.repo.join("old.iso").exists());
        assert!(report.text().contains("1 large or unreadable"), "{}", report.text());
        assert_eq!([lab.read("a.txt"), lab.read(".env"), lab.read("run.sh")], ["a9\n", "KEY=1\n", "one\n"]);
        assert_eq!((lab.mode(".env"), lab.mode("run.sh")), (0o600, 0o755));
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
        assert!(lab.restore(&cp).unwrap_err().message.contains("Another git command"));
        assert!(lock.exists());
        fs::remove_file(&lock).unwrap();

        // An ignored file, which is not ours to move, sits where a file belongs.
        fs::remove_dir_all(lab.repo.join("dir")).unwrap();
        lab.write("dir/file.txt/precious.log", "p\n");
        assert!(preview_restore(&cp).unwrap_err().contains("in the way"));
        assert!(lab.restore(&cp).unwrap_err().message.contains("in the way"));
        assert_eq!([lab.read("a.txt"), lab.read("dir/file.txt/precious.log")], ["a2\n", "p\n"]);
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
        assert_ne!(cp.own_dir(), lab.save().own_dir(), "each checkpoint has its own folder");
        for i in 0..KEEP_BACKUP_REFS + 2 {
            lab.write("a.txt", format!("{i}\n"));
            lab.restore(&cp).unwrap();
        }
        assert_eq!(lab.git(&["for-each-ref", BACKUP_REFS]).lines().count(), KEEP_BACKUP_REFS);
        assert_eq!(fs::metadata(cp.own_dir().unwrap()).unwrap().mode() & 0o777, 0o700);

        prune_checkpoints(&lab.base, 3, KEEP_AGE);
        assert_eq!(fs::read_dir(&lab.base).unwrap().count(), 3);
        prune_checkpoints(&lab.base, 3, Duration::ZERO);
        assert_eq!(fs::read_dir(&lab.base).unwrap().count(), 0);
        assert!(preview_restore(&cp).unwrap().unavailable.unwrap().contains("cleaned up"));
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
        let cp = lab.save();

        lab.write("shrinks.bin", "now small enough to be saved\n");
        lab.write("secret", "2\n");
        lab.chmod("secret", 0o644);
        lab.write("new/file.txt", "n\n");
        // A file replaced by a link: the file it points to must not be written.
        fs::remove_file(lab.repo.join("sub/keep.txt")).unwrap();
        std::os::unix::fs::symlink("../big.bin", lab.repo.join("sub/keep.txt")).unwrap();

        assert_eq!(preview_restore(&cp).unwrap().files, ["new/file.txt", "secret", "sub/keep.txt"]);
        let report = lab.restore(&cp).unwrap();
        assert_eq!(lab.binned(), ["new+file.txt", "sub+keep.txt"]);
        assert!(!lab.repo.join("new").exists());
        assert_eq!(lab.read("shrinks.bin"), "now small enough to be saved\n");
        assert_eq!(fs::metadata(lab.repo.join("big.bin")).unwrap().len(), big.len() as u64);
        assert_eq!([lab.read("secret"), lab.read("sub/keep.txt")], ["1\n", "k\n"]);
        assert_eq!(lab.mode("secret"), 0o600);
        assert!(lab.repo.join("link").is_symlink());

        lab.restore(&report.undo.unwrap()).unwrap();
        assert_eq!([lab.read("secret"), lab.read("new/file.txt")], ["2\n", "n\n"]);
        assert_eq!(lab.mode("secret"), 0o644);
    }

    #[test]
    fn broad_and_large_folders_are_not_saved() {
        let lab = Lab::plain("refuse");
        for dir in [home(), PathBuf::from("/"), home().parent().unwrap_or(Path::new("/")).to_path_buf()] {
            let s = capture_checkpoint_fs_in(&dir.to_string_lossy(), &lab.base);
            assert!(matches!(&s, CheckpointStorage::Unavailable { reason } if reason.contains("too broad")), "{s:?}");
        }
        for i in 0..=MAX_SNAPSHOT_FILES {
            lab.write(&i.to_string(), "");
        }
        let s = capture_checkpoint_fs_in(&lab.repo.to_string_lossy(), &lab.base);
        assert!(matches!(&s, CheckpointStorage::Unavailable { reason } if reason.contains("too large")), "{s:?}");
        assert_eq!(fs::read_dir(&lab.base).unwrap().count(), 0, "nothing is left on disk");
        assert!(lab.restore(&s).unwrap().unavailable.is_some() && lab.binned().is_empty());
        assert!(preview_restore(&s).unwrap().text().contains("NOT be restored"));
    }

    #[test]
    fn an_incomplete_listing_trashes_nothing() {
        let lab = Lab::plain("partial");
        lab.write("a.txt", "1\n");
        let cp = lab.save();
        let manifest = cp.own_dir().unwrap().join("manifest");
        let data = fs::read(&manifest).unwrap();
        fs::write(&manifest, [b"partial".as_slice(), data.strip_prefix(b"complete").unwrap()].concat()).unwrap();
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
