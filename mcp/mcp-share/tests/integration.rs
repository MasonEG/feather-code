//! End-to-end tests: real mcp-share binary, fake python MCP server, several clients.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_mcp-share");

fn fake() -> String {
    format!("{}/tests/fake_server.py", env!("CARGO_MANIFEST_DIR"))
}

fn rt_dir(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("rt-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct C {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
}

impl C {
    fn new(rt: &PathBuf, extra: &[&str]) -> C {
        let mut args: Vec<String> = vec!["--name".into(), "t".into()];
        args.extend(extra.iter().map(|s| s.to_string()));
        args.extend(["--".into(), "python3".into(), "-u".into(), fake()]);
        let mut child = Command::new(BIN)
            .args(&args)
            .env("XDG_RUNTIME_DIR", rt)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).lines() {
                let Ok(l) = l else { break };
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    let _ = tx.send(v);
                }
            }
        });
        let stdin = child.stdin.take();
        C { child, stdin, rx }
    }
    fn send(&mut self, v: Value) {
        let s = self.stdin.as_mut().unwrap();
        writeln!(s, "{v}").unwrap();
        s.flush().unwrap();
    }
    fn recv(&self) -> Value {
        self.rx.recv_timeout(Duration::from_secs(10)).expect("timed out waiting for message")
    }
    fn none_within(&self, ms: u64) -> Option<Value> {
        self.rx.recv_timeout(Duration::from_millis(ms)).ok()
    }
    fn init(&mut self, id: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{"roots":{}},"clientInfo":{"name":"t","version":"0"}}}));
        let r = self.recv();
        self.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        r
    }
    fn call(&mut self, id: Value, name: &str, args: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}}));
        self.recv()
    }
    fn stats(&mut self, id: i64) -> Value {
        let r = self.call(json!(id), "stats", json!({}));
        serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    }
    fn close(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

fn status(rt: &PathBuf) -> Vec<Value> {
    let out = Command::new(BIN).args(["--status", "--json"]).env("XDG_RUNTIME_DIR", rt).output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

fn alive(pid: i64) -> bool {
    // zombies count as dead
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map(|s| !s.split(") ").nth(1).unwrap_or("").starts_with('Z'))
        .unwrap_or(false)
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn shares_one_server_remaps_ids_and_caches_initialize() {
    let rt = rt_dir("share");
    let mut a = C::new(&rt, &["--idle", "1"]);
    let mut b = C::new(&rt, &["--idle", "1"]);
    let ra = a.init(json!(1));
    let rb = b.init(json!(1));
    assert_eq!(ra["id"], json!(1));
    assert_eq!(rb["id"], json!(1));
    assert_eq!(ra["result"], rb["result"]);
    assert_eq!(ra["result"]["serverInfo"]["name"], "fake");

    // same client-side id from both clients, different payloads
    a.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo","arguments":{"who":"a"}}}));
    b.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo","arguments":{"who":"b"}}}));
    let (xa, xb) = (a.recv(), b.recv());
    assert_eq!(xa["id"], json!(2));
    assert_eq!(xb["id"], json!(2));
    assert!(xa["result"]["content"][0]["text"].as_str().unwrap().contains("\"a\""));
    assert!(xb["result"]["content"][0]["text"].as_str().unwrap().contains("\"b\""));

    // string ids survive the round trip too
    let r = a.call(json!("abc"), "echo", json!({"k":1}));
    assert_eq!(r["id"], json!("abc"));

    let sa = a.stats(10);
    let sb = b.stats(11);
    assert_eq!(sa["pid"], sb["pid"], "both clients must hit the same server process");
    assert_eq!(sa["initialize"], 1, "initialize forwarded once");
    assert_eq!(sa["initialized"], 1, "notifications/initialized forwarded once");
    let ids: Vec<i64> = sb["ids"].as_array().unwrap().iter().map(|v| v.as_i64().unwrap()).collect();
    let mut dedup = ids.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(ids.len(), dedup.len(), "upstream ids unique: {ids:?}");

    let st = status(&rt);
    assert_eq!(st.len(), 1);
    assert_eq!(st[0]["clients"].as_array().unwrap().len(), 2);
    assert_eq!(st[0]["init_cache_hits"], 1);

    // idle shutdown after the last client leaves
    let pid = sa["pid"].as_i64().unwrap();
    a.close();
    b.close();
    assert!(wait_until(8, || !alive(pid)), "server should exit after idle timeout");
    assert!(wait_until(3, || status(&rt).is_empty()), "daemon socket should be gone");
}

#[test]
fn broadcast_progress_and_server_requests_are_routed() {
    let rt = rt_dir("route");
    let mut a = C::new(&rt, &[]);
    let mut b = C::new(&rt, &[]);
    a.init(json!(1));
    b.init(json!(1));

    // list_changed goes to everyone
    let r = a.call(json!(5), "notify", json!({}));
    let (n_a, resp) = if r.get("method").is_some() { (r, a.recv()) } else { (a.recv(), r) };
    assert_eq!(n_a["method"], "notifications/tools/list_changed");
    assert_eq!(resp["id"], json!(5));
    assert_eq!(b.recv()["method"], "notifications/tools/list_changed");

    // progress goes only to the requester, with its own token
    b.send(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"progress","arguments":{},"_meta":{"progressToken":"tokB"}}}));
    for k in 0..3 {
        let p = b.recv();
        assert_eq!(p["method"], "notifications/progress");
        assert_eq!(p["params"]["progressToken"], "tokB");
        assert_eq!(p["params"]["progress"], k);
    }
    let done = b.recv();
    assert_eq!(done["id"], json!(6));
    assert!(done["result"]["content"][0]["text"].as_str().unwrap().starts_with("done:mcps-"));
    assert!(a.none_within(300).is_none(), "client A must not see B's progress");


    // late joiner B (cached initialize) made the server re-ask for roots
    assert_eq!(b.stats(30)["roots_changed"], 1);

    // roots/list fans out to every roots-capable client; the answer is the union
    a.send(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"ask_roots","arguments":{}}}));
    let (qa, qb) = (a.recv(), b.recv());
    assert_eq!(qa["method"], "roots/list");
    assert_eq!(qb["method"], "roots/list");
    a.send(json!({"jsonrpc":"2.0","id":qa["id"],"result":{"roots":[{"uri":"file:///a"},{"uri":"file:///shared"}]}}));
    b.send(json!({"jsonrpc":"2.0","id":qb["id"],"result":{"roots":[{"uri":"file:///b"},{"uri":"file:///shared"}]}}));
    let res = a.recv();
    assert_eq!(res["id"], json!(7));
    let t = res["result"]["content"][0]["text"].as_str().unwrap();
    assert!(t.contains("file:///a") && t.contains("file:///b"), "{t}");
    assert_eq!(t.matches("file:///shared").count(), 1, "{t}");

    // a client without the roots capability never gets roots/list: it goes to one that has it
    let mut c = C::new(&rt, &[]);
    c.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"noroots","version":"0"}}}));
    c.recv();
    b.close();
    std::thread::sleep(Duration::from_millis(200));
    c.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ask_roots","arguments":{}}}));
    let q = a.recv();
    assert_eq!(q["method"], "roots/list");
    a.send(json!({"jsonrpc":"2.0","id":q["id"],"result":{"roots":[{"uri":"file:///only-a"}]}}));
    let r = c.recv();
    assert_eq!(r["id"], json!(2));
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("only-a"));
    let mut b = c; // keep the rest of the test using a second live client

    // client cancels -> upstream sees its upstream id
    a.send(json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"hang","arguments":{}}}));
    std::thread::sleep(Duration::from_millis(100));
    a.send(json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":8}}));
    std::thread::sleep(Duration::from_millis(100));
    // disconnect with a request in flight -> daemon cancels it upstream
    a.send(json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"hang","arguments":{}}}));
    std::thread::sleep(Duration::from_millis(100));
    a.close();
    assert!(wait_until(5, || status(&rt)[0]["clients"].as_array().unwrap().len() == 1));
    let s = b.stats(20);
    assert_eq!(s["cancelled"].as_array().unwrap().len(), 2, "{s}");
    let _ = Command::new(BIN).args(["--stop", "all"]).env("XDG_RUNTIME_DIR", &rt).status();
    b.close();
}

