//! The shared daemon: one upstream MCP server child, N clients on a unix socket.
use crate::util;
use serde_json::value::{to_raw_value, RawValue};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Default for how many bytes may wait for one client.
const MAX_QUEUE: usize = 32 << 20;

/// Top-level JSON-RPC object with untouched (raw) member values: we only look at
/// id/method/params, so big results (e.g. base64 PDF chunks) are never parsed into trees.
type Msg = BTreeMap<String, Box<RawValue>>;

macro_rules! log {
    ($($t:tt)*) => { eprintln!("[mcp-share {}] {}", std::process::id(), format!($($t)*)) };
}

struct Client {
    tx: Sender<Vec<u8>>,
    /// bytes waiting in `tx`; a client that stops reading is dropped at `max_queue`
    queued: Arc<AtomicUsize>,
    stream: UnixStream,
    pid: i32,
    connected: Instant,
    last_active: Instant,
    last_request: Instant,
    /// advertised `capabilities.roots` in its initialize request
    roots_cap: bool,
}

struct SrvReq {
    cid: u64,
    orig: Value,
    fan: Option<u64>,
}

/// A `roots/list` from upstream fanned out to every roots-capable client; answered with
/// the union once all have replied (or after a deadline).
struct Fanout {
    orig: Value,
    remaining: usize,
    roots: Vec<Value>,
    since: Instant,
}

struct Pending {
    cid: u64,
    orig_id: Value,
    method: String,
    progress: Option<String>,
    since: Instant,
}

enum Init {
    None,
    Pending {
        up_id: u64,
        waiters: Vec<(u64, Value)>,
    },
    Done(Box<RawValue>),
}

struct State {
    key: String,
    cmd: Vec<String>,
    idle_timeout: u64,
    started: Instant,
    child_pid: i32,
    sock: PathBuf,
    sock_ino: (u64, u64),
    exiting: bool,
    up_tx: Sender<Option<Vec<u8>>>,
    clients: HashMap<u64, Client>,
    next_cid: u64,
    next_up: u64,
    next_srv: u64,
    pending: HashMap<u64, Pending>,
    progress: HashMap<String, (u64, Value)>,
    /// local id (sent to client) -> who it went to and upstream's original id
    srv_reqs: HashMap<u64, SrvReq>,
    fanouts: HashMap<u64, Fanout>,
    next_fan: u64,
    init: Init,
    initialized_sent: bool,
    idle_since: Option<Instant>,
    max_queue: usize,
    forwarded: u64,
    init_cache_hits: u64,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static CHILD: Mutex<Option<Child>> = Mutex::new(None);

fn st() -> MutexGuard<'static, State> {
    STATE
        .get()
        .unwrap()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn raw(v: &Value) -> Box<RawValue> {
    to_raw_value(v).unwrap()
}
fn mget<T: serde::de::DeserializeOwned>(m: &Msg, k: &str) -> Option<T> {
    m.get(k).and_then(|r| serde_json::from_str(r.get()).ok())
}
fn line_of(m: &Msg) -> Vec<u8> {
    let mut v = serde_json::to_vec(m).unwrap();
    v.push(b'\n');
    v
}
fn jline(v: &Value) -> Vec<u8> {
    let mut b = serde_json::to_vec(v).unwrap();
    b.push(b'\n');
    b
}
fn err_line(id: &Value, code: i64, msg: &str) -> Vec<u8> {
    jline(&json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}}))
}

fn parse_line(line: &[u8]) -> Vec<Msg> {
    let first = line.iter().find(|b| !b.is_ascii_whitespace());
    if first == Some(&b'[') {
        match serde_json::from_slice::<Vec<Box<RawValue>>>(line) {
            Ok(items) => items
                .iter()
                .filter_map(|r| serde_json::from_str::<Msg>(r.get()).ok())
                .collect(),
            Err(_) => vec![],
        }
    } else {
        serde_json::from_slice::<Msg>(line)
            .map(|m| vec![m])
            .unwrap_or_default()
    }
}

