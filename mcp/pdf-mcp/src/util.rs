//! Node.js semantics helpers: path.resolve/relative, encodeURIComponent,
//! decodeURIComponent, WHATWG-ish URL parsing, Node error messages, base64.

use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

pub fn random_bytes(buf: &mut [u8]) {
    let mut filled = 0;
    while filled < buf.len() {
        let r = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr() as *mut libc::c_void,
                buf.len() - filled,
                0,
            )
        };
        if r <= 0 {
            // Extremely unlikely; fall back to time-based mixing.
            let mut x = now_ms() as u64 ^ (std::process::id() as u64) << 32;
            for b in &mut buf[filled..] {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            return;
        }
        filled += r as usize;
    }
}

pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    random_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{:02x}", x)).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// `Math.random().toString(36).slice(2, 8)`
pub fn random_base36_6() -> String {
    let mut b = [0u8; 6];
    random_bytes(&mut b);
    b.iter()
        .map(|x| char::from_digit((*x as u32) % 36, 36).unwrap_or('0'))
        .collect()
}

// ---------------------------------------------------------------- URI coding

pub fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// `decodeURIComponent`; `Err` corresponds to JS `URIError: URI malformed`.
pub fn decode_uri_component(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    if !b.contains(&b'%') {
        return Ok(s.to_string());
    }
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let hex = |c: u8| -> Option<u8> { (c as char).to_digit(16).map(|d| d as u8) };
    let mut i = 0;
    let malformed = || "URI malformed".to_string();
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let byte_at = |j: usize| -> Option<u8> {
            if b.get(j) == Some(&b'%') {
                Some((hex(*b.get(j + 1)?)? << 4) | hex(*b.get(j + 2)?)?)
            } else {
                None
            }
        };
        let first = byte_at(i).ok_or_else(malformed)?;
        if first < 0x80 {
            out.push(first);
            i += 3;
            continue;
        }
        let n = if first & 0xE0 == 0xC0 {
            2
        } else if first & 0xF0 == 0xE0 {
            3
        } else if first & 0xF8 == 0xF0 {
            4
        } else {
            return Err(malformed());
        };
        let mut seq = vec![first];
        let mut j = i + 3;
        for _ in 1..n {
            let c = byte_at(j).ok_or_else(malformed)?;
            if c & 0xC0 != 0x80 {
                return Err(malformed());
            }
            seq.push(c);
            j += 3;
        }
        match std::str::from_utf8(&seq) {
            Ok(st) => out.extend_from_slice(st.as_bytes()),
            Err(_) => return Err(malformed()),
        }
        i = j;
    }
    String::from_utf8(out).map_err(|_| malformed())
}

// ---------------------------------------------------------------- paths

fn cwd() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "/".into())
}

fn normalize_abs(p: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Node `path.resolve(p)` (POSIX).
pub fn path_resolve(p: &str) -> String {
    if p.starts_with('/') {
        normalize_abs(p)
    } else {
        normalize_abs(&format!("{}/{}", cwd(), p))
    }
}

pub fn basename(p: &str) -> String {
    let t = p.trim_end_matches('/');
    t.rsplit('/').next().unwrap_or("").to_string()
}

pub fn path_join(dir: &str, name: &str) -> String {
    normalize_join(&format!("{}/{}", dir, name))
}

fn normalize_join(p: &str) -> String {
    if p.starts_with('/') {
        normalize_abs(p)
    } else {
        // relative join: keep relative (rare: dirs are always absolute here)
        let n = normalize_abs(&format!("/{}", p));
        n[1..].to_string()
    }
}

pub fn exists(p: &str) -> bool {
    std::fs::metadata(p).is_ok()
}

pub fn access_w_ok(p: &str) -> bool {
    match std::ffi::CString::new(p) {
        Ok(c) => unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 },
        Err(_) => false,
    }
}

/// `stat.mtimeMs` as Node computes it.
pub fn mtime_ms(md: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt;
    md.mtime() as f64 * 1000.0 + md.mtime_nsec() as f64 / 1e6
}

// ---------------------------------------------------------------- URLs

pub fn is_file_url(u: &str) -> bool {
    u.starts_with("file://") || u.starts_with("computer://")
}

pub fn is_local_path(u: &str) -> bool {
    let b = u.as_bytes();
    u.starts_with('/')
        || u.starts_with('~')
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'/' || b[2] == b'\\'))
}

pub fn file_url_to_path(u: &str) -> Result<String, String> {
    let rest = if let Some(r) = u.strip_prefix("file://") {
        r
    } else if let Some(r) = u.strip_prefix("computer://") {
        r
    } else {
        u
    };
    decode_uri_component(rest)
}

pub fn path_to_file_url(p: &str) -> String {
    let abs = path_resolve(p);
    format!("file://{}", encode_uri_component(&abs).replace("%2F", "/"))
}

pub struct ParsedUrl {
    pub protocol: String,
    pub hostname: String,
}