#[test]
fn upstream_crash_errors_inflight_and_respawns() {
    let rt = rt_dir("crash");
    let mut a = C::new(&rt, &[]);
    let mut b = C::new(&rt, &[]);
    a.init(json!(1));
    b.init(json!(1));
    let pid1 = a.stats(2)["pid"].as_i64().unwrap();
    b.send(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"hang","arguments":{}}}));
    std::thread::sleep(Duration::from_millis(100));
    let r = a.call(json!(4), "die", json!({}));
    assert_eq!(r["id"], json!(4));
    assert!(r["error"]["message"].as_str().unwrap().contains("upstream"), "{r}");
    let rb = b.recv();
    assert_eq!(rb["id"], json!(3));
    assert!(rb.get("error").is_some());
    // Both proxies reconnect, a fresh server is spawned and re-initialized transparently
    std::thread::sleep(Duration::from_millis(500));
    let s = a.stats(5);
    let s2 = b.stats(6);
    assert_ne!(s["pid"].as_i64().unwrap(), pid1);
    assert_eq!(s["pid"], s2["pid"]);
    assert_eq!(s2["initialize"], 1);
    let _ = Command::new(BIN).args(["--stop", "all"]).env("XDG_RUNTIME_DIR", &rt).status();
    a.close();
    b.close();
}

#[test]
fn concurrent_startup_race_spawns_one_daemon() {
    let rt = rt_dir("race");
    let mut cs: Vec<C> = (0..6).map(|_| C::new(&rt, &[])).collect();
    let mut pids = vec![];
    for (i, c) in cs.iter_mut().enumerate() {
        c.init(json!(i));
        pids.push(c.stats(100 + i as i64)["pid"].as_i64().unwrap());
    }
    pids.dedup();
    assert_eq!(pids.len(), 1, "{pids:?}");
    assert_eq!(status(&rt).len(), 1);
    let _ = Command::new(BIN).args(["--stop", "all"]).env("XDG_RUNTIME_DIR", &rt).status();
    for c in cs {
        c.close();
    }
}
