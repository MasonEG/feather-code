//! Session-owned stdio clients for Chat Completions. The agent thread serializes
//! calls. Only the small status snapshot is shared with the inspector.
use crate::{
    backends::{extract_images, StartOpts},
    platform,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub summary: String,
    pub failed: bool,
    pub details: String,
}

enum State {
    Starting,
    Ready { tools: usize, pid: u32 },
    Failed(String),
}

#[derive(Default)]
pub struct Pool {
    clients: Mutex<BTreeMap<String, Client>>,
    state: Mutex<BTreeMap<String, State>>,
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

impl Pool {
    pub fn status(&self, servers: &[Value]) -> Status {
        // Poll only when no RPC is using the pool. Never wait on a server in the UI.
        if let Ok(mut clients) = self.clients.try_lock() {
            clients.retain(|name, c| {
                if matches!(c.child.try_wait(), Ok(Some(_))) {
                    self.state
                        .lock()
                        .unwrap()
                        .insert(name.clone(), State::Failed("exited".into()));
                    false
                } else {
                    true
                }
            });
        }
        let state = self.state.lock().unwrap();
        let (mut ready, mut failed) = (0, 0);
        let mut lines = Vec::new();
        for name in servers.iter().filter_map(|s| s["name"].as_str()) {
            let detail = match state.get(name) {
                Some(State::Ready { tools, .. }) => {
                    ready += 1;
                    format!("● {name} · {tools} tools")
                }
                Some(State::Failed(reason)) => {
                    failed += 1;
                    format!("× {name} · {reason}")
                }
                Some(State::Starting) => format!("○ {name} · starting"),
                None => format!("○ {name} · idle"),
            };
            lines.push(detail);
        }
        let total = lines.len();
        let summary = if failed > 0 {
            format!("× {failed} failed · {ready} ready")
        } else if ready > 0 {
            format!("● {ready}/{total} ready")
        } else if total > 0 {
            format!("○ {total} configured")
        } else {
            "None".into()
        };
        Status {
            summary,
            failed: failed > 0,
            details: lines.join("\n"),
        }
    }
    pub fn pids(&self) -> Vec<u32> {
        self.state
            .lock()
            .unwrap()
            .values()
            .filter_map(|v| match v {
                State::Ready { pid, .. } => Some(*pid),
                _ => None,
            })
            .collect()
    }
    pub fn stop(&self) {
        self.clients.lock().unwrap().clear();
        self.state.lock().unwrap().clear();
    }
    pub fn discover(&self, opts: &StartOpts, cancel: &AtomicBool) -> Vec<Value> {
        let mut clients = self.clients.lock().unwrap();
        let mut tools = Vec::new();
        for s in &opts.mcp_servers {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let Some(n) = s["name"].as_str() else {
                continue;
            };
            if clients
                .get_mut(n)
                .is_some_and(|c| matches!(c.child.try_wait(), Ok(Some(_))))
            {
                clients.remove(n);
            }
            if !clients.contains_key(n) {
                self.state.lock().unwrap().insert(n.into(), State::Starting);
                match Client::start(s, n, &opts.cwd, cancel) {
                    Ok(c) => {
                        clients.insert(n.into(), c);
                    }
                    Err(e) => {
                        self.state
                            .lock()
                            .unwrap()
                            .insert(n.into(), State::Failed(e));
                        continue;
                    }
                }
            }
            let c = &clients[n];
            let before = tools.len();
            tools.extend(
                c.tools
                    .values()
                    .filter(|t| allowed(opts, &t["function"]["name"]))
                    .cloned(),
            );
            self.state.lock().unwrap().insert(
                n.into(),
                State::Ready {
                    tools: tools.len() - before,
                    pid: c.child.id(),
                },
            );
        }
        tools
    }
    pub fn call(
        &self,
        name: &str,
        input: &Value,
        cancel: &AtomicBool,
    ) -> (String, bool, Vec<Value>) {
        let mut clients = self.clients.lock().unwrap();
        let Some((server, c)) = clients.iter_mut().find(|(_, c)| c.tools.contains_key(name)) else {
            return ("MCP tool unavailable".into(), true, vec![]);
        };
        let server = server.clone();
        let raw = name
            .strip_prefix(&format!("mcp__{server}__"))
            .expect("registered tool");
        let res = c.rpc(
            "tools/call",
            json!({"name":raw,"arguments":input}),
            cancel,
            Duration::from_secs(120),
        );
        match res {
            Err(e) => {
                clients.remove(&server);
                self.state
                    .lock()
                    .unwrap()
                    .insert(server, State::Failed(e.clone()));
                (e, true, vec![])
            }
            Ok(v) => {
                let mut parts: Vec<String> = v["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| {
                        x["text"]
                            .as_str()
                            .or_else(|| x["resource"]["text"].as_str())
                            .map(str::to_owned)
                    })
                    .collect();
                if !v["structuredContent"].is_null() {
                    parts.push(v["structuredContent"].to_string());
                }
                let images = extract_images(&v["content"]);
                for image in &images {
                    parts.push(format!("Image saved at {}", image["path"]));
                }
                (parts.join("\n"), v["isError"] == true, images)
            }
        }
    }
}

fn allowed(opts: &StartOpts, v: &Value) -> bool {
    let Some(name) = v.as_str() else { return false };
    let Some((server, _)) = name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) else {
        return false;
    };
    let whole = format!("mcp__{server}");
    let hits = |list: &[String]| list.iter().any(|x| x == name || x == &whole);
    !hits(&opts.disallowed_tools) && (opts.tools.is_empty() || hits(&opts.tools))
}

struct Client {
    child: Child,
    requests: mpsc::Sender<Value>,
    replies: mpsc::Receiver<Value>,
    next: u64,
    tools: BTreeMap<String, Value>,
}

