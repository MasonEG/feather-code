//! Finds what an agent started, wherever it went. A process that calls setsid, or is started detached, leaves the
//! agent's process group and, once its parent exits, its process tree. It keeps the environment it was given, so every
//! agent process gets a mark of its own there. /proc is read when an agent exits or is stopped, never while it runs.
//!
//! Signals go through a pidfd, opened first and then checked against the start time seen in the scan. A pidfd stays
//! with its process, so a pid that was reused in between is never hit.

use std::collections::HashSet;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};

/// Not called a key, token or secret: agents drop such variables before running tools.
pub const VAR: &str = "FEATHER_AGENT_RUN";
/// Set by GLib for a program it starts from a desktop entry, as `xdg-open` and `gio open` do.
const LAUNCHED: &str = "GIO_LAUNCHED_DESKTOP_FILE_PID";

/// A mark no other agent process has had, here or in another feather-code.
pub fn new_mark() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos());
    format!(
        "{}-{now}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

pub struct Stray {
    pid: u32,
    start: u64,
    pub pgid: u32,
}

#[derive(Default)]
pub struct Found {
    /// The group has running members besides its leader.
    pub in_group: bool,
    /// Outside the group.
    pub strays: Vec<Stray>,
}

impl Found {
    pub fn any(&self) -> bool {
        self.in_group || !self.strays.is_empty()
    }
}

struct Proc {
    pid: u32,
    ppid: u32,
    pgid: u32,
    start: u64,
}

/// None for a process that is gone or a zombie.
fn stat(pid: u32) -> Option<Proc> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (name) state ppid pgrp …"; the name may itself hold spaces and brackets.
    let mut f = s.rsplit(')').next()?.split_whitespace();
    if matches!(f.next()?, "Z" | "X") {
        return None;
    }
    let (ppid, pgid) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
    Some(Proc {
        pid,
        ppid,
        pgid,
        start: f.nth(16)?.parse().ok()?,
    })
}

fn env_of(pid: u32, var: &str) -> Option<Vec<u8>> {
    let env = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let found = env
        .split(|b| *b == 0)
        .find_map(|e| e.strip_prefix(var.as_bytes())?.strip_prefix(b"="))?;
    Some(found.to_vec())
}

/// A program opened on the desktop (a browser, an editor) belongs to the person, even if an agent opened it: the
/// desktop gave it a launch id or a systemd scope of its own.
fn on_desktop(pid: u32, our_cgroup: &Option<Vec<u8>>) -> bool {
    let launched = env_of(pid, LAUNCHED);
    let cgroup = std::fs::read(format!("/proc/{pid}/cgroup")).ok();
    (launched.is_some() && launched != std::env::var_os(LAUNCHED).map(|v| v.into_encoded_bytes()))
        || (cgroup.is_some() && cgroup != *our_cgroup)
}

/// Everything running that the agent `leader` started. `leader` must not be reaped yet, so that its pid is its own.
pub fn find(leader: u32, mark: &str) -> Found {
    let me = std::process::id();
    let all: Vec<Proc> = std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .filter(|pid| *pid != leader && *pid != me)
        .filter_map(stat)
        .collect();
    let our_cgroup = std::fs::read("/proc/self/cgroup").ok();
    let marked = |p: &Proc| env_of(p.pid, VAR).is_some_and(|v| v == mark.as_bytes());
    let mut known: HashSet<u32> = HashSet::from([leader]);
    let mut skipped: HashSet<u32> = HashSet::new();
    let mut found = Found::default();
    // Parents before children is not a given, so go round until nothing is added. The mark finds nearly all at once;
    // the parent finds those started with an emptied environment, as long as the parent lives.
    let mut first = true;
    loop {
        let before = known.len();
        for p in &all {
            if known.contains(&p.pid) || skipped.contains(&p.pid) {
                continue;
            }
            if p.pgid == leader {
                found.in_group = true;
            } else if known.contains(&p.ppid) || (first && marked(p)) {
                if on_desktop(p.pid, &our_cgroup) {
                    skipped.insert(p.pid);
                    continue;
                }
                found.strays.push(Stray {
                    pid: p.pid,
                    start: p.start,
                    pgid: p.pgid,
                });
            } else {
                continue;
            }
            known.insert(p.pid);
        }
        first = false;
        if known.len() == before {
            return found;
        }
    }
}

extern "C" {
    fn syscall(number: std::ffi::c_long, ...) -> std::ffi::c_long;
}

impl Stray {
    /// Does nothing if the process is gone. Needs Linux 5.3; on anything older strays are left alone.
    pub fn signal(&self, sig: i32) {
        const PIDFD_SEND_SIGNAL: std::ffi::c_long = 424;
        const PIDFD_OPEN: std::ffi::c_long = 434;
        unsafe {
            let fd = syscall(PIDFD_OPEN, self.pid as i32, 0u32);
            if fd < 0 {
                return;
            }
            let fd = OwnedFd::from_raw_fd(fd as i32);
            if stat(self.pid).is_some_and(|p| p.start == self.start) {
                syscall(
                    PIDFD_SEND_SIGNAL,
                    fd.as_raw_fd(),
                    sig,
                    std::ptr::null::<u8>(),
                    0u32,
                );
            }
        }
    }
}
