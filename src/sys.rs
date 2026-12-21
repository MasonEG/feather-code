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
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
                let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
                // Fields after the command name, which is in parentheses and may contain spaces.
                let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else { continue };
                let f: Vec<&str> = rest.split(' ').collect();
                let ppid: u32 = f.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let rss: u64 = f.get(21).and_then(|s| s.parse().ok()).unwrap_or(0);
                children.entry(ppid).or_default().push(pid);
                rss_kb.insert(pid, rss * page_kb);
            }
        }
        ProcTable { children, rss_kb }
    }

    /// Processes whose command line contains both words, children of matching processes excluded.
    pub fn matching(&self, a: &str, b: &str) -> Vec<u32> {
        let mut v = Vec::new();
        for pid in self.rss_kb.keys() {
            if let Ok(c) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                let c = String::from_utf8_lossy(&c);
                if c.contains(a) && c.contains(b) {
                    v.push(*pid);
                }
            }
        }
        let set: std::collections::HashSet<u32> = v.iter().copied().collect();
        v.retain(|p| !self.children.iter().any(|(pp, c)| set.contains(pp) && c.contains(p)));
        v
    }

    pub fn tree_rss_kb(&self, root: u32) -> u64 {
        let mut total = 0;
        let mut stack = vec![root];
        while let Some(p) = stack.pop() {
            total += pss_kb(p).or_else(|| self.rss_kb.get(&p).copied()).unwrap_or(0);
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
    t.lines().find(|l| l.starts_with("Pss:"))?.split_whitespace().nth(1)?.parse().ok()
}

// ---------------------------------------------------------------- small file-system and desktop helpers

/// Starts a program without a shell and reaps it on a thread, so finished children never linger as zombies.
pub fn spawn_detached(mut cmd: std::process::Command) -> std::io::Result<()> {
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Writes a file through a temporary sibling and a rename, so a reader never sees half of it.
pub fn write_atomic(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    // pid + a per-process counter, so two threads writing the same file at once do not share a temp file.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{n}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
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

/// A string as a GVariant text literal, for gdbus arguments: otherwise text such as `[1]` or `'x'` is parsed as GVariant.
pub fn gv(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Image media type by extension; "" for anything else.
pub fn mime_of(path: &std::path::Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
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

/// Escapes the few characters notification servers read as markup in a body.
fn markup_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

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
        "call", "--session", "--dest", "org.freedesktop.Notifications", "--object-path", "/org/freedesktop/Notifications",
        "--method", "org.freedesktop.Notifications.Notify",
    ]);
    c.args([gv("feather-code"), "0".into(), gv(""), gv(title), gv(&body), "[]".into(), "{}".into(), "8000".into()]);
    spawn_detached(c).map_err(|e| format!("no notifier: {e}"))
}

/// Deletes files in `dir` last changed more than `days` ago (the image cache: pastes and transcript images).
/// Marks a cached file as just used, so `prune_old` keeps it. Errors are ignored.
pub fn touch(path: &std::path::Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(path) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

pub fn prune_old(dir: &std::path::Path, days: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let Some(cut) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(days * 86400)) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_file() && m.modified().map(|t| t < cut).unwrap_or(false) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The desktop's file chooser: zenity, else kdialog. Paths chosen, or none when cancelled or neither is installed.
pub fn pick_files(cwd: &str) -> Vec<String> {
    let start = if cwd.ends_with('/') { cwd.to_string() } else { format!("{cwd}/") };
    let mut tries: Vec<std::process::Command> = Vec::new();
    if let Some(z) = crate::backends::find_program("", "zenity", &[]) {
        let mut c = std::process::Command::new(z);
        c.args(["--file-selection", "--multiple", "--separator=\n", "--title=Attach files", "--filename"]).arg(&start);
        tries.push(c);
    }
    if let Some(k) = crate::backends::find_program("", "kdialog", &[]) {
        let mut c = std::process::Command::new(k);
        c.args(["--getopenfilename", &start, "--multiple", "--separate-output", "--title", "Attach files"]);
        tries.push(c);
    }
    for mut c in tries {
        c.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let Ok(out) = c.output() else { continue };
        // Exit 1 is a cancel: an answer, so do not ask the next chooser.
        return if out.status.success() {
            String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| l.starts_with('/')).map(String::from).collect()
        } else {
            Vec::new()
        };
    }
    Vec::new()
}

/// Folder: opened in the file manager. File: selected in it through FileManager1.ShowItems, falling back to
/// opening its folder when no file manager offers that (checked on a thread, so the caller never waits).
pub fn reveal(p: &std::path::Path) -> Result<(), String> {
    let open = |d: &std::path::Path| {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(d);
        spawn_detached(c).map_err(|e| format!("xdg-open: {e}"))
    };
    if p.is_dir() {
        return open(p);
    }
    let uri = file_uri(&p.to_string_lossy());
    let dir = p.parent().unwrap_or(std::path::Path::new("/")).to_path_buf();
    std::thread::spawn(move || {
        let ok = std::process::Command::new("gdbus")
            .args([
                "call", "--session", "--timeout", "4", "--dest", "org.freedesktop.FileManager1",
                "--object-path", "/org/freedesktop/FileManager1", "--method", "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(format!("[{}]", gv(&uri)))
            .arg(gv(""))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let _ = open(&dir);
        }
    });
    Ok(())
}

/// Moves paths to the freedesktop Trash with `gio trash` (per-volume trash included). Never deletes outright.
pub fn trash(paths: &[std::path::PathBuf]) -> Result<(), String> {
    let out = std::process::Command::new("gio")
        .arg("trash")
        .arg("--")
        .args(paths)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run gio: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("gio trash failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// The person's downloads folder: $XDG_DOWNLOAD_DIR, else the one named in ~/.config/user-dirs.dirs, else ~/Downloads,
/// else home.
pub fn download_dir() -> std::path::PathBuf {
    let home = crate::backends::home();
    let sub = |v: &str| -> std::path::PathBuf {
        let v = v.trim().trim_matches('"');
        let v = v.strip_prefix("$HOME").map(|r| format!("{}{}", home.display(), r)).unwrap_or_else(|| v.to_string());
        std::path::PathBuf::from(v)
    };
    if let Some(v) = std::env::var_os("XDG_DOWNLOAD_DIR") {
        let p = sub(&v.to_string_lossy());
        if p.is_dir() {
            return p;
        }
    }
    let dirs = std::env::var_os("XDG_CONFIG_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs");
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
    if d.is_dir() { d } else { home }
}

/// Saves text under a cleaned-up name in the downloads folder, never over an existing file (name-2.md, name-3.md…).
pub fn save_text(name: &str, text: &str) -> Result<std::path::PathBuf, String> {
    let mut clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' }).take(80).collect();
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
    if let Some(wl) = crate::backends::find_program("", "wl-paste", &[]) {
        if let Ok(out) = std::process::Command::new(&wl).arg("--list-types").output() {
            if out.status.success() {
                let list = String::from_utf8_lossy(&out.stdout);
                for &(mime, ext) in TYPES {
                    if list.lines().any(|l| l.trim() == mime) {
                        if let Ok(img) = std::process::Command::new(&wl)
                            .args(["--no-newline", "--type", mime])
                            .output()
                        {
                            if img.status.success() && !img.stdout.is_empty() {
                                return Some((img.stdout, ext, mime));
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(xc) = crate::backends::find_program("", "xclip", &[]) {
        if let Ok(out) = std::process::Command::new(&xc)
            .args(["-selection", "clipboard", "-t", "TARGETS", "-o"])
            .output()
        {
            if out.status.success() {
                let list = String::from_utf8_lossy(&out.stdout);
                for &(mime, ext) in TYPES {
                    if list.lines().any(|l| l.trim() == mime) {
                        if let Ok(img) = std::process::Command::new(&xc)
                            .args(["-selection", "clipboard", "-t", mime, "-o"])
                            .output()
                        {
                            if img.status.success() && !img.stdout.is_empty() {
                                return Some((img.stdout, ext, mime));
                            }
                        }
                    }
                }
            }
        }
    }
    None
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