impl State {
    fn to_client(&self, cid: u64, bytes: Vec<u8>) {
        if let Some(c) = self.clients.get(&cid) {
            // One message of any size may wait on its own.
            let waiting = c.queued.load(Ordering::SeqCst);
            if waiting > 0 && waiting.saturating_add(bytes.len()) > self.max_queue {
                if waiting < usize::MAX / 2 {
                    log!("client {cid} is not reading ({waiting} bytes queued); disconnecting it");
                    c.queued.store(usize::MAX / 2, Ordering::SeqCst);
                    let _ = c.stream.shutdown(Shutdown::Both); // its reader thread cleans up
                }
                return;
            }
            c.queued.fetch_add(bytes.len(), Ordering::SeqCst);
            let _ = c.tx.send(bytes);
        }
    }
    #[allow(clippy::wrong_self_convention)] // "send to", not a conversion
    fn to_up(&mut self, bytes: Vec<u8>) {
        self.forwarded += 1;
        let _ = self.up_tx.send(Some(bytes));
    }
    fn remove_sock_if_ours(&self) {
        if let Ok(m) = fs::metadata(&self.sock) {
            if (m.dev(), m.ino()) == self.sock_ino {
                let _ = fs::remove_file(&self.sock);
            }
        }
    }
    fn fan_reply(&mut self, fan: u64, result: Option<Value>) {
        let done = match self.fanouts.get_mut(&fan) {
            Some(f) => {
                if let Some(Value::Array(rs)) = result.and_then(|r| r.get("roots").cloned()) {
                    for r in rs {
                        if !f.roots.iter().any(|x| x.get("uri") == r.get("uri")) {
                            f.roots.push(r);
                        }
                    }
                }
                f.remaining = f.remaining.saturating_sub(1);
                f.remaining == 0
            }
            None => false,
        };
        if done {
            self.finish_fan(fan);
        }
    }
    fn finish_fan(&mut self, fan: u64) {
        if let Some(f) = self.fanouts.remove(&fan) {
            self.srv_reqs.retain(|_, r| r.fan != Some(fan));
            let b = jline(&json!({"jsonrpc":"2.0","id":f.orig,"result":{"roots":f.roots}}));
            self.to_up(b);
        }
    }
    fn inflight(&self, cid: u64) -> usize {
        self.pending.values().filter(|p| p.cid == cid).count()
    }
    /// Target for a server->client request: the client with the most recent request still
    /// in flight (it most likely triggered it), else the most recently active client.
    fn pick_client(&self) -> Option<u64> {
        let busy = self
            .pending
            .values()
            .filter(|p| self.clients.contains_key(&p.cid))
            .max_by_key(|p| p.since)
            .map(|p| p.cid);
        busy.or_else(|| {
            self.clients
                .iter()
                .max_by_key(|(_, c)| c.last_active)
                .map(|(id, _)| *id)
        })
    }
}

// ---------------------------------------------------------------- client -> upstream

