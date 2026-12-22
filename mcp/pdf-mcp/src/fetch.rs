//! `readPdfRange` and the remote-PDF cache of server-pdf. Remote fetching is
//! done by `net::http_get`.

use crate::json::js_num;
use crate::util::*;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MAX_CHUNK_BYTES: f64 = 512.0 * 1024.0;
pub const CACHE_INACTIVITY: Duration = Duration::from_millis(10_000);
pub const CACHE_MAX_LIFETIME: Duration = Duration::from_millis(60_000);
pub const CACHE_MAX_PDF_SIZE: usize = 50 * 1024 * 1024;
pub const CACHE_MAX_TOTAL: usize = 256 * 1024 * 1024;

pub use crate::net::http_get;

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
        let vals: Vec<&str> = self
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect();
        if vals.is_empty() {
            None
        } else {
            Some(vals.join(", "))
        }
    }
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
    c.retain(|e| {
        now.duration_since(e.last) < CACHE_INACTIVITY
            && now.duration_since(e.created) < CACHE_MAX_LIFETIME
    });
    c.iter()
        .map(|e| (e.last + CACHE_INACTIVITY).min(e.created + CACHE_MAX_LIFETIME))
        .min()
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
    c.push(Entry {
        url: url.to_string(),
        data,
        last: now,
        created: now,
    });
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

/// Open the real file behind `resolved` if it is inside what may be read.
fn open_allowed(resolved: &str, shown: &str, syscall: &str) -> Result<std::fs::File, String> {
    let target = crate::paths::read_target(&crate::server::st(), resolved)
        .ok_or_else(|| format!("Local file not in allowed list: {}", resolved))?;
    crate::paths::open_real(&target).map_err(|e| node_err(&e, syscall, Some(shown)))
}

/// A local file for an image annotation.
pub fn read_local_image(resolved: &str) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    open_allowed(resolved, resolved, "open")?
        .take(CACHE_MAX_PDF_SIZE as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| node_err(&e, "read", None))?;
    if data.len() > CACHE_MAX_PDF_SIZE {
        return Err(format!(
            "Image too large: {} exceeds {} byte limit",
            resolved, CACHE_MAX_PDF_SIZE
        ));
    }
    Ok(data)
}

/// `readPdfRange(url, offset, byteCount)` -> (data, totalBytes).
pub fn read_pdf_range(url: &str, offset: f64, byte_count: f64) -> Result<(Vec<u8>, f64), String> {
    let normalized = normalize_if_arxiv(url);
    let clamped = byte_count.min(MAX_CHUNK_BYTES);
    if is_file_url(&normalized) || is_local_path(&normalized) {
        let file_path = if is_file_url(&normalized) {
            file_url_to_path(&normalized)?
        } else {
            decode_uri_component(&normalized)?
        };
        let f = open_allowed(&path_resolve(&file_path), &file_path, "stat")?;
        let md = f
            .metadata()
            .map_err(|e| node_err(&e, "stat", Some(&file_path)))?;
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
    let range = format!(
        "bytes={}-{}",
        js_num(offset),
        js_num(offset + clamped - 1.0)
    );
    let mut resp = http_get(&normalized, Some(range))?;
    if !resp.ok() && resp.status != 206 {
        resp = http_get(&normalized, None)?;
        if !resp.ok() {
            return Err(format!(
                "Failed to fetch PDF: {} {}",
                resp.status, resp.status_text
            ));
        }
    }
    if resp.status == 200 {
        if let Some(cl) = resp.header("content-length") {
            let digits: String = cl
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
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
                !a.is_empty()
                    && a.chars().all(|c| c.is_ascii_digit())
                    && !b.is_empty()
                    && b.chars().all(|c| c.is_ascii_digit())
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
        // a server may split a range, but not dribble it out a byte at a time
        let mut replies = 0;
        while out.len() < len {
            replies += 1;
            if replies > 8 {
                return Err(format!("short ranges at {} for {}", off, self.url));
            }
            let want = (len - out.len()).min(MAX_CHUNK_BYTES as usize);
            let (data, _) =
                read_pdf_range(&self.url, (off + out.len() as u64) as f64, want as f64)?;
            if data.is_empty() {
                return Err(format!(
                    "empty range at {} for {}",
                    off + out.len() as u64,
                    self.url
                ));
            }
            let take = data.len().min(len - out.len());
            out.extend_from_slice(&data[..take]);
        }
        Ok(out)
    }
}
