//! Memory of process trees, read straight from /proc (Linux). Totals use PSS (proportional set size): a shared
//! library counts once across the processes that map it, so sums are not inflated the way RSS sums are.

use std::collections::HashMap;

pub struct ProcTable {
    children: HashMap<u32, Vec<u32>>,
    rss_kb: HashMap<u32, u64>,
}

impl ProcTable {
    pub fn read() -> ProcTable {
        let page_kb = 4u64; // x86_64 and aarch64 Linux default
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut rss_kb = HashMap::new();
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                    continue;
                };
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                    continue;
                };
                // Fields after the command name, which is in parentheses and may contain spaces.
                let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else {
                    continue;
                };
                let f: Vec<&str> = rest.split(' ').collect();
                let ppid: u32 = f.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let rss: u64 = f.get(21).and_then(|s| s.parse().ok()).unwrap_or(0);
                children.entry(ppid).or_default().push(pid);
                rss_kb.insert(pid, rss * page_kb);
            }
        }
        ProcTable { children, rss_kb }
    }

    pub fn tree_rss_kb(&self, root: u32) -> u64 {
        let mut total = 0;
        let mut stack = vec![root];
        while let Some(p) = stack.pop() {
            total += pss_kb(p)
                .or_else(|| self.rss_kb.get(&p).copied())
                .unwrap_or(0);
            if let Some(c) = self.children.get(&p) {
                stack.extend(c);
            }
        }
        total
    }
}

/// Proportional set size of one process, if the kernel lets us read it.
fn pss_kb(pid: u32) -> Option<u64> {
    let t = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    t.lines()
        .find(|l| l.starts_with("Pss:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

// ---------------------------------------------------------------- small file-system and desktop helpers

/// Starts a program without a shell and reaps it on a thread, so finished children never linger as zombies.
pub fn spawn_detached(mut cmd: std::process::Command) -> std::io::Result<()> {
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Follows symlinks at `path` itself (dangling ones too), so a write lands in the file the link names.
fn link_target(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&p) {
            Ok(to) if to.is_absolute() => p = to,
            Ok(to) => p = p.parent().unwrap_or(std::path::Path::new("")).join(to),
            Err(_) => return Ok(p),
        }
    }
    Err(format!("{}: too many symbolic links", path.display()))
}

/// Writes a file through a temporary sibling and a rename, so a reader never sees half of it. An existing file keeps
/// its permissions, and a symlink stays a symlink: the file it names is replaced.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    write_atomic_mode(path, data, false)
}

/// `write_atomic` for secrets: the file is readable by its owner only (0600), from the first byte on.
pub fn write_atomic_private(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    write_atomic_mode(path, data, true)
}

fn write_atomic_mode(path: &std::path::Path, data: &[u8], private: bool) -> Result<(), String> {
    use crate::platform::{MetadataExt, OpenOptionsExt};
    use std::io::Write;
    let path = &link_target(path)?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let mode = if private {
        Some(0o600)
    } else {
        std::fs::metadata(path).ok().map(|m| m.mode() & 0o7777)
    };
    // pid + a per-process counter, so two threads writing the same file at once do not share a temp file.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".feather-{}.{n}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp); // left by a crashed run that had the same pid
    let write = || -> std::io::Result<()> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true)
            .create_new(true)
            .mode(if mode.is_some() { 0o600 } else { 0o666 });
        let mut f = o.open(&tmp)?;
        f.write_all(data)?;
        if let Some(m) = mode {
            crate::platform::set_file_mode(&f, m)?;
        }
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// Runs a helper that should answer at once. Past `timeout` it is killed and there is no output. A clipboard tool
/// asks the window that owns the selection; when that is this app, whose event loop is waiting here, no answer comes.
fn output_within(mut cmd: std::process::Command, timeout: std::time::Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut v = Vec::new();
        let ok = out.read_to_end(&mut v).is_ok();
        let _ = tx.send(ok.then_some(v));
    });
    let end = std::time::Instant::now() + timeout;
    let data = rx.recv_timeout(timeout).ok().flatten();
    // Its output has ended (or time is up): it gets what is left of the time to exit by itself.
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return data.filter(|_| st.success()),
            Ok(None) if data.is_some() && std::time::Instant::now() < end => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

// ---------------------------------------------------------------- waiting for agents to exit

/// `(state, parent, process group)` of a process.
fn proc_stat(pid: u32) -> Option<(char, u32, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = stat.get(stat.rfind(')')? + 2..)?.split(' ');
    Some((
        f.next()?.chars().next()?,
        f.next()?.parse().ok()?,
        f.next()?.parse().ok()?,
    ))
}