fn handle_client(cid: u64, mut m: Msg) {
    let mut s = st();
    if s.exiting {
        return;
    }
    let method: Option<String> = mget(&m, "method");
    let id: Option<Value> = mget(&m, "id");
    let now = Instant::now();
    if let Some(c) = s.clients.get_mut(&cid) {
        c.last_active = now;
    }
    match (method, id) {
        (Some(method), Some(id)) => {
            if let Some(c) = s.clients.get_mut(&cid) {
                c.last_request = now;
            }
            if method == "initialize" {
                let roots_cap = mget::<Value>(&m, "params")
                    .map(|p| p.pointer("/capabilities/roots").is_some())
                    .unwrap_or(false);
                if let Some(c) = s.clients.get_mut(&cid) {
                    c.roots_cap = roots_cap;
                }
                match &mut s.init {
                    Init::Done(res) => {
                        let mut r = Msg::new();
                        r.insert("jsonrpc".into(), raw(&json!("2.0")));
                        r.insert("id".into(), raw(&id));
                        r.insert("result".into(), res.clone());
                        let b = line_of(&r);
                        s.init_cache_hits += 1;
                        s.to_client(cid, b);
                    }
                    Init::Pending { waiters, .. } => waiters.push((cid, id)),
                    Init::None => {
                        let up = s.next_up;
                        s.next_up += 1;
                        s.init = Init::Pending {
                            up_id: up,
                            waiters: vec![(cid, id)],
                        };
                        m.insert("id".into(), raw(&json!(up)));
                        let b = line_of(&m);
                        s.to_up(b);
                    }
                }
                return;
            }
            let up = s.next_up;
            s.next_up += 1;
            let mut progress = None;
            if let Some(mut params) = mget::<Value>(&m, "params") {
                if let Some(tok) = params.pointer("/_meta/progressToken").cloned() {
                    let nt = format!("mcps-{up}");
                    params["_meta"]["progressToken"] = json!(nt);
                    m.insert("params".into(), raw(&params));
                    s.progress.insert(nt.clone(), (cid, tok));
                    progress = Some(nt);
                }
            }
            m.insert("id".into(), raw(&json!(up)));
            s.pending.insert(
                up,
                Pending {
                    cid,
                    orig_id: id,
                    method,
                    progress,
                    since: now,
                },
            );
            let b = line_of(&m);
            s.to_up(b);
        }
        (Some(method), None) => match method.as_str() {
            "notifications/initialized" => {
                if !s.initialized_sent {
                    s.initialized_sent = true;
                    let b = line_of(&m);
                    s.to_up(b);
                } else if s.clients.get(&cid).map(|c| c.roots_cap).unwrap_or(false) {
                    // A late joiner: the server never asked it for roots. Make it re-ask
                    // (the answer is the union over all clients, see roots/list fan-out).
                    let b = jline(
                        &json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}),
                    );
                    s.to_up(b);
                }
            }
            "notifications/cancelled" => {
                let Some(mut params) = mget::<Value>(&m, "params") else {
                    return;
                };
                let Some(rid) = params.get("requestId").cloned() else {
                    return;
                };
                let found = s
                    .pending
                    .iter()
                    .find(|(_, p)| p.cid == cid && p.orig_id == rid)
                    .map(|(k, _)| *k);
                if let Some(up) = found {
                    if let Some(p) = s.pending.remove(&up) {
                        if let Some(t) = p.progress {
                            s.progress.remove(&t);
                        }
                    }
                    params["requestId"] = json!(up);
                    m.insert("params".into(), raw(&params));
                    let b = line_of(&m);
                    s.to_up(b);
                }
            }
            _ => {
                let b = line_of(&m);
                s.to_up(b);
            }
        },
        (None, Some(id)) => {
            // response to a server->client request
            let Some(local) = id.as_u64() else { return };
            if let Some(r) = s.srv_reqs.remove(&local) {
                if r.cid != cid {
                    s.srv_reqs.insert(local, r);
                } else if let Some(fan) = r.fan {
                    let res: Option<Value> = mget(&m, "result");
                    s.fan_reply(fan, res);
                } else {
                    m.insert("id".into(), raw(&r.orig));
                    let b = line_of(&m);
                    s.to_up(b);
                }
            }
        }
        (None, None) => {}
    }
}

// ---------------------------------------------------------------- upstream -> clients

