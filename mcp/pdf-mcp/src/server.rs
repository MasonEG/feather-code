//! MCP protocol handling and the server-pdf tools.

use crate::fetch::{read_pdf_range, RangeSource};
use crate::json::{self, js_display, js_num, js_round, num, text, tool_error, truthy};
use crate::util::*;
use crate::validate;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub static APP_HTML: &[u8] = include_bytes!("../assets/mcp-app.html");
static TOOLS_LIST: &str = include_str!("../assets/tools_list.json");
pub const RESOURCE_URI: &str = "ui://pdf-viewer/mcp-app.html";
const MIME: &str = "text/html;profile=mcp-app";
const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &[
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

const COMMAND_TTL: Duration = Duration::from_millis(60_000);
const SWEEP_INTERVAL: Duration = Duration::from_millis(30_000);
const POLL_BATCH_WAIT: Duration = Duration::from_millis(200);
const LONG_POLL_TIMEOUT: Duration = Duration::from_millis(30_000);
const GET_PAGES_TIMEOUT: Duration = Duration::from_millis(45_000);
const VIEWER_FIRST_POLL_GRACE_MS: u64 = 8000;
const REQUEST_TIMEOUT: Duration = Duration::from_millis(60_000);

pub static DEBUG: AtomicBool = AtomicBool::new(false);
pub static SPLIT: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub struct State {
    pub allowed_files: Vec<String>,
    pub allowed_dirs: Vec<String>,
    pub cli_files: Vec<String>,
    pub allow_uploads_root: bool,
    command_queues: HashMap<String, Vec<Value>>,
    poll_waiters: HashMap<String, u64>,
    woken: HashSet<u64>,
    views_polled: HashSet<String>,
    view_source_paths: HashMap<String, String>,
    view_field_names: HashMap<String, Vec<String>>,
    view_last_activity: Vec<(String, Instant)>,
    pending_pages: HashMap<String, Option<Result<Value, String>>>,
    pending_saves: HashMap<String, Option<Result<String, String>>>,
    pending_states: HashMap<String, Option<Result<String, String>>>,
    client_caps: Option<Value>,
    cancelled: HashSet<String>,
    outgoing: HashMap<u64, Option<Value>>,
    next_waiter: u64,
    timer_kick: bool,
}

pub static STATE: Mutex<Option<State>> = Mutex::new(None);
pub static CV: Condvar = Condvar::new();
static OUT: Mutex<()> = Mutex::new(());
static NEXT_OUT_ID: AtomicU64 = AtomicU64::new(0);
pub static ACTIVE: AtomicU64 = AtomicU64::new(0);
/// stdin reached EOF: like the SDK's closed stdio transport, drop all output.
pub static CLOSED: AtomicBool = AtomicBool::new(false);

pub struct Guard<'a>(MutexGuard<'a, Option<State>>);
impl std::ops::Deref for Guard<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        self.0.as_ref().expect("state")
    }
}
impl std::ops::DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut State {
        self.0.as_mut().expect("state")
    }
}

pub fn st() -> Guard<'static> {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        *g = Some(State::default());
    }
    Guard(g)
}

fn wait_timeout<'a>(g: Guard<'a>, d: Duration) -> Guard<'a> {
    let (g2, _) = CV.wait_timeout(g.0, d).unwrap_or_else(|e| e.into_inner());
    Guard(g2)
}

pub fn wake_timer() {
    let mut s = st();
    s.timer_kick = true;
    drop(s);
    CV.notify_all();
}

fn log(msg: &str) {
    let _ = writeln!(std::io::stderr(), "{}", msg);
}

// ------------------------------------------------------------------ output