/// Whether process group `pgid` still has a member that can run (zombies cannot).
fn group_alive(pgid: u32) -> bool {
    if !crate::platform::group_exists(pgid) {
        return false;
    }
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return true;
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .any(|pid| {
            proc_stat(pid).is_some_and(|(state, _, g)| g == pgid && !matches!(state, 'Z' | 'X'))
        })
}

/// Every process below `roots`, whichever group it is in.
pub fn descendants(roots: &[u32]) -> Vec<u32> {
    if roots.is_empty() {
        return Vec::new();
    }
    let t = ProcTable::read();
    let mut out = Vec::new();
    let mut stack = roots.to_vec();
    while let Some(p) = stack.pop() {
        for c in t.children.get(&p).into_iter().flatten() {
            out.push(*c);
            stack.push(*c);
        }
    }
    out
}

/// Waits for stopped agents to be gone: `groups` are the process groups they led, `others` the processes below them
/// that may have left the group. False when a group outlives `timeout`; true otherwise, with the number of `others`
/// still running (servers left in the background, say) after a short grace period.
pub fn wait_stopped(groups: &[u32], others: &[u32], timeout: std::time::Duration) -> (bool, usize) {
    let step = std::time::Duration::from_millis(25);
    let end = std::time::Instant::now() + timeout;
    while groups.iter().any(|g| group_alive(*g)) {
        if std::time::Instant::now() >= end {
            return (false, 0);
        }
        std::thread::sleep(step);
    }
    let grace = end.min(std::time::Instant::now() + std::time::Duration::from_millis(500));
    loop {
        let left = others
            .iter()
            .filter(|p| proc_stat(**p).is_some_and(|s| !matches!(s.0, 'Z' | 'X')))
            .count();
        if left == 0 || std::time::Instant::now() >= grace {
            return (true, left);
        }
        std::thread::sleep(step);
    }
}