fn handle_upstream(mut m: Msg) {
    let mut s = st();
    if s.exiting {
        return;
    }
    let method: Option<String> = mget(&m, "method");
    let id: Option<Value> = mget(&m, "id");
    match (method, id) {
        (Some(method), Some(id)) => {
            if method == "ping" {
                let b = jline(&json!({"jsonrpc":"2.0","id":id,"result":{}}));
                s.to_up(b);
                return;
            }
            if method == "roots/list" {
                let targets: Vec<u64> = s
                    .clients
                    .iter()
                    .filter(|(_, c)| c.roots_cap)
                    .map(|(k, _)| *k)
                    .collect();
                if targets.len() > 1 {
                    let fan = s.next_fan;
                    s.next_fan += 1;
                    s.fanouts.insert(
                        fan,
                        Fanout {
                            orig: id,
                            remaining: targets.len(),
                            roots: vec![],
                            since: Instant::now(),
                        },
                    );
                    for cid in targets {
                        let local = s.next_srv;
                        s.next_srv += 1;
                        s.srv_reqs.insert(
                            local,
                            SrvReq {
                                cid,
                                orig: Value::Null,
                                fan: Some(fan),
                            },
                        );
                        m.insert("id".into(), raw(&json!(local)));
                        let b = line_of(&m);
                        s.to_client(cid, b);
                    }
                    return;
                }
                if targets.is_empty() {
                    // The last roots-capable client left: the server must drop its folders.
                    let b = jline(&json!({"jsonrpc":"2.0","id":id,"result":{"roots":[]}}));
                    s.to_up(b);
                    return;
                }
                if let [only] = targets[..] {
                    let local = s.next_srv;
                    s.next_srv += 1;
                    s.srv_reqs.insert(
                        local,
                        SrvReq {
                            cid: only,
                            orig: id,
                            fan: None,
                        },
                    );
                    m.insert("id".into(), raw(&json!(local)));
                    let b = line_of(&m);
                    s.to_client(only, b);
                    return;
                }
            }
            match s.pick_client() {
                Some(cid) => {
                    let local = s.next_srv;
                    s.next_srv += 1;
                    s.srv_reqs.insert(
                        local,
                        SrvReq {
                            cid,
                            orig: id,
                            fan: None,
                        },
                    );
                    m.insert("id".into(), raw(&json!(local)));
                    let b = line_of(&m);
                    s.to_client(cid, b);
                }
                None => {
                    let b = err_line(
                        &id,
                        -32603,
                        "mcp-share: no client connected to handle this request",
                    );
                    s.to_up(b);
                }
            }
        }
        (Some(method), None) => match method.as_str() {
            "notifications/progress" => {
                let Some(mut params) = mget::<Value>(&m, "params") else {
                    return;
                };
                let key = match params.get("progressToken") {
                    Some(Value::String(t)) => t.clone(),
                    Some(other) => other.to_string(),
                    None => return,
                };
                if let Some((cid, orig)) = s.progress.get(&key).cloned() {
                    params["progressToken"] = orig;
                    m.insert("params".into(), raw(&params));
                    let b = line_of(&m);
                    s.to_client(cid, b);
                }
            }
            "notifications/cancelled" => {
                // server cancelling one of its own requests to a client
                let Some(mut params) = mget::<Value>(&m, "params") else {
                    return;
                };
                let Some(rid) = params.get("requestId").cloned() else {
                    return;
                };
                let found = s
                    .srv_reqs
                    .iter()
                    .find(|(_, r)| r.fan.is_none() && r.orig == rid)
                    .map(|(k, r)| (*k, r.cid));
                if let Some((local, cid)) = found {
                    s.srv_reqs.remove(&local);
                    params["requestId"] = json!(local);
                    m.insert("params".into(), raw(&params));
                    let b = line_of(&m);
                    s.to_client(cid, b);
                }
            }
            _ => {
                let b = line_of(&m);
                for cid in s.clients.keys() {
                    s.to_client(*cid, b.clone());
                }
            }
        },
        (None, Some(id)) => {
            let Some(up) = id.as_u64() else {
                log!("dropping upstream message with unexpected id {id}");
                return;
            };
            if let Init::Pending { up_id, .. } = &s.init {
                if *up_id == up {
                    let Init::Pending { waiters, .. } = std::mem::replace(&mut s.init, Init::None)
                    else {
                        unreachable!()
                    };
                    let ok = m.get("result").cloned();
                    for (cid, wid) in waiters {
                        m.insert("id".into(), raw(&wid));
                        let b = line_of(&m);
                        s.to_client(cid, b);
                    }
                    match ok {
                        Some(res) => s.init = Init::Done(res),
                        None => log!("upstream initialize failed; next client will retry"),
                    }
                    return;
                }
            }
            if let Some(p) = s.pending.remove(&up) {
                if let Some(t) = &p.progress {
                    s.progress.remove(t);
                }
                m.insert("id".into(), raw(&p.orig_id));
                let b = line_of(&m);
                s.to_client(p.cid, b);
            }
        }
        (None, None) => {}
    }
}