pub fn send(v: &Value) {
    if CLOSED.load(Ordering::SeqCst) {
        return;
    }
    let line = json::to_string(v);
    let _g = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = std::io::stdout().lock();
    let _ = o.write_all(line.as_bytes());
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

fn send_raw(parts: &[&[u8]]) {
    if CLOSED.load(Ordering::SeqCst) {
        return;
    }
    let _g = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = std::io::stdout().lock();
    for p in parts {
        let _ = o.write_all(p);
    }
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

fn id_key(id: &Value) -> String {
    json::to_string(id)
}

fn respond(id: &Value, result: Value) {
    let key = id_key(id);
    if st().cancelled.remove(&key) {
        return;
    }
    send(&obj! { "result" => result, "jsonrpc" => "2.0", "id" => id.clone() });
}

fn respond_err(id: &Value, code: i64, msg: &str, data: Option<Value>) {
    let key = id_key(id);
    if st().cancelled.remove(&key) {
        return;
    }
    let mut e = Map::new();
    e.insert("code".into(), Value::from(code));
    e.insert("message".into(), Value::String(msg.into()));
    if let Some(d) = data {
        e.insert("data".into(), d);
    }
    send(&obj! { "jsonrpc" => "2.0", "id" => id.clone(), "error" => Value::Object(e) });
}

fn is_cancelled(key: &str) -> bool {
    st().cancelled.contains(key)
}

/// Server -> client request, waiting for the response like the SDK (60 s).
fn client_request(method: &str, params: Option<Value>) -> Result<Value, String> {
    let id = NEXT_OUT_ID.fetch_add(1, Ordering::SeqCst);
    st().outgoing.insert(id, None);
    let mut m = Map::new();
    m.insert("method".into(), Value::String(method.into()));
    if let Some(p) = params {
        m.insert("params".into(), p);
    }
    m.insert("jsonrpc".into(), Value::String("2.0".into()));
    m.insert("id".into(), Value::from(id));
    send(&Value::Object(m));
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut g = st();
    loop {
        if let Some(Some(_)) = g.outgoing.get(&id) {
            let r = g.outgoing.remove(&id).flatten().unwrap_or(Value::Null);
            drop(g);
            if let Some(e) = r.get("error") {
                return Err(e
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("error")
                    .to_string());
            }
            return Ok(r.get("result").cloned().unwrap_or(Value::Null));
        }
        if CLOSED.load(Ordering::SeqCst) {
            g.outgoing.remove(&id);
            return Err("Connection closed".into());
        }
        let now = Instant::now();
        if now >= deadline {
            g.outgoing.remove(&id);
            drop(g);
            send(&obj! {
                "jsonrpc" => "2.0",
                "method" => "notifications/cancelled",
                "params" => obj! { "requestId" => Value::from(id), "reason" => "SdkError: Request timed out" },
            });
            return Err("Request timed out".into());
        }
        g = wait_timeout(g, deadline - now);
    }
}

// ------------------------------------------------------------------ dispatch

pub fn handle_line(line: &str) {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return respond_err(&Value::Null, -32700, "Parse error", None),
    };
    let m = match msg.as_object() {
        Some(m) => m,
        None => return,
    };
    if m.get("jsonrpc").and_then(|v| v.as_str()) != Some("2.0") {
        return;
    }
    let method = m.get("method").and_then(|v| v.as_str());
    let id = m.get("id").cloned();
    let valid_id = matches!(&id, Some(Value::String(_)) | Some(Value::Number(_)));
    match (method, valid_id) {
        (Some(method), true) => {
            let id = id.unwrap_or(Value::Null);
            let params = m.get("params").cloned();
            handle_request(method.to_string(), id, params);
        }
        (Some(method), false) if id.is_none() => handle_notification(method, m.get("params")),
        (None, true) => {
            // response to one of our requests
            if let Some(Value::Number(n)) = &id {
                if let Some(n) = n.as_u64() {
                    let mut g = st();
                    if let std::collections::hash_map::Entry::Occupied(mut e) = g.outgoing.entry(n)
                    {
                        e.insert(Some(msg.clone()));
                        drop(g);
                        CV.notify_all();
                    }
                }
            }
        }
        _ => {}
    }
}

fn handle_notification(method: &str, params: Option<&Value>) {
    match method {
        "notifications/initialized" | "notifications/roots/list_changed" => {
            spawn(refresh_roots);
        }
        "notifications/cancelled" => {
            if let Some(rid) = params.and_then(|p| p.get("requestId")) {
                st().cancelled.insert(id_key(rid));
                CV.notify_all();
            }
        }
        _ => {}
    }
}

fn spawn<F: FnOnce() + Send + 'static>(f: F) {
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    let r = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || {
            f();
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        });
    if r.is_err() {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

fn params_issue(path: &[&str], expected: &str, v: Option<&Value>) -> validate::Issue {
    validate::Issue {
        path: path.iter().map(|s| s.to_string()).collect(),
        message: format!(
            "Invalid input: expected {}, received {}",
            expected,
            validate::parsed_type(v)
        ),
        code: "invalid_type",
        expected: Some(expected.into()),
    }
}

fn is_record(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

fn handle_request(method: String, id: Value, params: Option<Value>) {
    match method.as_str() {
        "initialize" => {
            let p = params.as_ref();
            let mut issues = Vec::new();
            if !is_record(p) {
                issues.push(params_issue(&["params"], "object", p));
            } else {
                let pv = p.and_then(|p| p.get("protocolVersion"));
                if !matches!(pv, Some(Value::String(_))) {
                    issues.push(params_issue(&["params", "protocolVersion"], "string", pv));
                }
                let caps = p.and_then(|p| p.get("capabilities"));
                if !is_record(caps) {
                    issues.push(params_issue(&["params", "capabilities"], "object", caps));
                }
                let ci = p.and_then(|p| p.get("clientInfo"));
                if !is_record(ci) {
                    issues.push(params_issue(&["params", "clientInfo"], "object", ci));
                } else {
                    let n = ci.and_then(|c| c.get("name"));
                    if !matches!(n, Some(Value::String(_))) {
                        issues.push(params_issue(&["params", "clientInfo", "name"], "string", n));
                    }
                    let v = ci.and_then(|c| c.get("version"));
                    if !matches!(v, Some(Value::String(_))) {
                        issues.push(params_issue(
                            &["params", "clientInfo", "version"],
                            "string",
                            v,
                        ));
                    }
                }
            }
            if !issues.is_empty() {
                return respond_err(&id, -32603, &validate::issues_json(&issues), None);
            }
            let p = params.unwrap_or(Value::Null);
            let requested = p
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            st().client_caps = p.get("capabilities").cloned();
            let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL_VERSION
            };
            respond(
                &id,
                obj! {
                    "protocolVersion" => version,
                    "capabilities" => obj! {
                        "tools" => obj! { "listChanged" => true },
                        "resources" => obj! { "listChanged" => true },
                    },
                    "serverInfo" => obj! { "name" => "PDF Server", "version" => "2.0.0" },
                },
            );
        }
        "ping" => respond(&id, obj! {}),
        "tools/list" => {
            if st().cancelled.remove(&id_key(&id)) {
                return;
            }
            let idj = json::to_string(&id);
            send_raw(&[
                b"{\"result\":",
                TOOLS_LIST.as_bytes(),
                b",\"jsonrpc\":\"2.0\",\"id\":",
                idj.as_bytes(),
                b"}",
            ]);
        }
        "resources/list" => respond(
            &id,
            obj! { "resources" => vec![obj! { "uri" => RESOURCE_URI, "name" => RESOURCE_URI, "mimeType" => MIME }] },
        ),
        "resources/templates/list" => {
            respond(&id, obj! { "resourceTemplates" => Vec::<Value>::new() })
        }
        "resources/read" => {
            let p = params.as_ref();
            let uri = p.and_then(|p| p.get("uri"));
            if !is_record(p) {
                return respond_err(
                    &id,
                    -32603,
                    &validate::issues_json(&[params_issue(&["params"], "object", p)]),
                    None,
                );
            }
            let uri = match uri {
                Some(Value::String(u)) => u.clone(),
                other => {
                    return respond_err(
                        &id,
                        -32603,
                        &validate::issues_json(&[params_issue(
                            &["params", "uri"],
                            "string",
                            other,
                        )]),
                        None,
                    )
                }
            };
            spawn(move || read_resource(id, uri));
        }
        "tools/call" => {
            let p = params.clone();
            let pr = p.as_ref();
            let mut issues = Vec::new();
            if !is_record(pr) {
                issues.push(params_issue(&["params"], "object", pr));
            } else {
                let n = pr.and_then(|p| p.get("name"));
                if !matches!(n, Some(Value::String(_))) {
                    issues.push(params_issue(&["params", "name"], "string", n));
                }
                let a = pr.and_then(|p| p.get("arguments"));
                if a.is_some() && !is_record(a) {
                    issues.push(params_issue(&["params", "arguments"], "record", a));
                }
            }
            if !issues.is_empty() {
                return respond_err(
                    &id,
                    -32602,
                    &format!(
                        "Invalid tools/call request: {}",
                        validate::issues_json(&issues)
                    ),
                    None,
                );
            }
            let p = p.unwrap_or(Value::Null);
            let name = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = p.get("arguments").cloned();
            if validate::tool_schema(&name).is_none() {
                return respond_err(&id, -32602, &format!("Tool {} not found", name), None);
            }
            spawn(move || {
                let key = id_key(&id);
                let result = call_tool(&name, args, &key);
                respond(&id, result);
            });
        }
        _ => respond_err(&id, -32601, "Method not found", None),
    }
}

fn read_resource(id: Value, uri: String) {
    let parsed = parse_url(&uri);
    if parsed.is_none() {
        return respond_err(
            &id,
            -32602,
            &format!("Resource URI {} is invalid", uri),
            Some(obj! { "uri" => uri.as_str(), "reason" => "invalid_uri" }),
        );
    }
    // URL.toString() normalisation for this scheme: only the scheme is lower-cased.
    let norm = match uri.find(':') {
        Some(i) => format!("{}{}", uri[..i].to_ascii_lowercase(), &uri[i..]),
        None => uri.clone(),
    };
    if norm != RESOURCE_URI {
        return respond_err(
            &id,
            -32602,
            &format!("Resource not found: {}", uri),
            Some(obj! { "uri" => uri.as_str() }),
        );
    }
    if st().cancelled.remove(&id_key(&id)) || CLOSED.load(Ordering::SeqCst) {
        return;
    }
    let html = std::str::from_utf8(APP_HTML).unwrap_or("");
    let idj = json::to_string(&id);
    let prefix = format!(
        "{{\"result\":{{\"contents\":[{{\"uri\":\"{}\",\"mimeType\":\"{}\",\"text\":\"",
        RESOURCE_URI, MIME
    );
    let suffix = format!(
        "\",\"_meta\":{{\"ui\":{{\"permissions\":{{\"clipboardWrite\":{{}}}},\"csp\":{{\"connectDomains\":[\"https://unpkg.com\"],\"resourceDomains\":[\"https://unpkg.com\"]}}}}}}}}]}},\"jsonrpc\":\"2.0\",\"id\":{}}}",
        idj
    );
    let _g = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let mut o = std::io::BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
    let _ = o.write_all(prefix.as_bytes());
    if SPLIT.load(Ordering::Relaxed) {
        match find_head_tag(html) {
            Some(end) => {
                let _ = json::write_str_body(&mut o, &html[..end]);
                let _ = json::write_str_body(
                    &mut o,
                    "\n    <script>globalThis.PDF_APP_CONFIG = { splitAppTools: true };</script>",
                );
                let _ = json::write_str_body(&mut o, &html[end..]);
            }
            None => {
                log("[pdf-server] --split-app-tools: no <head> tag found in the view HTML; falling back to the single interact app tool");
                let _ = json::write_str_body(&mut o, html);
            }
        }
    } else {
        let _ = json::write_str_body(&mut o, html);
    }
    let _ = o.write_all(suffix.as_bytes());
    let _ = o.write_all(b"\n");
    let _ = o.flush();
}

/// End offset of the first match of /<head(\s[^>]*)?>/i.
fn find_head_tag(html: &str) -> Option<usize> {
    let b = html.as_bytes();
    let mut i = 0;
    while i + 5 <= b.len() {
        if b[i] == b'<' && b[i + 1..i + 5].eq_ignore_ascii_case(b"head") {
            let j = i + 5;
            if j < b.len() && b[j] == b'>' {
                return Some(j + 1);
            }
            if j < b.len() && matches!(b[j], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                if let Some(k) = b[j..].iter().position(|&c| c == b'>') {
                    return Some(j + k + 1);
                }
            }
        }
        i += 1;
    }
    None
}

// ------------------------------------------------------------------ roots

fn refresh_roots() {
    let has_roots = truthy(st().client_caps.as_ref().and_then(|c| c.get("roots")));
    if !has_roots {
        return;
    }
    let res = client_request("roots/list", None);
    let result = match res {
        Ok(r) => r,
        Err(e) => {
            log(&format!("[pdf-server] Failed to list roots: {}", e));
            return;
        }
    };
    let roots = match result.get("roots").and_then(|r| r.as_array()) {
        Some(r) => r.clone(),
        None => {
            log("[pdf-server] Failed to list roots: Invalid result for roots/list");
            return;
        }
    };
    let valid = roots.iter().all(|r| {
        matches!(r.get("uri"), Some(Value::String(u)) if u.starts_with("file://"))
            && matches!(r.get("name"), None | Some(Value::String(_)))
    });
    if !valid {
        log("[pdf-server] Failed to list roots: Invalid result for roots/list");
        return;
    }
    let mut g = st();
    g.allowed_dirs.clear();
    for r in roots {
        let uri = r.get("uri").and_then(|u| u.as_str()).unwrap_or("");
        if !is_file_url(uri) {
            continue;
        }
        let dir = match file_url_to_path(uri) {
            Ok(d) => d,
            Err(e) => {
                log(&format!("[pdf-server] Failed to list roots: {}", e));
                return;
            }
        };
        let resolved = path_resolve(&dir);
        if let Ok(md) = std::fs::metadata(&resolved) {
            if md.is_file() {
                log(&format!(
                    "[pdf-server] Root is a file, not a directory (skipped): {}",
                    resolved
                ));
                if !g.allowed_files.contains(&resolved) {
                    g.allowed_files.push(resolved);
                }
            } else if md.is_dir() {
                if !g.allowed_dirs.contains(&resolved) {
                    g.allowed_dirs.push(resolved.clone());
                }
                log(&format!(
                    "[pdf-server] Root directory allowed: {}",
                    resolved
                ));
            }
        }
    }
}

// ------------------------------------------------------------------ views

fn touch_view(s: &mut State, uuid: &str) {
    let now = Instant::now();
    if let Some(e) = s.view_last_activity.iter_mut().find(|(k, _)| k == uuid) {
        e.1 = now;
    } else {
        s.view_last_activity.push((uuid.to_string(), now));
    }
}

pub fn enqueue_command(uuid: &str, cmd: Value) {
    let mut s = st();
    s.command_queues
        .entry(uuid.to_string())
        .or_default()
        .push(cmd);
    touch_view(&mut s, uuid);
    if let Some(w) = s.poll_waiters.remove(uuid) {
        s.woken.insert(w);
    }
    drop(s);
    CV.notify_all();
}

fn dequeue_commands(s: &mut State, uuid: &str) -> Vec<Value> {
    touch_view(s, uuid);
    s.command_queues.remove(uuid).unwrap_or_default()
}

fn prune_stale_queues() {
    let mut s = st();
    let now = Instant::now();
    let stale: Vec<String> = s
        .view_last_activity
        .iter()
        .filter(|(_, t)| now.duration_since(*t) > COMMAND_TTL)
        .map(|(k, _)| k.clone())
        .collect();
    for u in &stale {
        s.view_last_activity.retain(|(k, _)| k != u);
        s.command_queues.remove(u);
        s.view_field_names.remove(u);
        s.views_polled.remove(u);
        s.view_source_paths.remove(u);
    }
    drop(s);
    for u in stale {
        crate::watch::stop_file_watch(&u);
    }
}

/// Sweep timer (30 s) + remote-cache expiry.
pub fn timer_thread() {
    let mut next_sweep = Instant::now() + SWEEP_INTERVAL;
    loop {
        let cache_next = crate::fetch::expire_cache();
        let now = Instant::now();
        if now >= next_sweep {
            prune_stale_queues();
            next_sweep += SWEEP_INTERVAL;
            continue;
        }
        let mut until = next_sweep;
        if let Some(c) = cache_next {
            until = until.min(c);
        }
        let mut g = st();
        g.timer_kick = false;
        let d = until.saturating_duration_since(Instant::now());
        let mut g = wait_timeout(g, d);
        while !g.timer_kick && Instant::now() < until {
            let d = until.saturating_duration_since(Instant::now());
            g = wait_timeout(g, d);
        }
    }
}

fn is_writable_path(s: &State, resolved: &str) -> bool {
    crate::paths::write_target(s, resolved).is_some()
}

/// Check again at write time (links may have changed since) and replace atomically.
fn write_checked(resolved: &str, bytes: &[u8]) -> Result<(), String> {
    let target = crate::paths::write_target(&st(), resolved)
        .ok_or_else(|| format!("refused: {} leads outside the writable roots", resolved))?;
    crate::paths::atomic_write(&target, bytes).map_err(|e| node_err(&e, "open", Some(resolved)))
}

/// `validateUrl`; `Err(Err(msg))` = thrown (URIError).
fn validate_url(url: &str) -> Result<Result<(), String>, String> {
    if is_file_url(url) || is_local_path(url) {
        let file_path = if is_file_url(url) {
            file_url_to_path(url)?
        } else {
            decode_uri_component(url)?
        };
        let resolved = path_resolve(&file_path);
        let (target, dirs) = {
            let s = st();
            (
                crate::paths::read_target(&s, &resolved),
                s.allowed_dirs.clone(),
            )
        };
        if let Some(real) = target {
            if !real.exists() {
                return Ok(Err(format!("File not found: {}", resolved)));
            }
            return Ok(Ok(()));
        }
        log(&format!(
            "[pdf-server] Local file not in allowed list: {}\n  Allowed dirs: {}",
            resolved,
            dirs.join(", ")
        ));
        return Ok(Err(format!(
            "Local file not in allowed list: {}\nAllowed directories: {}",
            resolved,
            dirs.join(", ")
        )));
    }
    match parse_url(url) {
        Some(p) => {
            if p.protocol == "https:" {
                return Ok(Ok(()));
            }
            if std::env::var("PDF_SERVER_ALLOW_LOOPBACK_HTTP")
                .map(|v| !v.is_empty())
                .unwrap_or(false)
                && p.protocol == "http:"
                && (p.hostname == "127.0.0.1" || p.hostname == "localhost" || p.hostname == "[::1]")
            {
                return Ok(Ok(()));
            }
            Ok(Err(format!("Only HTTPS URLs are allowed: {}", url)))
        }
        None => Ok(Err(format!("Invalid URL: {}", url))),
    }
}

// ------------------------------------------------------------------ tools

/// Outcome of a handler: a result object, or a thrown error message (the SDK
/// turns those into `{content:[{type:text,text:msg}], isError:true}`).
type ToolResult = Result<Value, String>;

fn call_tool(name: &str, args: Option<Value>, req_key: &str) -> Value {
    let schema = match validate::tool_schema(name) {
        Some(s) => s,
        None => return tool_error(format!("Tool {} not found", name)),
    };
    let input = args.unwrap_or_else(|| obj! {});
    let parsed = match validate::run(&schema, Some(&input)) {
        Ok(v) => v,
        Err(issues) => {
            return tool_error(format!(
                "Input validation error: Invalid arguments for tool {}: {}",
                name,
                validate::format_sdk(&issues)
            ))
        }
    };
    let r = match name {
        "list_pdfs" => Ok(list_pdfs()),
        "read_pdf_bytes" => read_pdf_bytes(&parsed),
        "display_pdf" => display_pdf(&parsed),
        "interact" => interact(&parsed, req_key),
        "submit_page_data" => Ok(submit_page_data(&parsed)),
        "submit_save_data" => Ok(submit_save_data(&parsed)),
        "submit_viewer_state" => Ok(submit_viewer_state(&parsed)),
        "poll_pdf_commands" => Ok(poll_pdf_commands(&parsed)),
        "save_pdf" => save_pdf(&parsed),
        _ => Err(format!("Tool {} not found", name)),
    };
    match r {
        Ok(v) => v,
        Err(msg) => tool_error(msg),
    }
}

fn gs<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}
fn gf(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64())
}