/// Percent-encodes a path for a file:// URI: every byte outside [A-Za-z0-9/._~-].
pub fn uri_encode(path: &str) -> String {
    let mut s = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/._~-".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// `file://` URI of an absolute path.
pub fn file_uri(path: &str) -> String {
    format!("file://{}", uri_encode(path))
}

#[cfg(any(test, not(any(windows, target_os = "macos"))))]
/// A string as a GVariant text literal, for gdbus arguments: otherwise text such as `[1]` or `'x'` is parsed as GVariant.
pub fn gv(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Image media type by extension; "" for anything else.
pub fn mime_of(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        _ => "",
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
/// Escapes the few characters notification servers read as markup in a body.
fn markup_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(all(not(test), any(windows, target_os = "macos")))]
pub use crate::platform::desktop::move_to_trash as trash;
#[cfg(any(windows, target_os = "macos"))]
pub use crate::platform::desktop::{desktop_notify, reveal};

#[cfg(not(any(windows, target_os = "macos")))]
/// A desktop notification: notify-send when installed, otherwise the freedesktop Notifications service over gdbus.
pub fn desktop_notify(title: &str, body: &str) -> Result<(), String> {
    let body = markup_escape(body);
    if let Some(ns) = crate::backends::find_program("", "notify-send", &[]) {
        let mut c = std::process::Command::new(ns);
        c.args(["-a", "feather-code", "--", title, &body]);
        if spawn_detached(c).is_ok() {
            return Ok(());
        }
    }
    let mut c = std::process::Command::new("gdbus");
    c.args([
        "call",
        "--session",
        "--dest",
        "org.freedesktop.Notifications",
        "--object-path",
        "/org/freedesktop/Notifications",
        "--method",
        "org.freedesktop.Notifications.Notify",
    ]);
    c.args([
        gv("feather-code"),
        "0".into(),
        gv(""),
        gv(title),
        gv(&body),
        "[]".into(),
        "{}".into(),
        "8000".into(),
    ]);
    spawn_detached(c).map_err(|e| format!("no notifier: {e}"))
}

/// Marks a cached file as just used, so `prune_old` keeps it. Errors are ignored.
pub fn touch(path: &std::path::Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

/// Deletes files in `dir` last changed more than `days` ago (the image cache: pastes and transcript images), except
/// those whose name appears in `in_use`, the saved tabs: a draft may still have an old paste attached.
pub fn prune_old(dir: &std::path::Path, days: u64, in_use: &str) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let Some(cut) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(days * 86400))
    else {
        return;
    };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_file()
            && m.modified().map(|t| t < cut).unwrap_or(false)
            && !in_use.contains(&*e.file_name().to_string_lossy())
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Folder: opened in the default file manager. File: selected in it if it can do that, else its folder is opened.
/// Files are looked up on a thread, so the caller never waits.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn reveal(p: &std::path::Path) -> Result<(), String> {
    let open = |d: &std::path::Path| {
        spawn_detached(crate::platform::open_command(d)).map_err(|e| format!("xdg-open: {e}"))
    };
    if p.is_dir() {
        return open(p);
    }
    let file = p.to_path_buf();
    std::thread::spawn(move || {
        if !select_in_file_manager(&file) {
            let _ = open(file.parent().unwrap_or(std::path::Path::new("/")));
        }
    });
    Ok(())
}

/// Any installed file manager may own the D-Bus name for this, not only the default one, so that is checked first.
#[cfg(not(any(windows, target_os = "macos")))]
fn select_in_file_manager(file: &std::path::Path) -> bool {
    let default = default_file_manager();
    if default.as_deref() == Some("feather-fm") {
        let mut c = std::process::Command::new("feather-fm");
        c.arg("--select").arg(file);
        return spawn_detached(c).is_ok();
    }
    let gdbus = |dest: &str, path: &str, method: &str, args: &[String]| {
        let out = std::process::Command::new("gdbus")
            .args(["call", "--session", "--timeout", "4", "--dest", dest])
            .args(["--object-path", path, "--method", method])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    const FM: &str = "org.freedesktop.FileManager1";
    const BUS: &str = "org.freedesktop.DBus";
    if let Some(default) = default {
        // Fails if it is already running, which is fine.
        gdbus(
            BUS,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.StartServiceByName",
            &[gv(FM), "0".into()],
        );
        let owner = gdbus(
            BUS,
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus.GetConnectionUnixProcessID",
            &[gv(FM)],
        )
        // `(uint32 2868,)`
        .and_then(|s| {
            let pid = s.trim().strip_prefix("(uint32 ")?.trim_end_matches(",)");
            std::fs::read_link(format!("/proc/{pid}/exe")).ok()
        });
        if owner.is_some_and(|exe| !same_program(&default, &exe)) {
            return false;
        }
    }
    gdbus(
        FM,
        "/org/freedesktop/FileManager1",
        "org.freedesktop.FileManager1.ShowItems",
        &[
            format!("[{}]", gv(&file_uri(&file.to_string_lossy()))),
            gv(""),
        ],
    )
    .is_some()
}

/// Whether `exe` belongs to `program`: COSMIC Files, for one, answers from `cosmic-files-applet`.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn same_program(program: &str, exe: &std::path::Path) -> bool {
    exe.file_name().is_some_and(|n| {
        n.to_string_lossy()
            .to_lowercase()
            .starts_with(&program.to_lowercase())
    })
}

/// The program that the desktop opens folders with.
#[cfg(not(any(windows, target_os = "macos")))]
fn default_file_manager() -> Option<String> {
    let out = std::process::Command::new("xdg-mime")
        .args(["query", "default", "inode/directory"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let entry = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if entry.is_empty() || entry.contains('/') {
        return None;
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| crate::backends::home().join(".local/share"));
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(data_home)
        .chain(std::env::split_paths(&data_dirs))
        .find_map(|d| std::fs::read_to_string(d.join("applications").join(&entry)).ok())
        .and_then(|text| program_of_entry(&text))
}

/// The program's name in the first `Exec` line of a desktop entry.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn program_of_entry(text: &str) -> Option<String> {
    let line = text.lines().find_map(|l| l.strip_prefix("Exec="))?;
    let words = shell_words::split(line).ok()?;
    let program = words
        .iter()
        .find(|w| *w != "env" && !w.contains('='))?
        .rsplit('/')
        .next()?;
    Some(program.to_string())
}

/// Moves paths to the freedesktop Trash with `gio trash` (per-volume trash included). Never deletes outright.
#[cfg(not(any(test, windows, target_os = "macos")))]
pub fn trash(paths: &[std::path::PathBuf]) -> Result<(), String> {
    // In parts, for the limit on the length of a command line.
    for part in paths.chunks(200) {
        let out = std::process::Command::new("gio")
            .arg("trash")
            .arg("--")
            .args(part)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("cannot run gio: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "gio trash failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

/// Test builds move into a temporary folder instead, so no test touches the person's real Trash.
#[cfg(test)]
pub fn trash(paths: &[std::path::PathBuf]) -> Result<(), String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let bin = std::env::temp_dir().join(format!("feather-test-trash-{}", std::process::id()));
    std::fs::create_dir_all(&bin).map_err(|e| format!("fake trash: {e}"))?;
    for path in paths {
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::rename(path, bin.join(n.to_string()))
            .map_err(|e| format!("fake trash {}: {e}", path.display()))?;
    }
    Ok(())
}

/// The person's downloads folder: $XDG_DOWNLOAD_DIR, else the one named in ~/.config/user-dirs.dirs, else ~/Downloads,
/// else home.
pub fn download_dir() -> std::path::PathBuf {
    let home = crate::backends::home();
    let sub = |v: &str| -> std::path::PathBuf {
        let v = v.trim().trim_matches('"');
        let v = v
            .strip_prefix("$HOME")
            .map(|r| format!("{}{}", home.display(), r))
            .unwrap_or_else(|| v.to_string());
        std::path::PathBuf::from(v)
    };
    if let Some(v) = std::env::var_os("XDG_DOWNLOAD_DIR") {
        let p = sub(&v.to_string_lossy());
        if p.is_dir() {
            return p;
        }
    }
    let dirs = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("user-dirs.dirs");
    if let Ok(s) = std::fs::read_to_string(dirs) {
        for line in s.lines() {
            if let Some(v) = line.trim().strip_prefix("XDG_DOWNLOAD_DIR=") {
                let p = sub(v);
                if p.is_absolute() && p.is_dir() {
                    return p;
                }
            }
        }
    }
    let d = home.join("Downloads");
    if d.is_dir() {
        d
    } else {
        home
    }
}

/// Saves text under a cleaned-up name in the downloads folder, never over an existing file (name-2.md, name-3.md…).
pub fn save_text(name: &str, text: &str) -> Result<std::path::PathBuf, String> {
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(80)
        .collect();
    clean = clean.trim_start_matches('.').to_string();
    if clean.is_empty() {
        clean = "transcript.md".into();
    }
    let dir = download_dir();
    let (stem, ext) = match clean.rfind('.') {
        Some(i) if i > 0 => (clean[..i].to_string(), clean[i..].to_string()),
        _ => (clean.clone(), String::new()),
    };
    let mut path = dir.join(&clean);
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Reads an image from the desktop clipboard (Wayland `wl-paste`, else X11 `xclip`).
/// Returns `(bytes, ext, mime)` when an image is on the clipboard, or `None` if only text / empty.
pub fn clipboard_image() -> Option<(Vec<u8>, &'static str, &'static str)> {
    const TYPES: &[(&str, &str)] = &[
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/webp", "webp"),
        ("image/gif", "gif"),
    ];
    // Listing the types is quick; the image itself can be large. Both are bounded, since this runs on the UI thread.
    let short = std::time::Duration::from_millis(700);
    let long = std::time::Duration::from_secs(3);
    let run = |prog: &str, args: &[&str], limit| {
        let mut c = std::process::Command::new(prog);
        c.args(args);
        output_within(c, limit)
    };
    let pick = |list: Vec<u8>| {
        let list = String::from_utf8_lossy(&list).into_owned();
        TYPES
            .iter()
            .find(|(mime, _)| list.lines().any(|l| l.trim() == *mime))
            .copied()
    };
    if let Some(wl) = crate::backends::find_program("", "wl-paste", &[]) {
        if let Some(list) = run(&wl, &["--list-types"], short) {
            // The compositor answered, so xclip has nothing to add.
            let (mime, ext) = pick(list)?;
            let img = run(&wl, &["--no-newline", "--type", mime], long)?;
            return (!img.is_empty()).then_some((img, ext, mime));
        }
    }
    let xc = crate::backends::find_program("", "xclip", &[])?;
    let (mime, ext) = pick(run(
        &xc,
        &["-selection", "clipboard", "-t", "TARGETS", "-o"],
        short,
    )?)?;
    let img = run(&xc, &["-selection", "clipboard", "-t", mime, "-o"], long)?;
    (!img.is_empty()).then_some((img, ext, mime))
}

/// Saves pasted image bytes into the image cache (updating mtime on cache hit) and returns the path.
pub fn save_pasted_image(bytes: &[u8], ext: &str) -> Result<std::path::PathBuf, String> {
    if bytes.is_empty() || bytes.len() > 40 << 20 {
        return Err("Image is empty or larger than 40 MB".into());
    }
    let path = crate::backends::img_cache_dir()
        .join(format!("paste-{:016x}.{ext}", crate::backends::fnv(bytes)));
    if path.is_file() {
        touch(&path);
    } else {
        write_atomic(&path, bytes)?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_file_manager_is_told_from_others() {
        let entry = "[Desktop Entry]\nName=F\nExec=env A=1 \"/usr/bin/cosmic-files\" %U\n[Desktop Action n]\nExec=x\n";
        assert_eq!(program_of_entry(entry).as_deref(), Some("cosmic-files"));
        assert_eq!(program_of_entry("Name=F\n"), None);
        let exe = std::path::Path::new("/usr/bin/cosmic-files-applet");
        assert!(same_program("cosmic-files", exe));
        assert!(!same_program("nautilus", exe));
        assert!(same_program(
            "thunar",
            std::path::Path::new("/usr/bin/Thunar")
        ));
    }
    use crate::util::temp_dir;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn write_atomic_keeps_modes_and_links_and_cleans_up() {
        let d = temp_dir("atomic");
        for m in [0o600, 0o755, 0o444] {
            let f = d.join(format!("m{m:o}"));
            std::fs::write(&f, "old").unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(m)).unwrap();
            write_atomic(&f, b"new").unwrap();
            assert_eq!((std::fs::read(&f).unwrap(), mode(&f)), (b"new".to_vec(), m));
        }
        // A new file gets the same mode as any other.
        std::fs::write(d.join("plain"), "").unwrap();
        write_atomic(&d.join("sub/fresh"), b"x").unwrap();
        assert_eq!(mode(&d.join("sub/fresh")), mode(&d.join("plain")));
        // Private: also when the file was open to everyone.
        write_atomic_private(&d.join("secret"), b"x").unwrap();
        write_atomic_private(&d.join("plain"), b"x").unwrap();
        assert_eq!(
            (mode(&d.join("secret")), mode(&d.join("plain"))),
            (0o600, 0o600)
        );

        std::fs::create_dir(d.join("real")).unwrap();
        std::os::unix::fs::symlink("real/target", d.join("link")).unwrap();
        for text in ["dangling", "existing"] {
            write_atomic(&d.join("link"), text.as_bytes()).unwrap();
            assert!(std::fs::symlink_metadata(d.join("link"))
                .unwrap()
                .is_symlink());
            assert_eq!(
                std::fs::read_to_string(d.join("real/target")).unwrap(),
                text
            );
        }

        // The rename fails over a folder: nothing is left behind.
        std::fs::create_dir_all(d.join("dir/full")).unwrap();
        assert!(write_atomic(&d.join("dir"), b"x").is_err());
        assert!(std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_keeps_images_that_saved_tabs_use() {
        let d = temp_dir("prune");
        let old = std::time::SystemTime::now() - Duration::from_secs(30 * 86400);
        for n in ["paste-1.png", "paste-2.png", "new.png"] {
            std::fs::write(d.join(n), "x").unwrap();
            if n != "new.png" {
                std::fs::File::options()
                    .append(true)
                    .open(d.join(n))
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
            }
        }
        prune_old(&d, 14, r#"{"attachments":[{"path":"/c/img/paste-1.png"}]}"#);
        assert!(d.join("paste-1.png").exists() && d.join("new.png").exists());
        assert!(!d.join("paste-2.png").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn helpers_are_cut_off_and_agents_waited_for() {
        let sh = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        };
        let t = Instant::now();
        assert_eq!(
            output_within(sh("printf hi"), Duration::from_secs(5)),
            Some(b"hi".to_vec())
        );
        assert_eq!(output_within(sh("exit 1"), Duration::from_secs(5)), None);
        assert_eq!(
            output_within(sh("exec sleep 20"), Duration::from_millis(100)),
            None
        );
        assert!(t.elapsed() < Duration::from_secs(4));

        let mut agent = sh("sleep 0.3").process_group(0).spawn().unwrap();
        let pid = agent.id();
        assert_eq!(
            wait_stopped(&[pid], &[], Duration::from_millis(50)),
            (false, 0)
        );
        // Not reaped yet, so it ends as a zombie: that counts as gone.
        assert_eq!(wait_stopped(&[pid], &[], Duration::from_secs(5)), (true, 0));
        agent.wait().unwrap();
        assert_eq!(
            wait_stopped(&[pid, 0, 1], &[], Duration::from_millis(50)),
            (true, 0)
        );
    }
}
