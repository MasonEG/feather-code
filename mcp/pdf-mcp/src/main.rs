//! pdf-mcp: native port of @modelcontextprotocol/server-pdf 2.2.0 (stdio).
// tuples mirroring pdf.js structures; naming each one would not make them clearer
#![allow(clippy::type_complexity)]

mod fetch;
mod forms;
#[macro_use]
mod json;
mod net;
mod paths;
mod pdf;
mod server;
mod util;
mod validate;
mod watch;

use std::io::BufRead;
use std::sync::atomic::Ordering;
use util::*;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut urls: Vec<String> = Vec::new();
    let mut stdio = false;
    let mut debug = false;
    let mut split = false;
    let mut uploads_root = false;
    for arg in &args {
        match arg.as_str() {
            "--stdio" => stdio = true,
            "--use-client-roots" | "--enable-interact" => {}
            "--debug" => debug = true,
            "--split-app-tools" => split = true,
            "--writeable-uploads-root" => uploads_root = true,
            a if !a.starts_with('-') => {
                let u = if !a.starts_with("http://")
                    && !a.starts_with("https://")
                    && !a.starts_with("file://")
                {
                    path_to_file_url(a)
                } else if is_arxiv_url(a) {
                    normalize_arxiv_url(a)
                } else {
                    a.to_string()
                };
                urls.push(u);
            }
            _ => {}
        }
    }
    if urls.is_empty() {
        urls.push(validate::DEFAULT_PDF.to_string());
    }
    server::DEBUG.store(debug, Ordering::Relaxed);
    server::SPLIT.store(split, Ordering::Relaxed);
    {
        let mut s = server::st();
        s.allow_uploads_root = uploads_root;
        for u in &urls {
            if !is_file_url(u) {
                continue;
            }
            let p = match file_url_to_path(u) {
                Ok(p) => path_resolve(&p),
                Err(e) => {
                    eprintln!("URIError: {}", e);
                    std::process::exit(1);
                }
            };
            match std::fs::metadata(&p) {
                Ok(md) if md.is_file() => {
                    if !s.allowed_files.contains(&p) {
                        s.allowed_files.push(p.clone());
                    }
                    if !s.cli_files.contains(&p) {
                        s.cli_files.push(p.clone());
                    }
                    eprintln!("[pdf-server] Registered local file: {}", p);
                }
                Ok(md) if md.is_dir() => {
                    if !s.allowed_dirs.contains(&p) {
                        s.allowed_dirs.push(p.clone());
                    }
                    eprintln!("[pdf-server] Registered local directory: {}", p);
                }
                Ok(_) => {}
                Err(_) => eprintln!("[pdf-server] Warning: File not found: {}", p),
            }
        }
    }
    eprintln!("[pdf-server] Ready ({} URL(s) configured)", urls.len());
    if !stdio {
        eprintln!("[pdf-mcp] Only the stdio transport is implemented in this port; pass --stdio.");
        std::process::exit(2);
    }
    let _ = std::thread::Builder::new()
        .name("timer".into())
        .stack_size(128 * 1024)
        .spawn(server::timer_thread);

    let stdin = std::io::stdin();
    let mut lock = stdin.lock();
    let mut buf: Vec<u8> = Vec::new();
    loop {
        buf.clear();
        match lock.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end_matches(['\n', '\r']);
                if !line.trim().is_empty() {
                    server::handle_line(line);
                }
                if buf.capacity() > 1 << 20 {
                    buf = Vec::new();
                }
            }
            Err(_) => break,
        }
    }
    // stdin closed: the transport is closed (no more output); in-flight
    // handlers keep the process alive like pending Node timers do.
    server::CLOSED.store(true, Ordering::SeqCst);
    server::CV.notify_all();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while server::ACTIVE.load(Ordering::SeqCst) > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
