//! `src/platform` on the system the tests run on. The unit tests inside the app need Linux; these also run on macOS
//! and Windows, where nothing else checks this code.
#![allow(dead_code, unused_imports)]

#[path = "../src/platform/mod.rs"]
mod platform;

/// The few things `platform` uses from the app.
mod backends {
    pub fn home() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("feather-platform-home-{}", std::process::id()))
    }
    pub fn fnv(bytes: &[u8]) -> u64 {
        bytes.iter().fold(7, |h, b| h * 31 % 1_000_003 + *b as u64)
    }
}
mod sys {
    pub fn spawn_detached(mut cmd: std::process::Command) -> std::io::Result<()> {
        cmd.spawn().map(drop)
    }
}

use platform::{RealPath, UnixListener, UnixStream};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("feather-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn sleeper() -> Command {
    let mut c = platform::shell();
    // Two processes, so that ending only the first would leave one behind.
    c.args(["-c", "sleep 60 & echo $!; wait"]);
    platform::own_group(&mut c);
    c
}

#[test]
fn a_local_socket_carries_lines_both_ways_and_ends_when_closed() {
    let path = temp_dir("sock").join("s.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let server = std::thread::spawn(move || {
        let stream = listener.incoming().next().unwrap().unwrap();
        let mut out = stream.try_clone().unwrap();
        for line in BufReader::new(stream).lines() {
            writeln!(out, "got {}", line.unwrap()).unwrap();
        }
    });
    let mut client = UnixStream::connect(&path).unwrap();
    let mut answers = BufReader::new(client.try_clone().unwrap());
    for n in 0..3 {
        writeln!(client, "line {n}").unwrap();
        let mut answer = String::new();
        answers.read_line(&mut answer).unwrap();
        assert_eq!(answer.trim_end(), format!("got line {n}"));
    }
    client.shutdown(std::net::Shutdown::Write).unwrap();
    server.join().unwrap();
    assert_eq!(answers.read(&mut [0; 8]).unwrap(), 0);

    // The same path can be used again once the file is gone.
    std::fs::remove_file(&path).unwrap();
    UnixListener::bind(&path).unwrap();
    assert!(UnixStream::connect(path.with_file_name("none.sock")).is_err());
}

#[test]
fn a_shutdown_from_another_thread_ends_a_waiting_read() {
    let path = temp_dir("stop").join("s.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let mut client = UnixStream::connect(&path).unwrap();
    let _server = listener.incoming().next().unwrap().unwrap();
    let stopper = client.try_clone().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stopper.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let started = Instant::now();
    let _ = client.read(&mut [0; 8]);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn processes_are_seen_and_ended_with_what_they_started() {
    let mut child = sleeper().stdout(Stdio::piped()).spawn().unwrap();
    platform::adopt_group(&child);
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap(); // the second process runs by now
    let pid = child.id();
    assert!(platform::process_exists(pid) && platform::group_exists(pid));
    let start = platform::process_start(pid);
    assert!(start.is_some());
    assert_eq!(start, platform::process_start(pid));

    platform::signal_group(pid, 15);
    let status = child.wait().unwrap();
    assert!(!status.success());
    // Its output only ends when the second process is gone too.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
    assert!(rx.recv_timeout(Duration::from_secs(20)).unwrap());
    // An ended process may stay listed until the system has collected it.
    let end = Instant::now() + Duration::from_secs(5);
    while platform::group_exists(pid) {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    }
    platform::release_group(pid);
    assert!(!platform::process_exists(pid));
    assert_eq!(platform::process_start(pid), None);
}

#[cfg(windows)]
#[test]
fn an_exit_status_is_read_while_the_process_runs_and_after() {
    for wait_first in [false, true] {
        let mut child = platform::shell()
            .args(["-c", "sleep 0.3; exit 7"])
            .spawn()
            .unwrap();
        if wait_first {
            child.wait().unwrap();
        }
        assert_eq!(platform::wait_for_process(child.id()), Some(7));
    }
}

#[test]
fn git_accepts_real_paths_and_its_own_form_of_names() {
    let dir = temp_dir("git").real_path().unwrap();
    assert!(!dir.to_string_lossy().starts_with(r"\\?\"));
    let git = |args: &[&str]| {
        let out = platform::command("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        out.stdout
    };
    git(&["init", "-q"]);
    let rel = std::path::Path::new("sub").join("file.txt");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join(&rel), "x").unwrap();
    git(&["add", "-A"]);
    let listed = git(&["ls-files", "-z"]);
    assert_eq!(listed, [&*platform::git_bytes(&rel), b"\0"].concat());
}

#[cfg(windows)]
#[test]
fn launchers_are_found_the_way_npm_installs_them() {
    let d = temp_dir("bin");
    std::fs::write(d.join("tool"), "#!/bin/sh\n").unwrap();
    assert_eq!(platform::program_file(&d.join("tool")), None);
    std::fs::write(d.join("tool.cmd"), "@echo off\r\necho hi %1\r\n").unwrap();
    let found = platform::program_file(&d.join("tool")).unwrap();
    assert_eq!(found, d.join("tool.cmd"));
    let out = platform::command(found).arg("a b").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("a b"));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn font_names_follow_the_system() {
    use platform::desktop::font_name;
    let plain = font_name("Inter, Noto Sans, DejaVu Sans");
    let code = font_name("DejaVu Sans Mono Bold Italic");
    let own = font_name("Georgia, DejaVu Sans Bold");
    if cfg!(windows) {
        assert_eq!(
            [&*plain, &*code, &*own],
            [" Segoe UI", "PConsolas", "BGeorgia"]
        );
    } else {
        assert_eq!(
            [&*plain, &*code, &*own],
            ["Helvetica Neue", "Menlo Bold Italic", "Georgia Bold"]
        );
    }
}

/// Only on CI: on Windows this is the real Recycle Bin.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn trashed_files_and_folders_leave_their_place() {
    if std::env::var_os("CI").is_none() {
        return;
    }
    std::fs::create_dir_all(backends::home().join(".Trash")).unwrap();
    let d = temp_dir("trash");
    let (file, folder) = (d.join("it's [1] $x.txt"), d.join("folder"));
    std::fs::write(&file, "x").unwrap();
    std::fs::create_dir_all(folder.join("inner")).unwrap();
    std::fs::write(folder.join("inner/f"), "x").unwrap();
    platform::desktop::move_to_trash(&[file.clone(), folder.clone()]).unwrap();
    assert!(!file.exists() && !folder.exists());
    assert!(platform::desktop::move_to_trash(&[file]).is_err());
}