fn list_pdfs() -> Value {
    const WALK_MAX_DEPTH: usize = 8;
    const WALK_MAX_FILES: usize = 500;
    let (files, dirs) = {
        let s = st();
        (s.allowed_files.clone(), s.allowed_dirs.clone())
    };
    let mut seen = HashSet::new();
    let mut local: Vec<String> = Vec::new();
    let mut add = |p: &str, local: &mut Vec<String>| {
        let u = path_to_file_url(p);
        if seen.insert(u.clone()) {
            local.push(u);
        }
    };
    for f in &files {
        add(f, &mut local);
    }
    let mut truncated = false;
    fn walk(
        dir: &str,
        depth: usize,
        local: &mut Vec<String>,
        truncated: &mut bool,
        add: &mut dyn FnMut(&str, &mut Vec<String>),
    ) {
        if depth > WALK_MAX_DEPTH || local.len() >= WALK_MAX_FILES {
            *truncated = *truncated || local.len() >= WALK_MAX_FILES;
            return;
        }
        let rd = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        let mut entries: Vec<(Vec<u8>, String, Option<std::fs::FileType>)> = rd
            .filter_map(|e| e.ok())
            .map(|e| {
                use std::os::unix::ffi::OsStrExt;
                let raw = e.file_name().as_bytes().to_vec();
                let name = e.file_name().to_string_lossy().into_owned();
                (raw, name, e.file_type().ok())
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, name, ft) in entries {
            if local.len() >= WALK_MAX_FILES {
                *truncated = true;
                return;
            }
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            let full = path_join(dir, &name);
            match ft {
                Some(t) if t.is_dir() => walk(&full, depth + 1, local, truncated, add),
                Some(t) if t.is_file() && name.to_ascii_lowercase().ends_with(".pdf") => {
                    add(&full, local)
                }
                _ => {}
            }
        }
    }
    for d in &dirs {
        walk(d, 0, &mut local, &mut truncated, &mut add);
    }
    let mut parts: Vec<String> = Vec::new();
    if !local.is_empty() {
        let header = if truncated {
            format!("Available PDFs (showing first {}):", WALK_MAX_FILES)
        } else {
            "Available PDFs:".to_string()
        };
        parts.push(format!(
            "{}\n{}",
            header,
            local
                .iter()
                .map(|u| format!("- {}", u))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    if !dirs.is_empty() {
        parts.push(format!(
            "Allowed local directories:\n{}\nAny PDF file under these directories can be displayed.",
            dirs.iter().map(|d| format!("- {}", d)).collect::<Vec<_>>().join("\n")
        ));
    }
    parts.push("Any remote PDF accessible via HTTPS can also be loaded dynamically.".into());
    obj! {
        "content" => vec![text(parts.join("\n\n"))],
        "structuredContent" => obj! {
            "localFiles" => local.into_iter().map(Value::String).collect::<Vec<_>>(),
            "allowedDirectories" => dirs.into_iter().map(Value::String).collect::<Vec<_>>(),
            "truncated" => truncated,
        },
    }
}

fn read_pdf_bytes(a: &Value) -> ToolResult {
    let url = gs(a, "url").unwrap_or("");
    let offset = gf(a, "offset").unwrap_or(0.0);
    let byte_count = gf(a, "byteCount").unwrap_or(validate::MAX_CHUNK_BYTES);
    if let Err(e) = validate_url(url)? {
        return Ok(tool_error(e));
    }
    let normalized = normalize_if_arxiv(url);
    match read_pdf_range(&normalized, offset, byte_count) {
        Ok((data, total)) => {
            let bytes = b64_encode(&data);
            let has_more = offset + (data.len() as f64) < total;
            Ok(obj! {
                "content" => vec![text(format!("{} bytes at {}/{}", data.len(), js_num(offset), js_num(total)))],
                "structuredContent" => obj! {
                    "url" => normalized,
                    "bytes" => bytes,
                    "offset" => num(offset),
                    "byteCount" => data.len(),
                    "totalBytes" => num(total),
                    "hasMore" => has_more,
                },
            })
        }
        Err(e) => Ok(tool_error(format!("Error: {}", e))),
    }
}

const DISPLAY_TEXT_TAIL: &str = "\n\n→ To annotate, sign, stamp, fill forms, navigate, extract, or save to a file: call `interact` with this viewUUID.\n→ DO NOT call display_pdf again — that spawns a separate viewer with a different viewUUID; your interact calls would target the new empty one, not the one the user is looking at.\n\nURL: ";

fn display_pdf(a: &Value) -> ToolResult {
    let url = gs(a, "url").unwrap_or(validate::DEFAULT_PDF).to_string();
    let page = a.get("page").cloned().unwrap_or(Value::from(1));
    let elicit = a
        .get("elicit_form_inputs")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let normalized = normalize_if_arxiv(&url);
    if let Err(e) = validate_url(&normalized)? {
        return Ok(tool_error(e));
    }
    let (_, total_bytes) = read_pdf_range(&normalized, 0.0, 1.0)?;
    let uuid = uuid_v4();
    touch_view(&mut st(), &uuid);
    let mut writable = false;
    let mut debug_resolved: Option<String> = None;
    if is_file_url(&normalized) || is_local_path(&normalized) {
        let local_path = if is_file_url(&normalized) {
            file_url_to_path(&normalized)?
        } else {
            decode_uri_component(&normalized)?
        };
        let resolved = path_resolve(&local_path);
        debug_resolved = Some(resolved.clone());
        let w = {
            let mut s = st();
            s.view_source_paths.insert(uuid.clone(), resolved.clone());
            is_writable_path(&s, &resolved)
        };
        if w && access_w_ok(&resolved) {
            writable = true;
        }
        if let Some(real) = crate::paths::read_target(&st(), &resolved) {
            crate::watch::start_file_watch(&uuid, &real.to_string_lossy());
        }
    }
    let probe = crate::forms::probe(Box::new(RangeSource {
        url: normalized.clone(),
        total: total_bytes.max(0.0) as u64,
    }));
    let schema_keys: Vec<String> = probe
        .schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.as_object())
        .map(|m| {
            json::js_key_order(m)
                .into_iter()
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default();
    {
        let mut s = st();
        if probe.schema.is_some() {
            s.view_field_names
                .insert(uuid.clone(), dedupe(schema_keys.clone()));
        }
        if !probe.fields.is_empty() && !s.view_field_names.contains_key(&uuid) {
            let names: Vec<String> = probe
                .fields
                .iter()
                .map(|f| f.name.clone())
                .filter(|n| !n.is_empty())
                .collect();
            s.view_field_names.insert(uuid.clone(), dedupe(names));
        }
    }
    let mut form_field_values: Option<Map<String, Value>> = None;
    let mut elicit_action: Option<String> = None;
    if elicit {
        if let Some(schema) = &probe.schema {
            let form_cap = truthy(
                st().client_caps
                    .as_ref()
                    .and_then(|c| c.get("elicitation"))
                    .and_then(|e| e.get("form")),
            );
            if form_cap {
                let fname = normalized
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&normalized)
                    .to_string();
                let params = obj! {
                    "message" => format!("Please fill in the PDF form fields for \"{}\":", fname),
                    "requestedSchema" => schema.clone(),
                    "mode" => "form",
                };
                match client_request("elicitation/create", Some(params))
                    .and_then(|r| check_elicit_result(r, schema))
                {
                    Ok(r) => {
                        let action = gs(&r, "action").unwrap_or("").to_string();
                        if action == "accept" {
                            if let Some(Value::Object(c)) = r.get("content") {
                                let mut vals = Map::new();
                                for (k, v) in json::js_key_order(c) {
                                    if v.is_string() || v.is_boolean() {
                                        vals.insert(k.clone(), v.clone());
                                    }
                                }
                                let fields: Vec<Value> = json::js_key_order(&vals)
                                    .into_iter()
                                    .map(|(k, v)| obj! { "name" => k.as_str(), "value" => v.clone() })
                                    .collect();
                                enqueue_command(
                                    &uuid,
                                    obj! { "type" => "fill_form", "fields" => fields },
                                );
                                form_field_values = Some(vals);
                            }
                        }
                        elicit_action = Some(action);
                    }
                    Err(e) => log(&format!("[pdf-server] Form elicitation failed: {}", e)),
                }
            }
        }
    }
    let mut content = vec![text(format!(
        "PDF opened. viewUUID: {}{}{}",
        uuid, DISPLAY_TEXT_TAIL, normalized
    ))];
    match &form_field_values {
        Some(v) if !v.is_empty() => {
            let summary: Vec<String> = json::js_key_order(v)
                .into_iter()
                .map(|(k, v)| {
                    let s = match v {
                        Value::Bool(b) => {
                            if *b {
                                "checked".to_string()
                            } else {
                                "unchecked".to_string()
                            }
                        }
                        other => js_display(other),
                    };
                    format!("  {}: {}", k, s)
                })
                .collect();
            content.push(text(format!(
                "\nUser-provided form field values:\n{}",
                summary.join("\n")
            )));
        }
        _ => {
            if elicit {
                if let Some(act) = &elicit_action {
                    if act != "accept" {
                        content.push(text(format!(
                            "\nForm elicitation was {}d by the user.",
                            act
                        )));
                    }
                }
            }
        }
    }
    if !probe.fields.is_empty() {
        let mut lines = vec![format!(
            "\nForm fields ({}) — use fill_form with {{name, value}}:",
            probe.fields.len()
        )];
        let mut pages: Vec<usize> = Vec::new();
        for f in &probe.fields {
            if !pages.contains(&f.page) {
                pages.push(f.page);
            }
        }
        pages.sort();
        for pg in pages {
            lines.push(format!("  Page {}:", pg));
            for f in probe.fields.iter().filter(|f| f.page == pg) {
                let label = f
                    .label
                    .as_ref()
                    .map(|l| format!(" \"{}\"", l))
                    .unwrap_or_default();
                let name = if f.name.is_empty() {
                    "(unnamed)"
                } else {
                    &f.name
                };
                let exp = f
                    .export_value
                    .as_ref()
                    .filter(|e| !e.is_empty())
                    .map(|e| format!("={}", e))
                    .unwrap_or_default();
                let opts = f
                    .options
                    .as_ref()
                    .map(|o| format!(" options:[{}]", o.join(", ")))
                    .unwrap_or_default();
                lines.push(format!(
                    "    {}{}{} [{}] at ({},{}) {}×{}{}",
                    name,
                    exp,
                    label,
                    f.ty,
                    js_num(f.x),
                    js_num(f.y),
                    js_num(f.width),
                    js_num(f.height),
                    opts
                ));
            }
        }
        content.push(text(lines.join("\n")));
    } else {
        let names = st().view_field_names.get(&uuid).cloned();
        if let Some(n) = names {
            if !n.is_empty() {
                content.push(text(format!(
                    "\nForm fields available for fill_form: {}",
                    n.join(", ")
                )));
            }
        }
    }
    let mut sc = Map::new();
    sc.insert("viewUUID".into(), Value::String(uuid.clone()));
    sc.insert("url".into(), Value::String(normalized.clone()));
    sc.insert("initialPage".into(), page);
    sc.insert("totalBytes".into(), num(total_bytes));
    if let Some(v) = &form_field_values {
        sc.insert("formFieldValues".into(), Value::Object(v.clone()));
    }
    if !probe.fields.is_empty() {
        sc.insert(
            "formFields".into(),
            Value::Array(probe.fields.iter().map(|f| f.to_json()).collect()),
        );
    }
    let mut meta = Map::new();
    meta.insert("viewUUID".into(), Value::String(uuid.clone()));
    meta.insert("interactEnabled".into(), Value::Bool(true));
    meta.insert("writable".into(), Value::Bool(writable));
    if DEBUG.load(Ordering::Relaxed) {
        let s = st();
        let mut d = Map::new();
        if let Some(r) = &debug_resolved {
            d.insert("resolved".into(), Value::String(r.clone()));
        }
        d.insert("writable".into(), Value::Bool(writable));
        if let Some(r) = &debug_resolved {
            d.insert(
                "isWritablePath".into(),
                Value::Bool(is_writable_path(&s, r)),
            );
        }
        let arr = |v: &Vec<String>| Value::Array(v.iter().cloned().map(Value::String).collect());
        d.insert("cliLocalFiles".into(), arr(&s.cli_files));
        d.insert("allowedLocalFiles".into(), arr(&s.allowed_files));
        d.insert("allowedLocalDirs".into(), arr(&s.allowed_dirs));
        meta.insert("_debug".into(), Value::Object(d));
    }
    Ok(obj! {
        "_meta" => Value::Object(meta),
        "content" => content,
        "structuredContent" => Value::Object(sc),
    })
}

fn dedupe(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for x in v {
        if !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

/// SDK checks on an elicitation result (ElicitResult shape + requestedSchema).
fn check_elicit_result(r: Value, schema: &Value) -> Result<Value, String> {
    let action = gs(&r, "action").unwrap_or("");
    if !matches!(action, "accept" | "decline" | "cancel") {
        return Err("Invalid result for elicitation/create".into());
    }
    if action == "accept" {
        if let Some(c) = r.get("content") {
            let c = c
                .as_object()
                .ok_or("Invalid result for elicitation/create")?;
            let props = schema.get("properties").and_then(|p| p.as_object());
            for (k, v) in c {
                let ok_type = v.is_string()
                    || v.is_number()
                    || v.is_boolean()
                    || v.as_array()
                        .map(|a| a.iter().all(|x| x.is_string()))
                        .unwrap_or(false);
                if !ok_type {
                    return Err("Invalid result for elicitation/create".into());
                }
                if let Some(p) = props.and_then(|p| p.get(k)) {
                    let want = gs(p, "type").unwrap_or("");
                    let good = match want {
                        "string" => v.is_string(),
                        "boolean" => v.is_boolean(),
                        _ => true,
                    };
                    let in_enum = match p.get("enum").and_then(|e| e.as_array()) {
                        Some(e) => e.contains(v),
                        None => true,
                    };
                    if !good || !in_enum {
                        return Err(format!(
                            "Elicitation response content does not match requested schema: data/{} must be {}",
                            k,
                            if !good { want.to_string() } else { "equal to one of the allowed values".into() }
                        ));
                    }
                }
            }
        }
    }
    Ok(r)
}

// ------------------------------------------------------------------ interact

enum CmdOut {
    Ok(Vec<Value>),
    Err(Vec<Value>),
}

fn cmd_err(t: impl Into<String>) -> Result<CmdOut, String> {
    Ok(CmdOut::Err(vec![text(t)]))
}

fn detect_image_dimensions(b: &[u8]) -> Option<(f64, f64)> {
    if b.len() >= 4 && b[0] == 137 && b[1] == 80 && b[2] == 78 && b[3] == 71 && b.len() >= 24 {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return Some((w as f64, h as f64));
    }
    if b.len() >= 2 && b[0] == 255 && b[1] == 216 {
        let mut off: usize = 2;
        while b.len() >= 8 && off < b.len() - 8 {
            if b[off] != 255 {
                break;
            }
            let marker = b[off + 1];
            if marker == 192 || marker == 194 {
                let h = u16::from_be_bytes([b[off + 5], b[off + 6]]);
                let w = u16::from_be_bytes([b[off + 7], b[off + 8]]);
                return Some((w as f64, h as f64));
            }
            let seg = u16::from_be_bytes([b[off + 2], b[off + 3]]) as usize;
            off += 2 + seg;
        }
    }
    None
}

fn resolve_image_annotation(ann: &mut Map<String, Value>) -> Result<(), String> {
    let has_data = truthy(ann.get("imageData"));
    if !has_data && truthy(ann.get("imageUrl")) {
        let url = js_display(ann.get("imageUrl").unwrap_or(&Value::Null));
        if let Err(e) = validate_url(&url)? {
            return Err(format!("imageUrl rejected by validateUrl: {}", e));
        }
        // Anything that is not a local path is fetched: never treat a URL as a file name.
        let bytes = if is_file_url(&url) || is_local_path(&url) {
            let fp = if is_file_url(&url) {
                file_url_to_path(&url)?
            } else {
                decode_uri_component(&url)?
            };
            crate::fetch::read_local_image(&path_resolve(&fp))?
        } else {
            let r = crate::fetch::http_get(&url, None)?;
            if !r.ok() {
                return Err(format!("HTTP {} for {}", r.status, url));
            }
            r.body
        };
        ann.insert("imageData".into(), Value::String(b64_encode(&bytes)));
    }
    if truthy(ann.get("imageData")) && !truthy(ann.get("mimeType")) {
        let bytes = b64_decode(gs(&Value::Object(ann.clone()), "imageData").unwrap_or(""));
        let png = bytes.len() >= 4
            && bytes[0] == 137
            && bytes[1] == 80
            && bytes[2] == 78
            && bytes[3] == 71;
        ann.insert(
            "mimeType".into(),
            Value::String(if png { "image/png" } else { "image/jpeg" }.into()),
        );
    }
    let nullish = |m: &Map<String, Value>, k: &str| matches!(m.get(k), None | Some(Value::Null));
    if truthy(ann.get("imageData")) && (nullish(ann, "width") || nullish(ann, "height")) {
        let bytes = b64_decode(ann.get("imageData").and_then(|v| v.as_str()).unwrap_or(""));
        let wv = ann.get("width").cloned().filter(|v| !v.is_null());
        let hv = ann.get("height").cloned().filter(|v| !v.is_null());
        match detect_image_dimensions(&bytes) {
            Some((w, h)) => {
                let aspect = h / w;
                let width = wv.clone().unwrap_or_else(|| num(w.min(200.0)));
                ann.insert("width".into(), width.clone());
                let height = hv.unwrap_or_else(|| num(width.as_f64().unwrap_or(0.0) * aspect));
                ann.insert("height".into(), height);
            }
            None => {
                ann.insert("width".into(), wv.unwrap_or_else(|| Value::from(200)));
                ann.insert("height".into(), hv.unwrap_or_else(|| Value::from(200)));
            }
        }
    }
    if nullish(ann, "x") {
        ann.insert("x".into(), Value::from(72));
    } else {
        let v = ann.get("x").cloned().unwrap_or(Value::Null);
        ann.insert("x".into(), v);
    }
    if nullish(ann, "y") {
        ann.insert("y".into(), Value::from(72));
    }
    Ok(())
}

fn ensure_viewer_is_polling(uuid: &str, req_key: &str) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(VIEWER_FIRST_POLL_GRACE_MS);
    loop {
        if st().views_polled.contains(uuid) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "Viewer never connected for viewUUID {} (no poll within {}s). The iframe likely failed to mount — this happens when the conversation goes idle before the viewer finishes loading. Call display_pdf again to get a fresh viewUUID.",
                uuid,
                js_num(VIEWER_FIRST_POLL_GRACE_MS as f64 / 1000.0)
            ));
        }
        if is_cancelled(req_key) {
            return Err("interact request cancelled".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Clone, Copy)]
enum Pending {
    Pages,
    Save,
    State,
}

/// waitForPageData / waitForSaveData / waitForViewerState
fn wait_pending(kind: Pending, request_id: &str, req_key: &str) -> Result<Value, String> {
    let abortable = !is_cancelled(req_key);
    let mut g = st();
    match kind {
        Pending::Pages => {
            g.pending_pages.insert(request_id.to_string(), None);
        }
        Pending::Save => {
            g.pending_saves.insert(request_id.to_string(), None);
        }
        Pending::State => {
            g.pending_states.insert(request_id.to_string(), None);
        }
    }
    let deadline = Instant::now() + GET_PAGES_TIMEOUT;
    loop {
        let done: Option<Result<Value, String>> = match kind {
            Pending::Pages => match g.pending_pages.get(request_id) {
                Some(Some(_)) => g.pending_pages.remove(request_id).flatten(),
                _ => None,
            },
            Pending::Save => match g.pending_saves.get(request_id) {
                Some(Some(_)) => g
                    .pending_saves
                    .remove(request_id)
                    .flatten()
                    .map(|r| r.map(Value::String)),
                _ => None,
            },
            Pending::State => match g.pending_states.get(request_id) {
                Some(Some(_)) => g
                    .pending_states
                    .remove(request_id)
                    .flatten()
                    .map(|r| r.map(Value::String)),
                _ => None,
            },
        };
        if let Some(r) = done {
            return r;
        }
        let now = Instant::now();
        let fail = if now >= deadline {
            Some(match kind {
                Pending::Pages => "Timeout waiting for page data from viewer",
                Pending::Save => "Timeout waiting for PDF bytes from viewer",
                Pending::State => "Timeout waiting for viewer state",
            })
        } else if abortable && g.cancelled.contains(req_key) {
            Some("interact request cancelled")
        } else {
            None
        };
        if let Some(msg) = fail {
            match kind {
                Pending::Pages => g.pending_pages.remove(request_id),
                Pending::Save => g.pending_saves.remove(request_id).map(|_| None),
                Pending::State => g.pending_states.remove(request_id).map(|_| None),
            };
            return Err(msg.into());
        }
        g = wait_timeout(g, deadline - now);
    }
}

fn process_command(uuid: &str, cmd: &Value, req_key: &str) -> Result<CmdOut, String> {
    let action = gs(cmd, "action").unwrap_or("");
    let page = cmd.get("page").filter(|v| !v.is_null()).cloned();
    let query = gs(cmd, "query").map(|s| s.to_string());
    let description: String;
    match action {
        "navigate" => {
            let page = match page {
                Some(p) => p,
                None => return cmd_err("navigate requires `page`"),
            };
            enqueue_command(uuid, obj! { "type" => "navigate", "page" => page.clone() });
            description = format!("navigate to page {}", js_display(&page));
        }
        "search" | "find" => {
            let q = match query.filter(|q| !q.is_empty()) {
                Some(q) => q,
                None => return cmd_err(format!("{} requires `query`", action)),
            };
            enqueue_command(uuid, obj! { "type" => action, "query" => q.as_str() });
            description = if action == "search" {
                format!("search for \"{}\"", q)
            } else {
                format!("find \"{}\" (silent)", q)
            };
        }
        "search_navigate" => {
            let mi = match cmd.get("matchIndex").filter(|v| !v.is_null()) {
                Some(m) => m.clone(),
                None => return cmd_err("search_navigate requires `matchIndex`"),
            };
            enqueue_command(
                uuid,
                obj! { "type" => "search_navigate", "matchIndex" => mi.clone() },
            );
            description = format!("go to match #{}", js_display(&mi));
        }
        "zoom" => {
            let scale = match cmd.get("scale").filter(|v| !v.is_null()) {
                Some(s) => s.clone(),
                None => return cmd_err("zoom requires `scale`"),
            };
            enqueue_command(uuid, obj! { "type" => "zoom", "scale" => scale.clone() });
            description = format!(
                "zoom to {}%",
                js_num(js_round(scale.as_f64().unwrap_or(0.0) * 100.0))
            );
        }
        "add_annotations" | "update_annotations" => {
            let update = action == "update_annotations";
            let anns = match cmd.get("annotations").and_then(|a| a.as_array()) {
                Some(a) if !a.is_empty() => a.clone(),
                _ => return cmd_err(format!("{} requires `annotations` array", action)),
            };
            let mut parsed = Vec::with_capacity(anns.len());
            for (i, a) in anns.iter().enumerate() {
                match validate::parse_annotation(a, update) {
                    Ok(v) => parsed.push(v),
                    Err(issues) => {
                        return cmd_err(format!(
                            "{}: {}",
                            action,
                            validate::format_annotation_issues(i, a.get("type"), &issues)
                        ))
                    }
                }
            }
            if !update {
                for p in parsed.iter_mut() {
                    if gs(p, "type") == Some("image") {
                        if let Value::Object(m) = p {
                            if let Err(e) = resolve_image_annotation(m) {
                                return cmd_err(format!("add_annotations: {}", e));
                            }
                        }
                    }
                }
            }
            let n = parsed.len();
            enqueue_command(uuid, obj! { "type" => action, "annotations" => parsed });
            description = format!(
                "{} {} annotation(s)",
                if update { "update" } else { "add" },
                n
            );
        }
        "remove_annotations" => {
            let ids = match cmd.get("ids").and_then(|a| a.as_array()) {
                Some(a) if !a.is_empty() => a.clone(),
                _ => return cmd_err("remove_annotations requires `ids` array"),
            };
            let n = ids.len();
            enqueue_command(uuid, obj! { "type" => "remove_annotations", "ids" => ids });
            description = format!("remove {} annotation(s)", n);
        }
        "highlight_text" => {
            let q = match query.filter(|q| !q.is_empty()) {
                Some(q) => q,
                None => return cmd_err("highlight_text requires `query`"),
            };
            let id = format!("ht_{}_{}", js_num(now_ms()), random_base36_6());
            enqueue_command(
                uuid,
                obj! {
                    "type" => "highlight_text",
                    "id" => id,
                    "query" => q.as_str(),
                    "page" => page.clone(),
                    "color" => cmd.get("color").cloned(),
                    "content" => cmd.get("content").cloned(),
                },
            );
            let on_page = match &page {
                Some(p) if truthy(Some(p)) => format!(" on page {}", js_display(p)),
                _ => String::new(),
            };
            description = format!("highlight text \"{}\"{}", q, on_page);
        }
        "fill_form" => {
            let fields = match cmd.get("fields").and_then(|a| a.as_array()) {
                Some(a) if !a.is_empty() => a.clone(),
                _ => return cmd_err("fill_form requires `fields` array"),
            };
            let known = st().view_field_names.get(uuid).cloned();
            let mut valid = Vec::new();
            let mut unknown: Vec<String> = Vec::new();
            for f in fields {
                let name = gs(&f, "name").unwrap_or("").to_string();
                match &known {
                    Some(k) if !k.contains(&name) => unknown.push(name),
                    _ => valid.push(f),
                }
            }
            let valid_names: Vec<String> = valid
                .iter()
                .map(|f| gs(f, "name").unwrap_or("").to_string())
                .collect();
            let nvalid = valid.len();
            if nvalid > 0 {
                enqueue_command(uuid, obj! { "type" => "fill_form", "fields" => valid });
            }
            let mut parts = Vec::new();
            if nvalid > 0 {
                parts.push(format!(
                    "Filled {} field(s): {}",
                    nvalid,
                    valid_names.join(", ")
                ));
            }
            if !unknown.is_empty() {
                parts.push(format!("Unknown field(s) skipped: {}", unknown.join(", ")));
                if let Some(k) = &known {
                    if !k.is_empty() {
                        parts.push(format!("Valid field names: {}", k.join(", ")));
                    }
                }
            }
            description = parts.join(". ");
            if !unknown.is_empty() && nvalid == 0 {
                return cmd_err(description);
            }
        }
        "get_text" => {
            let intervals = match cmd.get("intervals") {
                Some(i) if !i.is_null() => i.clone(),
                _ => match &page {
                    Some(p) if truthy(Some(p)) => {
                        Value::Array(vec![obj! { "start" => p.clone(), "end" => p.clone() }])
                    }
                    _ => Value::Array(vec![obj! {}]),
                },
            };
            let request_id = uuid_v4();
            enqueue_command(
                uuid,
                obj! {
                    "type" => "get_pages",
                    "requestId" => request_id.as_str(),
                    "intervals" => intervals,
                    "getText" => true,
                    "getScreenshots" => false,
                },
            );
            let data = match ensure_viewer_is_polling(uuid, req_key)
                .and_then(|_| wait_pending(Pending::Pages, &request_id, req_key))
            {
                Ok(d) => d,
                Err(e) => return cmd_err(format!("Error: {}", e)),
            };
            let mut parts = Vec::new();
            for entry in data.as_array().cloned().unwrap_or_default() {
                if let Some(t) = entry.get("text").filter(|t| !t.is_null()) {
                    parts.push(text(format!(
                        "--- Page {} ---\n{}",
                        js_display(entry.get("page").unwrap_or(&Value::Null)),
                        js_display(t)
                    )));
                }
            }
            if parts.is_empty() {
                parts.push(text("No text content returned"));
            }
            return Ok(CmdOut::Ok(parts));
        }
        "get_screenshot" => {
            let page = match page {
                Some(p) => p,
                None => return cmd_err("get_screenshot requires `page`"),
            };
            let request_id = uuid_v4();
            enqueue_command(
                uuid,
                obj! {
                    "type" => "get_pages",
                    "requestId" => request_id.as_str(),
                    "intervals" => vec![obj! { "start" => page.clone(), "end" => page.clone() }],
                    "getText" => false,
                    "getScreenshots" => true,
                },
            );
            let data = match ensure_viewer_is_polling(uuid, req_key)
                .and_then(|_| wait_pending(Pending::Pages, &request_id, req_key))
            {
                Ok(d) => d,
                Err(e) => return cmd_err(format!("Error: {}", e)),
            };
            let entry = data.as_array().and_then(|a| a.first()).cloned();
            if let Some(img) = entry
                .as_ref()
                .and_then(|e| e.get("image"))
                .filter(|i| truthy(Some(i)))
            {
                return Ok(CmdOut::Ok(vec![obj! {
                    "type" => "image",
                    "data" => img.clone(),
                    "mimeType" => "image/jpeg",
                }]));
            }
            return cmd_err("No screenshot returned");
        }
        "save_as" => {
            let save_path = gs(cmd, "path")
                .filter(|p| !p.is_empty())
                .map(|s| s.to_string());
            let overwrite = cmd
                .get("overwrite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let resolved: String;
            if let Some(sp) = save_path {
                let file_path = if is_file_url(&sp) {
                    Some(file_url_to_path(&sp)?)
                } else if is_local_path(&sp) {
                    Some(decode_uri_component(&sp)?)
                } else {
                    None
                };
                let fp = match file_path {
                    Some(f) => f,
                    None => {
                        return cmd_err(
                            "save_as: path must be an absolute local path or file:// URL",
                        )
                    }
                };
                let r = path_resolve(&fp);
                if !is_writable_path(&st(), &r) {
                    return cmd_err(format!("save_as refused: {} is not under a mounted directory root. Only paths under directory roots (or files passed as CLI args) are writable.", r));
                }
                if !overwrite && exists(&r) {
                    return cmd_err(format!(
                        "File already exists: {}. Set overwrite: true to replace it, or choose a different path.",
                        r
                    ));
                }
                resolved = r;
            } else {
                let source = st().view_source_paths.get(uuid).cloned();
                let source = match source {
                    Some(s) => s,
                    None => return cmd_err("save_as: no `path` given and this viewer has no local source file to overwrite (it's a remote URL, or the viewUUID is stale/unknown). Provide an explicit `path`."),
                };
                if !overwrite {
                    return cmd_err(format!(
                        "save_as: omitting `path` overwrites the original ({}). Set overwrite: true to confirm.",
                        source
                    ));
                }
                if !is_writable_path(&st(), &source) {
                    return cmd_err(format!(
                        "save_as refused: {} is not writable (the viewer's save button is hidden for the same reason).",
                        source
                    ));
                }
                if !access_w_ok(&source) {
                    return cmd_err(format!(
                        "save_as refused: {} is not writable at the OS level (read-only mount or insufficient permissions).",
                        source
                    ));
                }
                resolved = source;
            }
            let request_id = uuid_v4();
            enqueue_command(
                uuid,
                obj! { "type" => "save_as", "requestId" => request_id.as_str() },
            );
            let data = match ensure_viewer_is_polling(uuid, req_key)
                .and_then(|_| wait_pending(Pending::Save, &request_id, req_key))
            {
                Ok(d) => d,
                Err(e) => return cmd_err(format!("save_as failed: {}", e)),
            };
            let bytes = b64_decode(data.as_str().unwrap_or(""));
            return match write_checked(&resolved, &bytes) {
                Ok(()) => Ok(CmdOut::Ok(vec![text(format!(
                    "Saved annotated PDF to {} ({} bytes)",
                    resolved,
                    bytes.len()
                ))])),
                Err(e) => cmd_err(format!("save_as: failed to write {}: {}", resolved, e)),
            };
        }
        "get_viewer_state" => {
            let request_id = uuid_v4();
            enqueue_command(
                uuid,
                obj! { "type" => "get_viewer_state", "requestId" => request_id.as_str() },
            );
            let data = match ensure_viewer_is_polling(uuid, req_key)
                .and_then(|_| wait_pending(Pending::State, &request_id, req_key))
            {
                Ok(d) => d,
                Err(e) => return cmd_err(format!("Error: {}", e)),
            };
            return Ok(CmdOut::Ok(vec![text(
                data.as_str().unwrap_or("").to_string(),
            )]));
        }
        other => return cmd_err(format!("Unknown action: {}", other)),
    }
    Ok(CmdOut::Ok(vec![text(format!("Queued: {}", description))]))
}

fn strip_error_prefix(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 6 && b[..6].eq_ignore_ascii_case(b"error:") {
        s[6..]
            .trim_start_matches(|c: char| c.is_whitespace())
            .to_string()
    } else {
        s.to_string()
    }
}

fn interact(a: &Value, req_key: &str) -> ToolResult {
    let uuid = gs(a, "viewUUID").unwrap_or("").to_string();
    let list: Vec<Value> = if let Some(c) = a.get("commands").and_then(|c| c.as_array()) {
        c.clone()
    } else if let Some(action) = a.get("action").filter(|v| !v.is_null()) {
        let mut m = Map::new();
        m.insert("action".into(), action.clone());
        for k in [
            "page",
            "query",
            "matchIndex",
            "scale",
            "annotations",
            "ids",
            "color",
            "content",
            "fields",
            "intervals",
            "path",
            "overwrite",
        ] {
            if let Some(v) = a.get(k) {
                m.insert(k.into(), v.clone());
            }
        }
        vec![Value::Object(m)]
    } else {
        vec![]
    };
    if list.is_empty() {
        return Ok(tool_error(
            "No action or commands specified. Provide either `action` (single command) or `commands` (batch).",
        ));
    }
    let mut all = Vec::new();
    let mut failed = false;
    let n = list.len();
    let t0 = Instant::now();
    for (i, cmd) in list.iter().enumerate() {
        match process_command(&uuid, cmd, req_key)? {
            CmdOut::Err(content) => {
                let t: Vec<String> = content
                    .iter()
                    .filter_map(|c| {
                        c.get("text")
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect();
                let stripped = strip_error_prefix(&t.join(" — "));
                let action = gs(cmd, "action").unwrap_or("");
                all.push(text(if n > 1 {
                    format!("ERROR at step {}/{} ({}): {}", i + 1, n, action, stripped)
                } else {
                    format!("ERROR: {}", stripped)
                }));
                log(&format!(
                    "[interact] uuid={} step {}/{} ({}) failed after {}ms: {}",
                    uuid,
                    i + 1,
                    n,
                    action,
                    t0.elapsed().as_millis(),
                    stripped
                ));
                failed = true;
                break;
            }
            CmdOut::Ok(content) => {
                if content.len() == 1 {
                    all.extend(content);
                } else {
                    let t: Vec<String> = content
                        .iter()
                        .filter_map(|c| {
                            c.get("text")
                                .and_then(|t| t.as_str())
                                .map(|s| s.to_string())
                        })
                        .collect();
                    all.push(text(t.join("\n")));
                }
            }
        }
    }
    if failed && n == 1 {
        Ok(obj! { "content" => all, "isError" => true })
    } else {
        Ok(obj! { "content" => all })
    }
}

fn submit_page_data(a: &Value) -> Value {
    let rid = gs(a, "requestId").unwrap_or("").to_string();
    let pages = a.get("pages").cloned().unwrap_or(Value::Array(vec![]));
    let mut g = st();
    if let Some(slot) = g.pending_pages.get_mut(&rid) {
        let n = pages.as_array().map(|p| p.len()).unwrap_or(0);
        *slot = Some(Ok(pages));
        drop(g);
        CV.notify_all();
        return obj! { "content" => vec![text(format!("Submitted {} page(s)", n))] };
    }
    tool_error(format!("No pending request for {}", rid))
}

fn submit_save_data(a: &Value) -> Value {
    let rid = gs(a, "requestId").unwrap_or("").to_string();
    let mut g = st();
    if !g.pending_saves.contains_key(&rid) {
        return tool_error(format!("No pending request for {}", rid));
    }
    let data = gs(a, "data").filter(|d| !d.is_empty());
    let err = gs(a, "error").filter(|d| !d.is_empty());
    let r = match (err, data) {
        (None, Some(d)) => Ok(d.to_string()),
        (e, _) => Err(e.unwrap_or("Viewer returned no data").to_string()),
    };
    g.pending_saves.insert(rid, Some(r));
    drop(g);
    CV.notify_all();
    obj! { "content" => vec![text("Submitted")] }
}

fn submit_viewer_state(a: &Value) -> Value {
    let rid = gs(a, "requestId").unwrap_or("").to_string();
    let mut g = st();
    if !g.pending_states.contains_key(&rid) {
        return tool_error(format!("No pending request for {}", rid));
    }
    let state = gs(a, "state").filter(|d| !d.is_empty());
    let err = gs(a, "error").filter(|d| !d.is_empty());
    let r = match (err, state) {
        (None, Some(d)) => Ok(d.to_string()),
        (e, _) => Err(e.unwrap_or("Viewer returned no state").to_string()),
    };
    g.pending_states.insert(rid, Some(r));
    drop(g);
    CV.notify_all();
    obj! { "content" => vec![text("Submitted")] }
}

fn poll_pdf_commands(a: &Value) -> Value {
    let uuid = gs(a, "viewUUID").unwrap_or("").to_string();
    let mut g = st();
    g.views_polled.insert(uuid.clone());
    if g.command_queues.contains_key(&uuid) {
        drop(g);
        std::thread::sleep(POLL_BATCH_WAIT);
    } else {
        g.next_waiter += 1;
        let me = g.next_waiter;
        if let Some(prev) = g.poll_waiters.insert(uuid.clone(), me) {
            g.woken.insert(prev);
        }
        drop(g);
        CV.notify_all();
        let deadline = Instant::now() + LONG_POLL_TIMEOUT;
        let mut g = st();
        loop {
            if g.woken.remove(&me) {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                if g.poll_waiters.get(&uuid) == Some(&me) {
                    g.poll_waiters.remove(&uuid);
                }
                break;
            }
            g = wait_timeout(g, deadline - now);
        }
        let has = g.command_queues.contains_key(&uuid);
        drop(g);
        if has {
            std::thread::sleep(POLL_BATCH_WAIT);
        }
    }
    let commands = dequeue_commands(&mut st(), &uuid);
    obj! {
        "content" => vec![text(format!("{} command(s)", commands.len()))],
        "structuredContent" => obj! { "commands" => commands },
    }
}

fn save_pdf(a: &Value) -> ToolResult {
    let url = gs(a, "url").unwrap_or("").to_string();
    let data = gs(a, "data").unwrap_or("");
    if let Err(e) = validate_url(&url)? {
        return Ok(tool_error(e));
    }
    let file_path = if is_file_url(&url) {
        Some(file_url_to_path(&url)?)
    } else if is_local_path(&url) {
        Some(decode_uri_component(&url)?)
    } else {
        None
    };
    let file_path = match file_path {
        Some(f) => f,
        None => return Ok(tool_error("Save is only supported for local files")),
    };
    let resolved = path_resolve(&file_path);
    if !is_writable_path(&st(), &resolved) {
        return Ok(tool_error("Save refused: file is not under a mounted directory root and was not passed as a CLI argument. MCP file roots are read-only (typically uploaded copies the client doesn't expect to change)."));
    }
    let bytes = b64_decode(data);
    if let Err(e) = write_checked(&resolved, &bytes) {
        return Ok(tool_error(format!("Failed to save: {}", e)));
    }
    let md = match std::fs::metadata(&resolved) {
        Ok(m) => m,
        Err(e) => {
            return Ok(tool_error(format!(
                "Failed to save: {}",
                node_err(&e, "stat", Some(&resolved))
            )))
        }
    };
    Ok(obj! {
        "content" => vec![text(format!("Saved to {}", file_path))],
        "structuredContent" => obj! { "filePath" => resolved.as_str(), "mtimeMs" => num(mtime_ms(&md)) },
    })
}