impl Drop for Client {
    fn drop(&mut self) {
        let pid = self.child.id();
        if matches!(self.child.try_wait(), Ok(None)) {
            platform::signal_group(pid, 9);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        platform::release_group(pid);
    }
}

impl Client {
    fn start(s: &Value, n: &str, cwd: &str, cancel: &AtomicBool) -> Result<Self, String> {
        if !valid(n) || n.contains("__") {
            return Err("unsupported server name".into());
        }
        let mut cmd = platform::command(s["command"].as_str().ok_or("requires stdio")?);
        cmd.args(
            s["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
        for e in s["env"].as_array().into_iter().flatten() {
            cmd.env(
                e["name"].as_str().ok_or("invalid env")?,
                e["value"].as_str().ok_or("invalid env")?,
            );
        }
        if !cwd.is_empty() {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        platform::own_group(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        platform::adopt_group(&child);
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (requests, rx) = mpsc::channel::<Value>();
        let (tx, replies) = mpsc::sync_channel(1);
        // Blocking pipe I/O stays off the caller so a silent server can be
        // stopped even when it has stopped reading stdin.
        std::thread::spawn(move || {
            while let Ok(msg) = rx.recv() {
                if writeln!(input, "{msg}").is_err() {
                    break;
                }
                if msg.get("id").is_none() {
                    continue;
                }
                loop {
                    let mut line = Vec::new();
                    if output
                        .by_ref()
                        .take(16 * 1024 * 1024)
                        .read_until(b'\n', &mut line)
                        .is_err()
                        || line.last() != Some(&b'\n')
                    {
                        return;
                    }
                    let Ok(v) = serde_json::from_slice::<Value>(&line) else {
                        return;
                    };
                    if let Some(method) = v["method"].as_str() {
                        if let Some(id) = v.get("id") {
                            let reply = if method == "ping" {
                                json!({"jsonrpc":"2.0","id":id,"result":{}})
                            } else {
                                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Unsupported request"}})
                            };
                            if writeln!(input, "{reply}").is_err() {
                                return;
                            }
                        }
                    } else if v["id"] == msg["id"] {
                        if tx.send(v).is_err() {
                            return;
                        }
                        break;
                    }
                }
            }
        });
        let mut c = Self {
            child,
            requests,
            replies,
            next: 0,
            tools: BTreeMap::new(),
        };
        let hello = json!({
            "protocolVersion":"2025-06-18",
            "capabilities":{},
            "clientInfo":{"name":"feather-code","version":env!("CARGO_PKG_VERSION")}
        });
        let init = c.rpc("initialize", hello, cancel, Duration::from_secs(15))?;
        if init["capabilities"]["tools"].is_null() {
            return Err("no tools capability".into());
        }
        c.requests
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .map_err(|_| "closed")?;
        let mut params = json!({});
        let mut incompatible = 0;
        for _ in 0..16 {
            let page = c.rpc("tools/list", params, cancel, Duration::from_secs(10))?;
            for t in page["tools"].as_array().ok_or("invalid tool list")? {
                let Some(raw) = t["name"].as_str() else {
                    continue;
                };
                let name = format!("mcp__{n}__{raw}");
                if !valid(raw) || name.len() > 64 || !t["inputSchema"].is_object() {
                    incompatible += 1;
                    continue;
                }
                let function = json!({
                    "name":name,
                    "description":t["description"].as_str().unwrap_or(raw),
                    "parameters":t["inputSchema"]
                });
                c.tools
                    .insert(name, json!({"type":"function","function":function}));
            }
            let Some(next) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                if c.tools.is_empty() && incompatible > 0 {
                    return Err("no compatible tool names or schemas".into());
                }
                return Ok(c);
            };
            params = json!({"cursor":next});
        }
        Err("too many tool pages".into())
    }
    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Value, String> {
        self.next += 1;
        if cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        self.requests
            .send(json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params}))
            .map_err(|_| "closed")?;
        let start = Instant::now();
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            if start.elapsed() >= timeout {
                return Err(format!("{method} timed out"));
            }
            match self.replies.recv_timeout(Duration::from_millis(50)) {
                Ok(mut v) => {
                    return v
                        .get_mut("result")
                        .map(Value::take)
                        .ok_or_else(|| format!("{method} failed"))
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("server disconnected".into())
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_applies_to_server_and_tool() {
        let name = json!("mcp__docs__read");
        let mut opts = StartOpts {
            tools: vec!["mcp__docs".into()],
            ..Default::default()
        };
        assert!(allowed(&opts, &name));
        assert!(!allowed(&opts, &json!("mcp__other__read")));
        opts.disallowed_tools.push("mcp__docs__read".into());
        assert!(!allowed(&opts, &name));
        opts.tools = vec!["mcp__docs__read".into()];
        opts.disallowed_tools = vec!["mcp__docs".into()];
        assert!(!allowed(&opts, &name));
    }

    #[test]
    fn cancelling_a_hung_handshake_releases_the_server() {
        let cancel = AtomicBool::new(false);
        let pool = Pool::default();
        let opts = StartOpts {
            mcp_servers: vec![
                json!({"name":"missing","command":"/does/not/exist"}),
                json!({"name":"silent","command":"python3","args":["-c","import time; time.sleep(30)"]}),
            ],
            ..Default::default()
        };
        let start = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(150));
                cancel.store(true, Ordering::Release);
            });
            assert!(pool.discover(&opts, &cancel).is_empty());
        });
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(pool.pids().is_empty());
        let status = pool.status(&opts.mcp_servers);
        assert!(status.failed);
        assert!(status.details.contains("cancelled"));
    }
}
