//! Client side: what Claude Code actually spawns. Pipes stdio <-> the daemon's socket,
//! starting the daemon if needed and transparently respawning it if it dies.
use crate::util;
use crate::Opts;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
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
const INITIALIZED: &[u8] = b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";

/// Top-level members of a message; everything else is skipped without being built.
#[derive(Deserialize)]
struct Head {
    id: Option<Value>,
    method: Option<String>,
}

fn heads(line: &[u8]) -> Vec<Head> {
    if line.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[') {
        serde_json::from_slice(line).unwrap_or_default()
    } else {
        serde_json::from_slice::<Head>(line)
            .map(|h| vec![h])
            .unwrap_or_default()
    }
}

/// What the client is still waiting for, so a dead daemon never leaves it hanging.
#[derive(Default)]
struct Session {
    /// the client's own `initialize` request and its id
    init: Option<(Vec<u8>, Value)>,
    init_answered: bool,
    initialized: bool,
    /// unanswered requests, keyed by the id's JSON text
    pending: HashMap<String, Value>,
}

impl Session {
    /// Record a client line that is about to be sent.
    fn sending(&mut self, line: &[u8]) {
        for h in heads(line) {
            match (h.method.as_deref(), h.id) {
                (Some(method), Some(id)) => {
                    if method == "initialize" {
                        self.init = Some((line.to_vec(), id.clone()));
                        self.init_answered = false;
                    }
                    self.pending.insert(id.to_string(), id);
                }
                (Some("notifications/initialized"), None) => self.initialized = true,
                (Some("notifications/cancelled"), None) => {
                    let v: Value = serde_json::from_slice(line).unwrap_or_default();
                    if let Some(id) = v.pointer("/params/requestId") {
                        self.pending.remove(&id.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    fn answered(&mut self, id: &Value) {
        self.pending.remove(&id.to_string());
        if self.init.as_ref().is_some_and(|(_, i)| i == id) {
            self.init_answered = true;
        }
    }

    /// Take the requests that will never be answered. With `keep_init`, an unanswered
    /// `initialize` stays: it is sent again after reconnecting.
    fn take_lost(&mut self, keep_init: bool) -> Vec<Value> {
        let keep = match &self.init {
            Some((_, id)) if keep_init && !self.init_answered => Some(id.to_string()),
            _ => None,
        };
        let lost: Vec<String> = self
            .pending
            .keys()
            .filter(|k| Some(*k) != keep.as_ref())
            .cloned()
            .collect();
        lost.iter().filter_map(|k| self.pending.remove(k)).collect()
    }
}

/// The connection to the daemon; lines read while there is none are queued.
struct Link {
    sock: Option<UnixStream>,
    queue: Vec<Vec<u8>>,
}

// Lock order: link, then session.
fn send_to_daemon(link: &Mutex<Link>, session: &Mutex<Session>, line: &[u8]) {
    let mut l = link.lock().unwrap();
    if let Some(s) = l.sock.as_mut() {
        session.lock().unwrap().sending(line);
        if s.write_all(line).is_ok() {
            return;
        }
        // Never reached the server: send it again instead of failing it.
        l.sock = None;
        let mut sess = session.lock().unwrap();
        for h in heads(line) {
            if let (Some(method), Some(id)) = (h.method, h.id) {
                if method != "initialize" {
                    sess.pending.remove(&id.to_string());
                }
            }
        }
    } else if heads(line)
        .iter()
        .any(|h| h.method.as_deref() == Some("initialize"))
    {
        session.lock().unwrap().sending(line);
    }
    l.queue.push(line.to_vec());
}

/// Bring a new daemon up to date: handshake first, then whatever was queued.
fn resume(link: &Mutex<Link>, session: &Mutex<Session>, mut ws: UnixStream) {
    let mut l = link.lock().unwrap();
    {
        let sess = session.lock().unwrap();
        if let Some((init, _)) = &sess.init {
            if !sess.init_answered {
                let _ = ws.write_all(init);
            } else if let Some(re) = make_reinit(init) {
                let _ = ws.write_all(&re);
            }
            if sess.initialized {
                let _ = ws.write_all(INITIALIZED);
            }
        }
    }
    for line in std::mem::take(&mut l.queue) {
        // The handshake is covered above; replies to the old server's requests are stale.
        let skip = heads(&line).iter().all(|h| {
            matches!(
                h.method.as_deref(),
                None | Some("initialize") | Some("notifications/initialized")
            )
        });
        if !skip {
            session.lock().unwrap().sending(&line);
            let _ = ws.write_all(&line);
        }
    }
    l.sock = Some(ws);
}

fn fail_requests(ids: Vec<Value>) {
    let mut out = std::io::stdout().lock();
    for id in ids {
        let e = json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,
            "message":"mcp-share: the shared server went away before answering; try again"}});
        let _ = writeln!(out, "{e}");
    }
    let _ = out.flush();
}

/// Fail everything outstanding, including queued requests, before giving up.
fn fail_all(link: &Mutex<Link>, session: &Mutex<Session>) {
    let ids = {
        let mut l = link.lock().unwrap();
        let mut sess = session.lock().unwrap();
        for line in std::mem::take(&mut l.queue) {
            sess.sending(&line);
        }
        sess.take_lost(false)
    };
    fail_requests(ids);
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
    cmd.arg("--daemon")
        .arg(key)
        .arg("--idle")
        .arg(o.idle.to_string())
        .arg("--")
        .args(&o.cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(util::open_log(key)));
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
            return Err(format!(
                "daemon exited early ({st}); see {}",
                util::log_path(key).display()
            ));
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
    let link = Arc::new(Mutex::new(Link {
        sock: Some(stream.try_clone().expect("clone socket")),
        queue: Vec::new(),
    }));
    let session = Arc::new(Mutex::new(Session::default()));

    {
        let link = link.clone();
        let session = session.clone();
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
                send_to_daemon(&link, &session, &buf);
            }
            // Our parent closed stdin: it wants the server gone. The daemon sees EOF.
            if let Some(s) = &link.lock().unwrap().sock {
                let _ = s.shutdown(Shutdown::Both);
            }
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
            // A line cut off by the daemon dying is not a message.
            if !line.ends_with(b"\n") {
                break;
            }
            if let [Head {
                id: Some(id),
                method: None,
            }] = &heads(&line)[..]
            {
                if id.as_str() == Some(REINIT_ID) {
                    continue; // answer to our own replayed initialize
                }
                session.lock().unwrap().answered(id);
            }
            let mut out = stdout.lock();
            if out.write_all(&line).and_then(|_| out.flush()).is_err() {
                std::process::exit(0);
            }
        }
        // Daemon went away (idle exit race, upstream crash, killed...).
        let lost = {
            let mut l = link.lock().unwrap();
            l.sock = None;
            session.lock().unwrap().take_lost(!o.no_reconnect)
        };
        fail_requests(lost);
        if o.no_reconnect {
            fail_all(&link, &session);
            return 1;
        }
        restarts.retain(|t| t.elapsed() < Duration::from_secs(60));
        if restarts.len() >= 3 {
            eprintln!(
                "mcp-share: shared server keeps dying; giving up (see {})",
                util::log_path(key).display()
            );
            fail_all(&link, &session);
            return 1;
        }
        restarts.push(Instant::now());
        std::thread::sleep(Duration::from_millis(100));
        let s = match connect_or_spawn(o, key) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("mcp-share: reconnect failed: {e}");
                fail_all(&link, &session);
                return 1;
            }
        };
        resume(&link, &session, s.try_clone().expect("clone socket"));
        stream = s;
    }
}
