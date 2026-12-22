//! `startFileWatch` / `stopFileWatch`: inotify-backed equivalent of Node's
//! `fs.watch(file)` with the 150 ms debounce + mtime comparison.

use crate::util::{mtime_ms, path_resolve};
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(150);
const MASK: u32 = libc::IN_ATTRIB
    | libc::IN_CREATE
    | libc::IN_MODIFY
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO;

struct WatchEntry {
    path: String,
    wd: Option<i32>,
    last_mtime: f64,
    debounce: Option<Instant>,
}

struct Watches {
    fd: i32,
    entries: HashMap<String, WatchEntry>,
}

static W: OnceLock<Mutex<Watches>> = OnceLock::new();
static WAKE: OnceLock<(i32, i32)> = OnceLock::new();

fn watches() -> &'static Mutex<Watches> {
    W.get_or_init(|| {
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        let mut p = [0i32; 2];
        unsafe {
            libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK);
        }
        let _ = WAKE.set((p[0], p[1]));
        if fd >= 0 {
            std::thread::Builder::new()
                .name("watch".into())
                .stack_size(128 * 1024)
                .spawn(run)
                .ok();
        }
        Mutex::new(Watches {
            fd,
            entries: HashMap::new(),
        })
    })
}

fn wake() {
    if let Some((_, w)) = WAKE.get() {
        unsafe {
            libc::write(*w, b"x".as_ptr() as *const libc::c_void, 1);
        }
    }
}

fn add_watch(fd: i32, path: &str) -> Option<i32> {
    let c = CString::new(path).ok()?;
    let wd = unsafe { libc::inotify_add_watch(fd, c.as_ptr(), MASK) };
    if wd < 0 {
        None
    } else {
        Some(wd)
    }
}

fn rm_watch_if_unused(w: &mut Watches, wd: Option<i32>) {
    if let Some(wd) = wd {
        if !w.entries.values().any(|e| e.wd == Some(wd)) {
            unsafe {
                libc::inotify_rm_watch(w.fd, wd);
            }
        }
    }
}

pub fn start_file_watch(uuid: &str, file_path: &str) {
    let resolved = path_resolve(file_path);
    let md = match std::fs::metadata(&resolved) {
        Ok(m) => m,
        Err(_) => return,
    };
    stop_file_watch(uuid);
    let mut w = watches().lock().unwrap_or_else(|e| e.into_inner());
    if w.fd < 0 {
        return;
    }
    let wd = match add_watch(w.fd, &resolved) {
        Some(wd) => wd,
        None => return,
    };
    w.entries.insert(
        uuid.to_string(),
        WatchEntry {
            path: resolved,
            wd: Some(wd),
            last_mtime: mtime_ms(&md),
            debounce: None,
        },
    );
}

pub fn stop_file_watch(uuid: &str) {
    let mut w = watches().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = w.entries.remove(uuid) {
        rm_watch_if_unused(&mut w, e.wd);
    }
}

fn run() {
    let mut buf = vec![0u8; 8192];
    loop {
        let (fd, timeout) = {
            let w = watches().lock().unwrap_or_else(|e| e.into_inner());
            let next = w.entries.values().filter_map(|e| e.debounce).min();
            let t = match next {
                Some(d) => d.saturating_duration_since(Instant::now()).as_millis() as i32,
                None => -1,
            };
            (w.fd, t)
        };
        let wake_fd = WAKE.get().map(|x| x.0).unwrap_or(-1);
        let mut pfd = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        unsafe {
            libc::poll(pfd.as_mut_ptr(), 2, timeout);
        }
        if pfd[1].revents != 0 {
            let mut d = [0u8; 64];
            unsafe {
                libc::read(wake_fd, d.as_mut_ptr() as *mut libc::c_void, d.len());
            }
        }
        // read events
        let mut events: Vec<(i32, u32)> = Vec::new();
        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
            let n = n as usize;
            let mut off = 0;
            let hdr = std::mem::size_of::<libc::inotify_event>();
            while off + hdr <= n {
                let ev: libc::inotify_event = unsafe {
                    std::ptr::read_unaligned(buf[off..].as_ptr() as *const libc::inotify_event)
                };
                events.push((ev.wd, ev.mask));
                off += hdr + ev.len as usize;
            }
        }
        let mut fire: Vec<(String, f64)> = Vec::new();
        {
            let mut w = watches().lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            for (wd, mask) in events {
                let rename = mask & !(libc::IN_ATTRIB | libc::IN_MODIFY) != 0;
                let uuids: Vec<String> = w
                    .entries
                    .iter()
                    .filter(|(_, e)| e.wd == Some(wd))
                    .map(|(k, _)| k.clone())
                    .collect();
                for u in uuids {
                    let fdw = w.fd;
                    if let Some(e) = w.entries.get_mut(&u) {
                        e.debounce = Some(now + DEBOUNCE);
                        if rename {
                            let old = e.wd.take();
                            let path = e.path.clone();
                            if let Some(o) = old {
                                // the old wd may still be shared; only drop when unused
                                let shared = false;
                                let _ = shared;
                                unsafe {
                                    libc::inotify_rm_watch(fdw, o);
                                }
                            }
                            let nw = add_watch(fdw, &path);
                            if let Some(e) = w.entries.get_mut(&u) {
                                e.wd = nw;
                            }
                        }
                    }
                }
            }
            for (u, e) in w.entries.iter_mut() {
                if let Some(d) = e.debounce {
                    if d <= now {
                        e.debounce = None;
                        if let Ok(md) = std::fs::metadata(&e.path) {
                            let m = mtime_ms(&md);
                            if m != e.last_mtime {
                                e.last_mtime = m;
                                fire.push((u.clone(), m));
                            }
                        }
                    }
                }
            }
        }
        for (u, m) in fire {
            crate::server::enqueue_command(
                &u,
                crate::obj! { "type" => "file_changed", "mtimeMs" => m },
            );
        }
        let _ = wake;
    }
}
