//! Linux and macOS. Where Linux reads /proc, macOS asks `kill` and `ps`.

use std::fs::{Metadata, Permissions};
use std::path::Path;
use std::process::Command;

pub use std::os::unix::ffi::OsStrExt;
pub use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
pub use std::os::unix::net::{UnixListener, UnixStream};

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    #[link_name = "geteuid"]
    fn c_geteuid() -> u32;
    #[link_name = "access"]
    fn c_access(path: *const std::ffi::c_char, mode: i32) -> i32;
}

pub fn geteuid() -> u32 {
    unsafe { c_geteuid() }
}

/// Signals every process in the group that `leader` leads. Does nothing for ids that `kill` would read as "everyone".
pub fn signal_group(leader: u32, sig: i32) {
    if let Some(pid) = i32::try_from(leader).ok().filter(|p| *p > 1) {
        unsafe { kill(-pid, sig) };
    }
}

pub fn signal_process(pid: u32, sig: i32) {
    if let Some(pid) = i32::try_from(pid).ok().filter(|p| *p > 1) {
        unsafe { kill(pid, sig) };
    }
}

fn exists(target: i32) -> bool {
    // Signal 0 only checks; a permission error still means it is there.
    let found = unsafe { kill(target, 0) } == 0;
    found || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

pub fn group_exists(leader: u32) -> bool {
    i32::try_from(leader).is_ok_and(|p| p > 1 && exists(-p))
}

pub fn process_exists(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|p| p > 0 && exists(p))
}

/// Something that differs between two processes that had the same id, one after the other. None if it is not running.
#[cfg(target_os = "linux")]
pub fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may contain spaces, so count fields after its closing parenthesis.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

#[cfg(not(target_os = "linux"))]
pub fn process_start(pid: u32) -> Option<u64> {
    let out = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    let started = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!started.is_empty()).then(|| crate::backends::fnv(started.as_bytes()))
}

/// Whether files can be made and removed in `dir`.
pub fn can_write_dir(dir: &Path) -> Result<bool, String> {
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: a valid C string; 3 is W_OK | X_OK.
    Ok(unsafe { c_access(c.as_ptr(), 3) } == 0)
}

pub fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(mode))
}

pub fn set_file_mode(file: &std::fs::File, mode: u32) -> std::io::Result<()> {
    file.set_permissions(Permissions::from_mode(mode))
}

pub fn symlink(to: &std::ffi::OsStr, at: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(to, at)
}

pub fn own_group(cmd: &mut Command) {
    std::os::unix::process::CommandExt::process_group(cmd, 0);
}

/// The group exists from the start here, and goes with its last process.
pub fn adopt_group(_: &std::process::Child) {}
pub fn release_group(_leader: u32) {}

/// A path relative to a repository, as git writes it.
pub fn git_bytes(rel: &Path) -> std::borrow::Cow<'_, [u8]> {
    rel.as_os_str().as_bytes().into()
}

pub type FileStamp = (u64, u64, u64, i64, i64, i64, i64);

/// Changes whenever the file's contents may have, together with the time of the last change in seconds.
pub fn file_stamp(m: &Metadata) -> Option<(FileStamp, i64)> {
    let stamp = (
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    );
    Some((stamp, m.ctime()))
}
