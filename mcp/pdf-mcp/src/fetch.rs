//! `readPdfRange` and the remote-PDF cache of server-pdf. Remote fetching is
//! done by spawning `curl` (HTTP/1.1, redirects followed, like Node's fetch).

use crate::json::js_num;
use crate::util::*;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MAX_CHUNK_BYTES: f64 = 512.0 * 1024.0;
pub const CACHE_INACTIVITY: Duration = Duration::from_millis(10_000);
pub const CACHE_MAX_LIFETIME: Duration = Duration::from_millis(60_000);
pub const CACHE_MAX_PDF_SIZE: usize = 50 * 1024 * 1024;
pub const CACHE_MAX_TOTAL: usize = 256 * 1024 * 1024;

pub struct HttpResp {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResp {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    pub fn header(&self, name: &str) -> Option<String> {
        let vals: Vec<&str> =
            self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(", "))
        }
    }
}

static HDR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// GET `url` (optionally with a Range header). Errors mirror Node's
/// `TypeError: fetch failed`.
pub fn http_get(url: &str, range: Option<String>) -> Result<HttpResp, String> {
    let seq = HDR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let hdr_path = std::env::temp_dir().join(format!("pdf-mcp-{}-{}.hdr", std::process::id(), seq));
    let mut cmd = Command::new("curl");
    cmd.arg("-sS")
        .arg("-L")
        .arg("--max-redirs")
        .arg("20")
        .arg("--proto")
        .arg("=http,https")
        .arg("--proto-redir")
        .arg("=http,https")
        .arg("--http1.1")
        .arg("--compressed")
        .arg("-A")
        .arg("node")
        .arg("-H")
        .arg("Accept: */*")
        .arg("-H")
        .arg("Accept-Language: *")
        .arg("-H")
        .arg("Sec-Fetch-Mode: cors")
        .arg("-D")
        .arg(&hdr_path)
        .arg("-o")
        .arg("-");
    if let Some(r) = range {
        cmd.arg("-H").arg(format!("Range: {}", r));
    }
    cmd.arg("--").arg(url);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| "fetch failed".to_string())?;
    let mut body = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_end(&mut body);
    }
    let status = child.wait().map_err(|_| "fetch failed".to_string())?;
    let hdr = std::fs::read(&hdr_path).unwrap_or_default();
    let _ = std::fs::remove_file(&hdr_path);
    if !status.success() {
        return Err("fetch failed".into());
    }
    let text = String::from_utf8_lossy(&hdr);
    // last header block
    let mut last: Option<&str> = None;
    for block in text.split("\r\n\r\n") {
        let b = block.trim_start_matches("\r\n");
        if b.starts_with("HTTP/") {
            last = Some(b);
        }
    }
    let block = last.ok_or_else(|| "fetch failed".to_string())?;
    let mut lines = block.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.splitn(3, ' ');
    let _ver = parts.next();
    let code: u16 = parts.next().and_then(|c| c.parse().ok()).ok_or_else(|| "fetch failed".to_string())?;
    let reason = parts.next().unwrap_or("").to_string();
    let headers = lines
        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string())))
        .collect();
    Ok(HttpResp { status: code, status_text: reason, headers, body })
}

struct Entry {
    url: String,
    data: Arc<Vec<u8>>,
    last: Instant,
    created: Instant,
}

static CACHE: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn total(c: &[Entry]) -> usize {
    c.iter().map(|e| e.data.len()).sum()
}

pub fn expire_cache() -> Option<Instant> {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    c.retain(|e| now.duration_since(e.last) < CACHE_INACTIVITY && now.duration_since(e.created) < CACHE_MAX_LIFETIME);
    c.iter().map(|e| (e.last + CACHE_INACTIVITY).min(e.created + CACHE_MAX_LIFETIME)).min()
}

fn cache_get(url: &str) -> Option<Arc<Vec<u8>>> {
    expire_cache();
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let i = c.iter().position(|e| e.url == url)?;
    let mut e = c.remove(i);
    e.last = Instant::now();
    let d = e.data.clone();
    c.push(e);
    Some(d)
}

fn cache_set(url: &str, data: Arc<Vec<u8>>) {
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    c.retain(|e| e.url != url);
    while !c.is_empty() && total(&c) + data.len() > CACHE_MAX_TOTAL {
        c.remove(0);
    }
    let now = Instant::now();
    c.push(Entry { url: url.to_string(), data, last: now, created: now });
    crate::server::wake_timer();
}

fn slice_to_chunk(full: &[u8], offset: f64, count: f64) -> (Vec<u8>, f64) {
    let total = full.len() as f64;
    let start = offset.min(total);
    let end = (start + count).min(total);
    let s = start.max(0.0) as usize;
    let e = (end.max(0.0) as usize).max(s);
    (full[s..e].to_vec(), total)
}

