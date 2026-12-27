//! What differs between Linux, macOS and Windows. The rest of the app is written against Unix; on Windows
//! `windows.rs` offers the same names with the nearest meaning. Linux is the platform the app is made and tested for.

#[cfg(any(windows, target_os = "macos"))]
pub mod desktop;
#[cfg(not(any(windows, target_os = "macos")))]
pub mod portal;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use std::path::{Path, PathBuf};
use std::process::Command;

/// A program that runs without a console window of its own on Windows. Elsewhere just `Command::new`.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new(resolve(program.as_ref()));
        hide_console(&mut cmd);
        cmd
    }
    #[cfg(not(windows))]
    Command::new(program)
}

/// A POSIX shell. On Windows that is the one Git for Windows brings.
pub fn shell() -> Command {
    #[cfg(windows)]
    return command(git_shell());
    #[cfg(not(windows))]
    command("sh")
}

pub trait RealPath {
    /// `canonicalize`, but on Windows without the `\\?\` prefix, which git and many other programs reject.
    fn real_path(&self) -> std::io::Result<PathBuf>;
}

impl RealPath for Path {
    fn real_path(&self) -> std::io::Result<PathBuf> {
        let p = self.canonicalize()?;
        #[cfg(windows)]
        let p = without_verbatim_prefix(p);
        Ok(p)
    }
}

/// Opens a web or mail link, or a folder, in the program the desktop has for it. Of files only pass on
/// images: on macOS and Windows opening a file could run it. `sys::reveal` is safe for any.
pub fn open_command(target: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(target_os = "macos")]
    let mut cmd = command("/usr/bin/open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = command(system32("rundll32.exe"));
        c.arg("url.dll,FileProtocolHandler");
        c
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut cmd = command("xdg-open");
    cmd.arg(target);
    cmd
}

/// `path` if it is a program. On Windows also with the endings programs and npm's launchers have there.
pub fn program_file(path: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    if path.extension().is_none() {
        // Without one it is a script for another system, which npm puts next to the real launcher.
        return ["exe", "cmd", "bat"]
            .iter()
            .map(|e| path.with_extension(e))
            .find(|p| p.is_file());
    }
    path.is_file().then(|| path.to_path_buf())
}

/// The size in pixels of the smallest monitor in use, in the mode it prefers. Known on Linux only.
pub fn smallest_monitor() -> Option<(i32, i32)> {
    #[cfg(target_os = "linux")]
    {
        let read = |dir: &Path, name: &str| std::fs::read_to_string(dir.join(name)).ok();
        std::fs::read_dir("/sys/class/drm")
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|d| read(d, "enabled").is_some_and(|s| s.trim() == "enabled"))
            .filter_map(|d| {
                let modes = read(&d, "modes")?;
                let (w, h) = modes.lines().next()?.split_once('x')?;
                // Interlaced modes end in a letter.
                let h = h.trim_end_matches(|c: char| !c.is_ascii_digit());
                Some((w.parse().ok()?, h.parse().ok()?))
            })
            .min()
    }
    #[cfg(not(target_os = "linux"))]
    None
}
