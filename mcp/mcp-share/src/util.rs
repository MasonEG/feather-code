use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    let dir = match base {
        Some(b) => b.join("mcp-share"),
        None => PathBuf::from(format!("/tmp/mcp-share-{}", unsafe { libc::getuid() })),
    };
    let _ = fs::create_dir_all(&dir);
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    dir
}

pub fn sock_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("{key}.sock"))
}
pub fn log_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("{key}.log"))
}
pub fn lock_path(key: &str) -> PathBuf {
    runtime_dir().join(format!("{key}.lock"))
}

/// Open the per-server log file (append). Truncated when it grows past 5 MB.
pub fn open_log(key: &str) -> fs::File {
    let p = log_path(key);
    let too_big = fs::metadata(&p).map(|m| m.len() > 5 << 20).unwrap_or(false);
    let mut o = fs::OpenOptions::new();
    o.create(true);
    if too_big {
        o.write(true).truncate(true);
    } else {
        o.append(true);
    }
    o.open(&p).unwrap_or_else(|_| fs::File::create("/dev/null").unwrap())
}

pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn sanitize(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect();
    out.truncate(40);
    if out.is_empty() {
        out.push_str("mcp");
    }
    out
}

/// Daemon identity: `<name>-<hash>` where the hash covers the command line plus any
/// environment variables / cwd the user declared relevant. Two configs that differ in
/// those never share a process, even under the same --name.
pub fn compute_key(name: Option<&str>, cmd: &[String], key_env: &[String], key_cwd: bool) -> String {
    let mut h = Vec::new();
    for a in cmd {
        h.extend_from_slice(a.as_bytes());
        h.push(0);
    }
    for e in key_env {
        h.extend_from_slice(e.as_bytes());
        h.push(b'=');
        if let Some(v) = std::env::var_os(e) {
            h.extend_from_slice(v.as_bytes());
        }
        h.push(0);
    }
    if key_cwd {
        if let Ok(c) = std::env::current_dir() {
            h.extend_from_slice(c.as_os_str().as_bytes());
        }
    }
    let hash = format!("{:016x}", fnv64(&h));
    let label = match name {
        Some(n) => sanitize(n),
        None => {
            // most descriptive word of the command: basename of the last non-flag argument
            let word = cmd.iter().rev().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or("mcp");
            sanitize(Path::new(word).file_name().and_then(|s| s.to_str()).unwrap_or("mcp"))
        }
    };
    format!("{label}-{}", &hash[..10])
}

fn proc_status_field(pid: i32, field: &str) -> Option<String> {
    let s = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines()
        .find(|l| l.starts_with(field))
        .map(|l| l[field.len()..].trim().to_string())
}

/// Resident set size in kB.
pub fn rss_kb(pid: i32) -> u64 {
    proc_status_field(pid, "VmRSS:")
        .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse().ok()))
        .unwrap_or(0)
}

pub fn ppid(pid: i32) -> i32 {
    proc_status_field(pid, "PPid:").and_then(|v| v.parse().ok()).unwrap_or(0)
}

pub fn comm(pid: i32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// pid plus all of its descendants.
pub fn process_tree(root: i32) -> Vec<i32> {
    let mut all: Vec<(i32, i32)> = Vec::new();
    if let Ok(rd) = fs::read_dir("/proc") {
        for e in rd.flatten() {
            if let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) {
                all.push((pid, ppid(pid)));
            }
        }
    }
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        for (c, pp) in &all {
            if *pp == p && !out.contains(c) {
                out.push(*c);
            }
        }
        i += 1;
    }
    out
}

pub fn peer_pid(fd: i32) -> i32 {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len)
    };
    if r == 0 { cred.pid } else { 0 }
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

pub fn spawn<F: FnOnce() + Send + 'static>(f: F) {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(f)
        .expect("spawn thread");
}