// ---------------------------------------------------------------- lifecycle

fn register(stream: &UnixStream, pid: i32) -> Option<u64> {
    let mut s = st();
    if s.exiting {
        return None;
    }
    let cid = s.next_cid;
    s.next_cid += 1;
    let (tx, rx) = channel::<Vec<u8>>();
    let mut w = stream.try_clone().ok()?;
    let queued = Arc::new(AtomicUsize::new(0));
    let sent = queued.clone();
    util::spawn(move || {
        for b in rx {
            if w.write_all(&b).is_err() {
                break;
            }
            sent.fetch_sub(b.len(), Ordering::SeqCst);
        }
        let _ = w.shutdown(Shutdown::Write);
    });
    let now = Instant::now();
    s.clients.insert(
        cid,
        Client {
            tx,
            queued,
            stream: stream.try_clone().ok()?,
            pid,
            connected: now,
            last_active: now,
            last_request: now,
            roots_cap: false,
        },
    );
    s.idle_since = None;
    log!(
        "client {cid} connected (pid {pid}, parent {} {}), {} total",
        util::ppid(pid),
        util::comm(util::ppid(pid)),
        s.clients.len()
    );
    Some(cid)
}

fn disconnect(cid: u64) {
    let mut s = st();
    let Some(gone) = s.clients.remove(&cid) else {
        return;
    };
    let mine: Vec<u64> = s
        .pending
        .iter()
        .filter(|(_, p)| p.cid == cid)
        .map(|(k, _)| *k)
        .collect();
    for up in mine {
        if let Some(p) = s.pending.remove(&up) {
            if let Some(t) = p.progress {
                s.progress.remove(&t);
            }
            log!(
                "client {cid} left with {} in flight; cancelling upstream id {up}",
                p.method
            );
            let b = jline(&json!({"jsonrpc":"2.0","method":"notifications/cancelled",
                "params":{"requestId":up,"reason":"mcp-share: client disconnected"}}));
            s.to_up(b);
        }
    }
    let srv: Vec<u64> = s
        .srv_reqs
        .iter()
        .filter(|(_, r)| r.cid == cid)
        .map(|(k, _)| *k)
        .collect();
    for local in srv {
        if let Some(r) = s.srv_reqs.remove(&local) {
            match r.fan {
                Some(fan) => s.fan_reply(fan, None),
                None => {
                    let b = err_line(&r.orig, -32603, "mcp-share: client disconnected");
                    s.to_up(b);
                }
            }
        }
    }
    s.progress.retain(|_, (c, _)| *c != cid);
    if let Init::Pending { waiters, .. } = &mut s.init {
        waiters.retain(|(c, _)| *c != cid);
    }
    if gone.roots_cap && s.initialized_sent && !s.exiting {
        // Make the server re-ask, so the departed session's folders are dropped.
        let b = jline(&json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}));
        s.to_up(b);
    }
    if s.clients.is_empty() {
        s.idle_since = Some(Instant::now());
    }
    log!("client {cid} disconnected, {} left", s.clients.len());
}

fn status_json(s: &State) -> Value {
    let tree = util::process_tree(s.child_pid);
    let child_rss: u64 = tree.iter().map(|p| util::rss_kb(*p)).sum();
    let mut clients: Vec<Value> = s
        .clients
        .iter()
        .map(|(id, c)| {
            let pp = util::ppid(c.pid);
            json!({"id":id,"pid":c.pid,"parent_pid":pp,"parent":util::comm(pp),
                "connected_s":c.connected.elapsed().as_secs(),"idle_s":c.last_active.elapsed().as_secs(),
                "inflight":s.inflight(*id)})
        })
        .collect();
    clients.sort_by_key(|c| c["id"].as_u64());
    json!({
        "key": s.key, "cmd": util::redact(&s.cmd), "pid": std::process::id(), "rss_kb": util::rss_kb(std::process::id() as i32),
        "child_pid": s.child_pid, "child_tree": tree, "child_rss_kb": child_rss,
        "uptime_s": s.started.elapsed().as_secs(), "idle_timeout_s": s.idle_timeout,
        "idle_for_s": s.idle_since.map(|t| t.elapsed().as_secs()),
        "initialized": matches!(s.init, Init::Done(_)), "init_cache_hits": s.init_cache_hits,
        "messages_forwarded": s.forwarded, "pending": s.pending.len(), "clients": clients,
        "log": util::log_path(&s.key),
    })
}