/// Approximation of the WHATWG URL parser (`new URL(s)` without base): enough
/// to decide validity, protocol and hostname the way Node does for the inputs
/// this server sees.
pub fn parse_url(input: &str) -> Option<ParsedUrl> {
    let trimmed = input.trim_matches(|c: char| (c as u32) <= 0x20);
    let s: String = trimmed
        .chars()
        .filter(|&c| c != '\t' && c != '\n' && c != '\r')
        .collect();
    let colon = s.find(':')?;
    let scheme = &s[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let rest = &s[colon + 1..];
    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    if scheme == "file" {
        let r = rest.trim_start_matches(['/', '\\']);
        let host = if rest.starts_with("//") || rest.starts_with("\\\\") {
            r.split(['/', '\\', '?', '#']).next().unwrap_or("")
        } else {
            ""
        };
        return Some(ParsedUrl {
            protocol: "file:".into(),
            hostname: host.to_ascii_lowercase(),
        });
    }
    if special {
        let r = rest.trim_start_matches(['/', '\\']);
        let end = r.find(['/', '\\', '?', '#']).unwrap_or(r.len());
        let mut auth = &r[..end];
        if let Some(at) = auth.rfind('@') {
            auth = &auth[at + 1..];
        }
        let (host, port) = if auth.starts_with('[') {
            let close = auth.find(']')?;
            let h = &auth[..=close];
            let inner = &h[1..h.len() - 1];
            if inner.is_empty()
                || !inner
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
            {
                return None;
            }
            let after = &auth[close + 1..];
            let port = if after.is_empty() {
                None
            } else {
                Some(after.strip_prefix(':')?)
            };
            (h.to_ascii_lowercase(), port)
        } else {
            match auth.rfind(':') {
                Some(i) => (auth[..i].to_string(), Some(&auth[i + 1..])),
                None => (auth.to_string(), None),
            }
        };
        if let Some(p) = port {
            if !p.is_empty()
                && (!p.chars().all(|c| c.is_ascii_digit())
                    || p.parse::<u64>().map(|n| n > 65535).unwrap_or(true))
            {
                return None;
            }
        }
        if host.is_empty() {
            return None;
        }
        let host = if host.starts_with('[') {
            host
        } else {
            let decoded = percent_decode_lossy(&host);
            for c in decoded.chars() {
                let cu = c as u32;
                if cu <= 0x20
                    || cu == 0x7f
                    || matches!(
                        c,
                        '#' | '%'
                            | '/'
                            | ':'
                            | '<'
                            | '>'
                            | '?'
                            | '@'
                            | '['
                            | '\\'
                            | ']'
                            | '^'
                            | '|'
                    )
                {
                    return None;
                }
            }
            decoded.to_lowercase()
        };
        return Some(ParsedUrl {
            protocol: format!("{}:", scheme),
            hostname: host,
        });
    }
    // Non-special scheme: opaque or authority-based.
    let hostname = if let Some(r) = rest.strip_prefix("//") {
        let end = r.find(['/', '?', '#']).unwrap_or(r.len());
        let mut auth = &r[..end];
        if let Some(at) = auth.rfind('@') {
            auth = &auth[at + 1..];
        }
        match auth.rfind(':') {
            Some(i) if !auth.starts_with('[') => auth[..i].to_string(),
            _ => auth.to_string(),
        }
    } else {
        String::new()
    };
    Some(ParsedUrl {
        protocol: format!("{}:", scheme),
        hostname,
    })
}

fn percent_decode_lossy(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (
                (b[i + 1] as char).to_digit(16),
                (b[i + 2] as char).to_digit(16),
            ) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn is_arxiv_url(u: &str) -> bool {
    match parse_url(u) {
        Some(p) => p.hostname == "arxiv.org" || p.hostname == "www.arxiv.org",
        None => false,
    }
}

pub fn normalize_arxiv_url(u: &str) -> String {
    let s = u.replacen("/abs/", "/pdf/", 1);
    match s.strip_suffix(".pdf") {
        Some(t) => t.to_string(),
        None => s,
    }
}

pub fn normalize_if_arxiv(u: &str) -> String {
    if is_arxiv_url(u) {
        normalize_arxiv_url(u)
    } else {
        u.to_string()
    }
}

// ---------------------------------------------------------------- errors

pub fn errno_name_desc(code: i32) -> (&'static str, &'static str) {
    match code {
        libc::ENOENT => ("ENOENT", "no such file or directory"),
        libc::EACCES => ("EACCES", "permission denied"),
        libc::EISDIR => ("EISDIR", "illegal operation on a directory"),
        libc::ENOTDIR => ("ENOTDIR", "not a directory"),
        libc::EPERM => ("EPERM", "operation not permitted"),
        libc::EROFS => ("EROFS", "read-only file system"),
        libc::ENOSPC => ("ENOSPC", "no space left on device"),
        libc::ELOOP => ("ELOOP", "too many symbolic links encountered"),
        libc::ENAMETOOLONG => ("ENAMETOOLONG", "name too long"),
        libc::EEXIST => ("EEXIST", "file already exists"),
        libc::EBUSY => ("EBUSY", "resource busy or locked"),
        libc::ETXTBSY => ("ETXTBSY", "text file is busy"),
        libc::EINVAL => ("EINVAL", "invalid argument"),
        libc::EIO => ("EIO", "i/o error"),
        libc::EMFILE => ("EMFILE", "too many open files"),
        libc::EDQUOT => ("EDQUOT", "disk quota exceeded"),
        libc::EFBIG => ("EFBIG", "file too large"),
        _ => ("UNKNOWN", "unknown error"),
    }
}

/// Node-style system error message: `ENOENT: no such file or directory, open '/x'`.
pub fn node_err(e: &io::Error, syscall: &str, path: Option<&str>) -> String {
    let (name, desc) = errno_name_desc(e.raw_os_error().unwrap_or(0));
    match path {
        Some(p) => format!("{}: {}, {} '{}'", name, desc, syscall, p),
        None => format!("{}: {}, {}", name, desc, syscall),
    }
}

// ---------------------------------------------------------------- base64

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = match chunk.len() {
            3 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8 | chunk[2] as u32,
            2 => (chunk[0] as u32) << 16 | (chunk[1] as u32) << 8,
            _ => (chunk[0] as u32) << 16,
        };
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Lenient decoder like Node's `Buffer.from(s, "base64")`: accepts the url-safe
/// alphabet too, skips characters outside the alphabet, stops at `=`.
pub fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for &c in s.as_bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}
