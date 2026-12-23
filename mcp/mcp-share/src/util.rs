use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    match base {
        Some(b) => {
            let dir = b.join("mcp-share");
            let _ = fs::create_dir_all(&dir);
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            dir
        }
        None => {
            // /tmp is shared: someone else may have made this directory first.
            let uid = unsafe { libc::getuid() };
            let dir = PathBuf::from(format!("/tmp/mcp-share-{uid}"));
            if let Err(e) = private_dir(&dir, uid) {
                eprintln!(
                    "mcp-share: {} {e}. Remove it or set XDG_RUNTIME_DIR.",
                    dir.display()
                );
                std::process::exit(1);
            }
            dir
        }
    }
}

/// Create `dir`, or accept it only if it is a real directory owned by `uid` with mode 0700.
fn private_dir(dir: &Path, uid: u32) -> Result<(), String> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            // odd umask
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot be created: {e}")),
    }
    let m = fs::symlink_metadata(dir).map_err(|e| format!("cannot be read: {e}"))?;
    if !m.is_dir() {
        return Err("is not a real directory".into());
    }
    if m.uid() != uid {
        return Err("belongs to another user".into());
    }
    if m.mode() & 0o777 != 0o700 {
        return Err(format!("has mode {:o}, not 700", m.mode() & 0o777));
    }
    Ok(())
}

fn secret_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    [
        "key",
        "token",
        "secret",
        "passw",
        "pwd",
        "auth",
        "credential",
        "cookie",
    ]
    .iter()
    .any(|w| n.contains(w))
}

fn secret_value(v: &str) -> bool {
    let prefixes = [
        "sk-",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "hf_",
        "AKIA",
        "AIza",
        "eyJ",
    ];
    v.to_ascii_lowercase().starts_with("bearer ")
        || (v.len() >= 16 && prefixes.iter().any(|p| v.starts_with(p)))
}

fn redact_url(u: &str) -> String {
    let (head, query) = match u.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (u, None),
    };
    let mut out = head.to_string();
    if let Some(i) = head.find("://") {
        let rest = &head[i + 3..];
        let auth = &rest[..rest.find('/').unwrap_or(rest.len())];
        if let Some(at) = auth.rfind('@') {
            out = format!("{}***{}", &head[..i + 3], &rest[at..]);
        }
    }
    if let Some(q) = query {
        let q: Vec<String> = q
            .split('&')
            .map(|p| match p.split_once('=') {
                Some((k, v)) if secret_name(k) || secret_value(v) => format!("{k}=***"),
                _ => p.to_string(),
            })
            .collect();
        out.push('?');
        out.push_str(&q.join("&"));
    }
    out
}

/// The command line as shown in `--status` and logs, with secret-looking values hidden.
pub fn redact(cmd: &[String]) -> Vec<String> {
    let mut hide_next = false;
    cmd.iter()
        .map(|a| {
            if std::mem::take(&mut hide_next) && !a.starts_with('-') {
                return "***".to_string();
            }
            if a.starts_with('-') && !a.contains('=') && secret_name(a) {
                hide_next = true;
                return a.clone();
            }
            if secret_value(a) {
                return "***".to_string();
            }
            if let Some((k, v)) = a.split_once(": ") {
                if !k.contains(' ') && (secret_name(k) || secret_value(v)) {
                    return format!("{k}: ***"); // HTTP header
                }
            }
            if let Some((k, v)) = a.split_once('=') {
                if !k.contains(['/', '?', ' '])
                    && !v.is_empty()
                    && (secret_name(k) || secret_value(v))
                {
                    return format!("{k}=***");
                }
            }
            if a.contains("://") {
                return redact_url(a);
            }
            a.clone()
        })
        .collect()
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
    o.open(&p)
        .unwrap_or_else(|_| fs::File::create("/dev/null").unwrap())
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
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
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
pub fn compute_key(
    name: Option<&str>,
    cmd: &[String],
    key_env: &[String],
    key_cwd: bool,
) -> String {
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
            let shown = redact(cmd); // the label is visible: never take it from a secret
            let word = shown
                .iter()
                .rev()
                .find(|a| !a.starts_with('-') && !a.contains("***"))
                .map(String::as_str)
                .unwrap_or("mcp");
            sanitize(
                Path::new(word)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("mcp"),
            )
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
    proc_status_field(pid, "PPid:")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub fn comm(pid: i32) -> String {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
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

/// The pid of the process on the other end of a unix socket, or 0 if unknown.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn peer_pid(fd: i32) -> i32 {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if r == 0 {
        cred.pid
    } else {
        0
    }
}

/// The pid of the process on the other end of a unix socket, or 0 if unknown.
#[cfg(target_vendor = "apple")]
pub fn peer_pid(fd: i32) -> i32 {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            &mut pid as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if r == 0 {
        pid
    } else {
        0
    }
}

/// Other unixes: the pid is only shown in `--status` and logs, so unknown is fine.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
pub fn peer_pid(_fd: i32) -> i32 {
    0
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_dir_rejects_links_owners_and_modes() {
        let base = std::env::temp_dir().join(format!("mcp-share-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let me = unsafe { libc::getuid() };
        let d = base.join("d");
        assert_eq!(private_dir(&d, me), Ok(()));
        assert_eq!(
            private_dir(&d, me),
            Ok(()),
            "an existing good directory is accepted"
        );
        assert!(private_dir(&d, me + 1)
            .unwrap_err()
            .contains("another user"));
        std::os::unix::fs::symlink(&d, base.join("link")).unwrap();
        assert!(private_dir(&base.join("link"), me)
            .unwrap_err()
            .contains("real directory"));
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_dir(&d, me).unwrap_err().contains("755"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn secrets_are_redacted() {
        let cmd: Vec<String> = [
            "node",
            "server.js",
            "--api-key",
            "abc123",
            "--token=xyz",
            "API_KEY=zzz",
            "-H",
            "Authorization: Bearer t0k",
            "https://user:pw@host/x?access_token=q&page=2",
            "ghp_0123456789abcdefghij",
            "--port",
            "8080",
            "MODE=fast",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            redact(&cmd),
            [
                "node",
                "server.js",
                "--api-key",
                "***",
                "--token=***",
                "API_KEY=***",
                "-H",
                "Authorization: ***",
                "https://***@host/x?access_token=***&page=2",
                "***",
                "--port",
                "8080",
                "MODE=fast",
            ]
        );
        let key = compute_key(
            None,
            &["srv".into(), "--password".into(), "hunter2".into()],
            &[],
            false,
        );
        assert!(key.starts_with("srv-"), "{key}");
    }
}
