//! What the app asks of the desktop on macOS and Windows: opening, showing and trashing files, notifications, dark
//! mode and fonts. The Linux versions are in `sys.rs` and `theme.rs`.

use super::command;
#[cfg(windows)]
use super::system32;
use crate::sys::spawn_detached;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// An app started from the Finder gets a PATH without the folders that Homebrew, npm and the agents install to.
#[cfg(target_os = "macos")]
pub fn extend_path() {
    let old = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&old).collect();
    let home = crate::backends::home();
    for d in [
        home.join(".local/bin"),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ] {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    if let Ok(path) = std::env::join_paths(dirs) {
        std::env::set_var("PATH", path);
    }
}

/// Selects a file in the file manager, or opens a folder there. Never opens a file itself: that could run it.
#[cfg(target_os = "macos")]
pub fn reveal(p: &Path) -> Result<(), String> {
    let mut c = command("/usr/bin/open");
    // A folder with an extension may be an application or another bundle.
    if !p.is_dir() || p.extension().is_some() {
        c.arg("-R");
    }
    c.arg(p);
    spawn_detached(c).map_err(|e| format!("open: {e}"))
}

#[cfg(windows)]
pub fn reveal(p: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let explorer = system32("").join("..").join("explorer.exe");
    let mut c = command(explorer);
    let p = p.to_string_lossy().replace('/', "\\");
    // Explorer has its own quoting rules. A Windows path cannot contain a quote.
    c.raw_arg(if Path::new(&p).is_dir() {
        format!("\"{p}\"")
    } else {
        format!("/select,\"{p}\"")
    });
    spawn_detached(c).map_err(|e| format!("explorer: {e}"))
}

#[cfg(target_os = "macos")]
pub fn desktop_notify(title: &str, body: &str) -> Result<(), String> {
    let mut c = command("/usr/bin/osascript");
    // The texts are arguments, never part of the script.
    c.args([
        "-e",
        "on run argv",
        "-e",
        "display notification (item 2 of argv) with title (item 1 of argv)",
        "-e",
        "end run",
        "--",
        title,
        body,
    ]);
    spawn_detached(c).map_err(|e| format!("no notifier: {e}"))
}

#[cfg(windows)]
pub fn desktop_notify(_title: &str, _body: &str) -> Result<(), String> {
    Err("desktop notifications are not supported on Windows yet".into())
}

/// Moves paths to the Trash. Never deletes outright.
#[cfg(target_os = "macos")]
pub fn move_to_trash(paths: &[PathBuf]) -> Result<(), String> {
    let bin = crate::backends::home().join(".Trash");
    for p in paths {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let mut to = bin.join(&*name);
        let mut n = 2;
        while to.symlink_metadata().is_ok() {
            to = bin.join(format!("{name} {n}"));
            n += 1;
        }
        std::fs::rename(p, &to)
            .map_err(|e| format!("cannot move {} to the Trash: {e}", p.display()))?;
    }
    Ok(())
}

/// Moves paths to the Recycle Bin. Never deletes outright.
#[cfg(windows)]
pub fn move_to_trash(paths: &[PathBuf]) -> Result<(), String> {
    const SCRIPT: &str = "$ErrorActionPreference = 'Stop'\n\
        Add-Type -AssemblyName Microsoft.VisualBasic\n\
        $fs = [Microsoft.VisualBasic.FileIO.FileSystem]\n\
        foreach ($p in $env:FEATHER_TRASH -split \"`n\") {\n\
        if (Test-Path -LiteralPath $p -PathType Container) { $fs::DeleteDirectory($p, 'OnlyErrorDialogs', 'SendToRecycleBin') }\n\
        else { $fs::DeleteFile($p, 'OnlyErrorDialogs', 'SendToRecycleBin') } }";
    // In parts, for the limit on the size of an environment variable.
    for part in paths.chunks(40) {
        let list: Vec<_> = part.iter().map(|p| p.to_string_lossy()).collect();
        let out = command(system32(r"WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
            .env("FEATHER_TRASH", list.join("\n"))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run PowerShell: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "moving to the Recycle Bin failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn system_dark() -> bool {
    // The key is only there in dark mode.
    command("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("Dark"))
}

#[cfg(windows)]
pub fn system_dark() -> bool {
    command(system32("reg.exe"))
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .stdin(Stdio::null())
        .output()
        .map_or(true, |o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .last()
                .is_none_or(|v| v == "0x0")
        })
}

/// FLTK's name for a font here, from a Pango description such as `Inter, Noto Sans Bold Italic`. There is no list of
/// alternatives on these systems, so the fonts of a Linux desktop become the system's own.
pub fn font_name(pango: &str) -> String {
    let (rest, italic) = match pango.strip_suffix(" Italic") {
        Some(r) => (r, true),
        None => (pango, false),
    };
    let (rest, bold) = match rest.strip_suffix(" Bold") {
        Some(r) => (r, true),
        None => (rest, false),
    };
    let first = rest.split(',').next().unwrap_or("").trim();
    let lower = first.to_ascii_lowercase();
    let (sans, mono) = if cfg!(windows) {
        ("Segoe UI", "Consolas")
    } else {
        ("Helvetica Neue", "Menlo")
    };
    let from_linux = [
        "inter",
        "noto ",
        "dejavu ",
        "liberation ",
        "ubuntu",
        "cantarell",
    ];
    let family = if lower == "monospace" || lower == "mono" {
        mono
    } else if lower.is_empty() || lower.starts_with("sans") {
        sans
    } else if from_linux.iter().any(|p| lower.starts_with(p)) {
        if lower.contains("mono") {
            mono
        } else {
            sans
        }
    } else {
        first
    };
    if cfg!(windows) {
        // The first character is the style.
        let style = match (bold, italic) {
            (true, true) => 'P',
            (true, false) => 'B',
            (false, true) => 'I',
            (false, false) => ' ',
        };
        format!("{style}{family}")
    } else {
        let bold = if bold { " Bold" } else { "" };
        let italic = if italic { " Italic" } else { "" };
        format!("{family}{bold}{italic}")
    }
}