fn client_thread(stream: UnixStream) {
    let pid = util::peer_pid(stream.as_raw_fd());
    let Ok(rs) = stream.try_clone() else { return };
    let mut rd = BufReader::with_capacity(64 * 1024, rs);
    let mut cid: Option<u64> = None;
    let mut line = Vec::with_capacity(4096);
    loop {
        line.clear();
        match rd.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            _ => {}
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if cid.is_none() {
            if util::contains(&line, b"\"mcp_share\"") {
                let v: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
                let mut out = &stream;
                match v.get("mcp_share").and_then(Value::as_str) {
                    Some("status") => {
                        let b = jline(&status_json(&st()));
                        let _ = out.write_all(&b);
                    }
                    Some("stop") => {
                        let _ = out.write_all(b"{\"ok\":true}\n");
                        let _ = out.flush();
                        shutdown("stop requested", 0);
                    }
                    _ => {}
                }
                return;
            }
            match register(&stream, pid) {
                Some(c) => cid = Some(c),
                None => return,
            }
        }
        for m in parse_line(&line) {
            handle_client(cid.unwrap(), m);
        }
    }
    if let Some(c) = cid {
        disconnect(c);
    }
}

fn reap_child(grace: Duration) {
    // Held until the child is gone, so a second caller cannot exit the process early.
    let mut guard = CHILD.lock().unwrap();
    let Some(mut child) = guard.take() else {
        return;
    };
    let pgid = child.id() as i32;
    let wait = |child: &mut Child, d: Duration| -> bool {
        let end = Instant::now() + d;
        while Instant::now() < end {
            if let Ok(Some(_)) = child.try_wait() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    };
    if wait(&mut child, grace) {
        unsafe { libc::kill(-pgid, libc::SIGTERM) }; // stray grandchildren
        return;
    }
    unsafe { libc::kill(-pgid, libc::SIGTERM) };
    if !wait(&mut child, Duration::from_secs(2)) {
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.wait();
    }
}

fn shutdown(reason: &str, code: i32) -> ! {
    {
        let mut s = st();
        s.exiting = true;
        s.remove_sock_if_ours();
        log!("shutting down: {reason}");
        for c in s.clients.values() {
            let _ = c.stream.shutdown(Shutdown::Both);
        }
        let _ = s.up_tx.send(None); // close child's stdin = polite stdio shutdown
    }
    reap_child(Duration::from_secs(2));
    std::process::exit(code)
}

fn upstream_died() {
    {
        let mut s = st();
        if s.exiting {
            return;
        }
        s.exiting = true;
        s.remove_sock_if_ours();
        log!(
            "upstream server exited; failing {} in-flight request(s)",
            s.pending.len()
        );
        let pend: Vec<Pending> = s.pending.drain().map(|(_, p)| p).collect();
        for p in pend {
            s.to_client(
                p.cid,
                err_line(&p.orig_id, -32000, "mcp-share: upstream MCP server exited"),
            );
        }
        if let Init::Pending { waiters, .. } = std::mem::replace(&mut s.init, Init::None) {
            for (cid, id) in waiters {
                s.to_client(
                    cid,
                    err_line(&id, -32000, "mcp-share: upstream MCP server exited"),
                );
            }
        }
        // drop senders so writer threads flush and close the sockets
        let ids: Vec<u64> = s.clients.keys().copied().collect();
        for id in ids {
            s.clients.remove(&id);
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    reap_child(Duration::from_millis(500));
    std::process::exit(1)
}

pub fn run(key: &str, idle: u64, cmd: &[String]) -> i32 {
    let sock = util::sock_path(key);
    let _ = fs::remove_file(&sock); // proxy holds the spawn lock and could not connect: stale
    let listener = match UnixListener::bind(&sock) {
        Ok(l) => l,
        Err(e) => {
            log!("bind {}: {e}", sock.display());
            return 1;
        }
    };
    let _ = fs::set_permissions(&sock, fs::Permissions::from_mode(0o600));
    let ino = fs::metadata(&sock)
        .map(|m| (m.dev(), m.ino()))
        .unwrap_or((0, 0));

    let log = util::open_log(key);
    let mut c = Command::new(&cmd[0]);
    c.args(&cmd[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0);
    c.stderr(log.try_clone().map(Stdio::from).unwrap_or(Stdio::null()));
    let mut child = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            log!("cannot start {:?}: {e}", util::redact(cmd));
            let _ = fs::remove_file(&sock);
            return 1;
        }
    };
    log!(
        "started {:?} as pid {} (socket {})",
        util::redact(cmd),
        child.id(),
        sock.display()
    );
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let child_pid = child.id() as i32;
    *CHILD.lock().unwrap() = Some(child);

    let (up_tx, up_rx) = channel::<Option<Vec<u8>>>();
    util::spawn(move || {
        while let Ok(Some(b)) = up_rx.recv() {
            if stdin.write_all(&b).and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
        drop(stdin);
    });

    let _ = STATE.set(Mutex::new(State {
        key: key.to_string(),
        cmd: cmd.to_vec(),
        idle_timeout: idle,
        started: Instant::now(),
        child_pid,
        sock: sock.clone(),
        sock_ino: ino,
        exiting: false,
        up_tx,
        clients: HashMap::new(),
        next_cid: 1,
        next_up: 1,
        next_srv: 1,
        pending: HashMap::new(),
        progress: HashMap::new(),
        srv_reqs: HashMap::new(),
        fanouts: HashMap::new(),
        next_fan: 1,
        init: Init::None,
        initialized_sent: false,
        idle_since: Some(Instant::now()),
        max_queue: std::env::var("MCP_SHARE_MAX_QUEUE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(MAX_QUEUE),
        forwarded: 0,
        init_cache_hits: 0,
    }));

    util::spawn(move || {
        let mut rd = BufReader::with_capacity(64 * 1024, stdout);
        let mut line = Vec::with_capacity(4096);
        loop {
            line.clear();
            match rd.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                _ => {}
            }
            let msgs = parse_line(&line);
            if msgs.is_empty() && !line.iter().all(u8::is_ascii_whitespace) {
                log!(
                    "non-JSON line on upstream stdout ignored: {}",
                    String::from_utf8_lossy(&line[..line.len().min(200)]).trim_end()
                );
            }
            for m in msgs {
                handle_upstream(m);
            }
        }
        upstream_died();
    });

    util::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        // A grandchild can keep stdout open after the server dies, so also watch the process.
        let dead = CHILD.try_lock().is_ok_and(|mut g| {
            g.as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
        });
        if dead {
            std::thread::sleep(Duration::from_millis(300)); // let its last replies drain
            upstream_died();
        }
        let idle_out = {
            let mut s = st();
            if s.exiting {
                return;
            }
            let late: Vec<u64> = s
                .fanouts
                .iter()
                .filter(|(_, f)| f.since.elapsed() > Duration::from_secs(5))
                .map(|(k, _)| *k)
                .collect();
            for fan in late {
                log!("roots/list fan-out timed out; answering with partial union");
                s.finish_fan(fan);
            }
            let out = s.clients.is_empty()
                && s.idle_since
                    .map(|t| t.elapsed().as_secs() >= s.idle_timeout)
                    .unwrap_or(false);
            if out {
                // Same lock as the check, so a client cannot register in between.
                s.exiting = true;
                s.remove_sock_if_ours();
            }
            out
        };
        if idle_out {
            shutdown("idle timeout", 0);
        }
    });

    for conn in listener.incoming() {
        match conn {
            Ok(s) => util::spawn(move || client_thread(s)),
            Err(e) => log!("accept: {e}"),
        }
    }
    0
}