/// `readPdfRange(url, offset, byteCount)` -> (data, totalBytes).
pub fn read_pdf_range(url: &str, offset: f64, byte_count: f64) -> Result<(Vec<u8>, f64), String> {
    let normalized = normalize_if_arxiv(url);
    let clamped = byte_count.min(MAX_CHUNK_BYTES);
    if is_file_url(&normalized) || is_local_path(&normalized) {
        let file_path =
            if is_file_url(&normalized) { file_url_to_path(&normalized)? } else { decode_uri_component(&normalized)? };
        let md = std::fs::metadata(&file_path).map_err(|e| node_err(&e, "stat", Some(&file_path)))?;
        let total = md.len() as f64;
        let start = offset.min(total);
        let end = (start + clamped).min(total);
        if start >= total {
            return Ok((Vec::new(), total));
        }
        if start.fract() != 0.0 {
            // Node's fs.read() rejects non-integer positions.
            return Err(format!(
                "The value of \"position\" is out of range. It must be an integer. Received {}",
                js_num(start)
            ));
        }
        let len = (end - start).max(0.0) as usize;
        let f = std::fs::File::open(&file_path).map_err(|e| node_err(&e, "open", Some(&file_path)))?;
        let mut buf = vec![0u8; len];
        let mut got = 0;
        // Node issues a single read(); regular files return everything.
        while got < len {
            match f.read_at(&mut buf[got..], start as u64 + got as u64) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(node_err(&e, "read", None)),
            }
        }
        return Ok((buf, total));
    }
    if let Some(c) = cache_get(&normalized) {
        return Ok(slice_to_chunk(&c, offset, clamped));
    }
    let range = format!("bytes={}-{}", js_num(offset), js_num(offset + clamped - 1.0));
    let mut resp = http_get(&normalized, Some(range))?;
    if !resp.ok() && resp.status != 206 {
        resp = http_get(&normalized, None)?;
        if !resp.ok() {
            return Err(format!("Failed to fetch PDF: {} {}", resp.status, resp.status_text));
        }
    }
    if resp.status == 200 {
        if let Some(cl) = resp.header("content-length") {
            let digits: String = cl.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(declared) = digits.parse::<u64>() {
                if declared > CACHE_MAX_PDF_SIZE as u64 {
                    return Err(format!(
                        "PDF too large to cache: {} bytes exceeds {} byte limit",
                        declared, CACHE_MAX_PDF_SIZE
                    ));
                }
            }
        }
        let full = resp.body;
        if full.len() > CACHE_MAX_PDF_SIZE {
            return Err(format!(
                "PDF too large to cache: {} bytes exceeds {} byte limit",
                full.len(),
                CACHE_MAX_PDF_SIZE
            ));
        }
        let full = Arc::new(full);
        cache_set(&normalized, full.clone());
        return Ok(slice_to_chunk(&full, offset, clamped));
    }
    let mut total = 0.0;
    if let Some(cr) = resp.header("content-range") {
        // /bytes \d+-\d+\/(\d+)/
        if let Some(i) = cr.find("bytes ") {
            let rest = &cr[i + 6..];
            let mut it = rest.splitn(2, '/');
            let range = it.next().unwrap_or("");
            let tot = it.next().unwrap_or("");
            let ok_range = range.split_once('-').map(|(a, b)| {
                !a.is_empty() && a.chars().all(|c| c.is_ascii_digit()) && !b.is_empty() && b.chars().all(|c| c.is_ascii_digit())
            });
            let digits: String = tot.chars().take_while(|c| c.is_ascii_digit()).collect();
            if ok_range == Some(true) && !digits.is_empty() {
                total = digits.parse::<f64>().unwrap_or(0.0);
            }
        }
    }
    Ok((resp.body, total))
}

/// Range reader over `read_pdf_range` used for the pdf.js-style probe
/// (mirrors `PdfCacheRangeTransport`).
pub struct RangeSource {
    pub url: String,
    pub total: u64,
}

impl crate::pdf::ReadAt for RangeSource {
    fn size(&self) -> u64 {
        self.total
    }
    fn read(&mut self, off: u64, len: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let want = (len - out.len()).min(MAX_CHUNK_BYTES as usize);
            let (data, _) = read_pdf_range(&self.url, (off + out.len() as u64) as f64, want as f64)?;
            if data.is_empty() {
                return Err(format!("empty range at {} for {}", off + out.len() as u64, self.url));
            }
            let take = data.len().min(len - out.len());
            out.extend_from_slice(&data[..take]);
        }
        Ok(out)
    }
}
