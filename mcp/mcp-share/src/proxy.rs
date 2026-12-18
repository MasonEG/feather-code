//! Client side: what Claude Code actually spawns. Pipes stdio <-> the daemon's socket,
//! starting the daemon if needed and transparently respawning it if it dies.
use crate::util::{self, contains};
use crate::Opts;
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const REINIT_ID: &str = "__mcp_share_reinit__";

fn is_initialize(line: &[u8]) -> bool {
    contains(line, b"\"initialize\"")
        && serde_json::from_slice::<Value>(line)
            .map(|v| v.get("method").and_then(Value::as_str) == Some("initialize") && v.get("id").is_some())
            .unwrap_or(false)
}

fn make_reinit(init: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(init).ok()?;
    v["id"] = Value::String(REINIT_ID.into());
    let mut out = serde_json::to_vec(&v).ok()?;
    out.push(b'\n');
    Some(out)
}

pub fn connect_or_spawn(o: &Opts, key: &str) -> Result<UnixStream, String> {
    let sock = util::sock_path(key);
    if let Ok(s) = UnixStream::connect(&sock) {
        return Ok(s);
    }
    // Serialise spawning: only one proxy may start a daemon for this key.
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(util::lock_path(key))
        .map_err(|e| format!("lock file: {e}"))?;
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    if let Ok(s) = UnixStream::connect(&sock) {
        return Ok(s);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(exe);
    cmd.arg("--daemon").arg(key).arg("--idle").arg(o.idle.to_string()).arg("--").args(&o.cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(util::open_log(key)));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawning daemon: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(s) = UnixStream::connect(&sock) {
            util::spawn(move || {
                let _ = child.wait();
            });
            return Ok(s);
        }
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!("daemon exited early ({st}); see {}", util::log_path(key).display()));
        }
        if Instant::now() > deadline {
            return Err(format!("daemon did not open {} in time", sock.display()));
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    // `lock` dropped here -> flock released
}

pub fn run(o: &Opts, key: &str) -> i32 {
    let mut stream = match connect_or_spawn(o, key) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mcp-share: {e}");
            return 1;
        }
    };
    let writer = Arc::new(Mutex::new(stream.try_clone().expect("clone socket")));
    let init_line: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));

    {
        let writer = writer.clone();
        let init = init_line.clone();
        util::spawn(move || {
            let stdin = std::io::stdin();
            let mut r = stdin.lock();
            let mut buf = Vec::with_capacity(4096);
            loop {
                buf.clear();
                match r.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    _ => {}
                }
                if buf.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if !buf.ends_with(b"\n") {
                    buf.push(b'\n');
                }
                {
                    let mut g = init.lock().unwrap();
                    if g.is_none() && is_initialize(&buf) {
                        *g = Some(buf.clone());
                    }
                }
                // If the daemon just died, the reader thread swaps in a fresh socket; retry.
                for _ in 0..400 {
                    if writer.lock().unwrap().write_all(&buf).is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            // Our parent closed stdin: it wants the server gone. The daemon sees EOF.
            let _ = writer.lock().map(|w| w.shutdown(Shutdown::Both));
            std::process::exit(0);
        });
    }

    let stdout = std::io::stdout();
    let mut restarts: Vec<Instant> = Vec::new();
    loop {
        let mut rd = BufReader::with_capacity(64 * 1024, stream);
        let mut line = Vec::with_capacity(4096);
        loop {
            line.clear();
            match rd.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                _ => {}
            }
            if contains(&line, REINIT_ID.as_bytes()) {
                continue; // answer to our own replayed initialize
            }
            let mut out = stdout.lock();
            if out.write_all(&line).and_then(|_| out.flush()).is_err() {
                std::process::exit(0);
            }
        }
        // Daemon went away (idle exit race, upstream crash, killed...).
        if o.no_reconnect {
            return 1;
        }
        restarts.retain(|t| t.elapsed() < Duration::from_secs(60));
        if restarts.len() >= 3 {
            eprintln!("mcp-share: shared server keeps dying; giving up (see {})", util::log_path(key).display());
            return 1;
        }
        restarts.push(Instant::now());
        std::thread::sleep(Duration::from_millis(100));
        let s = match connect_or_spawn(o, key) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("mcp-share: reconnect failed: {e}");
                return 1;
            }
        };
        let mut w = writer.lock().unwrap();
        let mut ws = s.try_clone().expect("clone socket");
        // Replay the handshake so the (possibly fresh) server is initialized for us.
        if let Some(init) = init_line.lock().unwrap().clone() {
            if let Some(re) = make_reinit(&init) {
                let _ = ws.write_all(&re);
                let _ = ws.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n");
            }
        }
        *w = ws;
        drop(w);
        stream = s;
    }
}
