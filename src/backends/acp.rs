//! Agent Client Protocol (JSON-RPC 2.0 over stdio), the protocol `openclaw acp` speaks; any other ACP agent works
//! too (set its command in Settings). We offer no file-system or terminal capabilities, so the agent uses its own.

use super::{b64, extract_images, flatten_text, home, Attachment, Backend, Emit, Proc, StartOpts};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex};

pub fn locate_openclaw(explicit: &str) -> Option<String> {
    super::find_program(explicit, "openclaw", &[home().join(".openclaw/bin/openclaw").to_string_lossy().into()])
}

pub fn locate_agy(explicit: &str) -> Option<String> {
    let h = home();
    let explicit = match explicit.trim() {
        "agy" => "",
        _ => explicit,
    };
    super::find_program(
        explicit,
        "agy",
        &[
            h.join(".local/bin/agy").to_string_lossy().into(),
            h.join(".gemini/antigravity/bin/agy").to_string_lossy().into(),
        ],
    )
}

#[derive(Default)]
struct St {
    next_id: u64,
    /// Our requests in flight: id -> method.
    calls: HashMap<u64, String>,
    session: String,
    ready: bool,
    effort: Value,
    model_opt: Value,
    mode_opt: Value,
    queued: Vec<(String, Vec<Attachment>)>,
    load_session: bool,
    /// The agent takes image blocks in prompts (promptCapabilities.image).
    prompt_image: bool,
    /// Text segment counter, so text after a tool call starts a new block.
    seg: u64,
    turn: u64,
    /// Permission requests in flight: our request_id -> (json-rpc id, options).
    perms: HashMap<String, (Value, Vec<Value>)>,
    /// MCP servers forwarded to `session/new` and `session/load`.
    mcp_servers: Vec<Value>,
}

pub struct Acp {
    proc: Arc<Proc>,
    st: Arc<Mutex<St>>,
    emit: Emit,
}

fn call(proc: &Proc, st: &mut St, method: &str, params: Value) -> Result<(), String> {
    st.next_id += 1;
    st.calls.insert(st.next_id, method.to_string());
    proc.write_line(&json!({"jsonrpc": "2.0", "id": st.next_id, "method": method, "params": params}))
}

/// Largest image sent inline to an ACP agent.
const MAX_INLINE_IMAGE: u64 = 5 << 20;

/// Prompt blocks: images inline when the agent takes them, everything else as a `resource_link`, then the text.
fn blocks(st: &St, text: &str, atts: &[Attachment]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for a in atts {
        let small = std::fs::metadata(&a.path).map(|m| m.is_file() && m.len() <= MAX_INLINE_IMAGE).unwrap_or(false);
        if st.prompt_image && a.is_api_image() && small {
            let bytes = std::fs::read(&a.path).map_err(|e| format!("{}: {e}", a.path))?;
            out.push(json!({"type": "image", "mimeType": a.mime, "data": b64(&bytes)}));
        } else {
            let name = std::path::Path::new(&a.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(json!({"type": "resource_link", "uri": crate::sys::file_uri(&a.path), "name": name}));
        }
    }
    if !text.is_empty() || out.is_empty() {
        out.push(json!({"type": "text", "text": text}));
    }
    Ok(out)
}

fn prompt(proc: &Proc, st: &mut St, text: &str, atts: &[Attachment]) -> Result<(), String> {
    let content = blocks(st, text, atts)?;
    st.turn += 1;
    st.seg += 1;
    let sid = st.session.clone();
    call(proc, st, "session/prompt", json!({"sessionId": sid, "prompt": content}))
}

impl Acp {
    /// `o.program` is the agent command line (e.g. "openclaw acp" or "agy acp"); empty detects by backend.
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Acp, String> {
        let argv: Vec<String> = if o.backend == "antigravity" {
            let trimmed = o.program.trim();
            if trimmed.is_empty() || trimmed == "agy" {
                let p = locate_agy("").ok_or(
                    "Antigravity CLI (agy) not found: install it or set its path in Agent → Connections…",
                )?;
                vec![p, "acp".into()]
            } else {
                let mut parts: Vec<String> = trimmed.split_whitespace().map(String::from).collect();
                if !parts.iter().any(|a| a == "acp") {
                    parts.push("acp".into());
                }
                parts
            }
        } else if o.program.trim().is_empty() {
            let p = locate_openclaw("").ok_or("OpenClaw not found: install it or set an ACP agent command in Agent → Connections…")?;
            vec![p, "acp".into()]
        } else {
            o.program.split_whitespace().map(String::from).collect()
        };
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..]).args(&o.extra_args).current_dir(&o.cwd);
        for (k, v) in &o.env {
            cmd.env(k, v);
        }

        let st = Arc::new(Mutex::new(St {
            mcp_servers: o.mcp_servers.clone(),
            ..Default::default()
        }));
        let slot: Arc<Mutex<Option<Arc<Proc>>>> = Arc::new(Mutex::new(None));
        let (s2, st2, e2, e3) = (slot.clone(), st.clone(), emit.clone(), emit.clone());
        let (cwd, resume, model, effort, perm_mode) = (
            o.cwd.clone(),
            o.resume.clone(),
            o.model.clone(),
            o.effort.clone(),
            o.permission_mode.clone(),
        );

        let proc = Proc::spawn(
            cmd,
            emit.clone(),
            move |line| {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    e2(json!({"kind": "stderr", "text": line}));
                    return;
                };
                let g = s2.lock().unwrap();
                let Some(p) = g.as_ref() else { return };
                let mut st = st2.lock().unwrap();
                on_message(&v, p, &mut st, &*e2, &cwd, &resume, &model, &effort, &perm_mode);
            },
            move |code| e3(json!({"kind": "state", "state": "exited", "code": code})),
        )?;
        *slot.lock().unwrap() = Some(proc.clone());
        {
            let mut g = st.lock().unwrap();
            call(&proc, &mut g, "initialize", json!({
                "protocolVersion": 1,
                "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                "clientInfo": {"name": "feather-code", "version": env!("CARGO_PKG_VERSION")}
            }))?;
        }
        emit(json!({"kind": "state", "state": "running", "program": argv.join(" ")}));
        Ok(Acp { proc, st, emit })
    }
}

fn update_effort(st: &mut St, opts: &Value, emit: &dyn Fn(Value)) {
    st.effort = opts.as_array().into_iter().flatten()
        .find(|o| o["category"] == "thought_level" && o["type"] == "select")
        .cloned().unwrap_or_default();
    // ACP allows either a flat list or named groups of select values.
    let choices: Vec<&Value> = st.effort["options"].as_array().into_iter().flatten()
        .flat_map(|option| option["options"].as_array().map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(option)))
        .filter(|o| o["value"].is_string() && o["name"].as_str().is_some_and(|name| !name.is_empty()))
        .collect();
    emit(json!({"kind": "effort", "current": st.effort["currentValue"], "choices": choices}));
}

fn update_models(st: &mut St, r: &Value, emit: &dyn Fn(Value)) {
    let mut models: Vec<Value> = Vec::new();
    if let Some(opt) = r["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["category"] == "model" && o["type"] == "select")
    {
        st.model_opt = opt.clone();
        for item in opt["options"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|o| o["options"].as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(o)))
        {
            if let Some(val) = item["value"].as_str() {
                models.push(json!(val));
            }
        }
    } else if let Some(avail) = r["models"]["availableModels"].as_array() {
        for m in avail {
            if let Some(id) = m["modelId"].as_str().or(m["id"].as_str()).or(m["value"].as_str()) {
                models.push(json!(id));
            }
        }
    }
    if !models.is_empty() {
        emit(json!({"kind": "commands", "models": models}));
    }
}

fn update_modes(st: &mut St, r: &Value, emit: &dyn Fn(Value)) {
    if let Some(opt) = r["configOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["category"] == "mode" && o["type"] == "select")
    {
        st.mode_opt = opt.clone();
        let choices: Vec<Value> = opt["options"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|o| {
                o["options"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(o))
            })
            .filter_map(|o| {
                let val = o["value"].as_str()?;
                let name = o["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(val);
                Some(json!({"value": val, "name": name}))
            })
            .collect();
        if !choices.is_empty() {
            emit(json!({"kind": "modes", "current": opt["currentValue"], "choices": choices}));
            return;
        }
    }
    if let Some(avail) = r["modes"]["availableModes"].as_array() {
        let choices: Vec<Value> = avail
            .iter()
            .filter_map(|m| {
                let id = m["id"].as_str()?;
                let name = m["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(id);
                Some(json!({"value": id, "name": name}))
            })
            .collect();
        if !choices.is_empty() {
            emit(json!({
                "kind": "modes",
                "current": r["modes"]["currentModeId"],
                "choices": choices
            }));
        }
    }
}

fn on_message(
    v: &Value,
    p: &Proc,
    st: &mut St,
    emit: &dyn Fn(Value),
    cwd: &str,
    resume: &str,
    model: &str,
    effort: &str,
    perm_mode: &str,
) {
    let method = v["method"].as_str();
    let id = v.get("id").cloned();
    match (method, id) {
        // A response to one of ours.
        (None, Some(id)) => {
            let Some(m) = id.as_u64().and_then(|i| st.calls.remove(&i)) else { return };
            if let Some(err) = v.get("error") {
                emit(json!({"kind": "error", "text": format!("{m}: {}", err["message"].as_str().unwrap_or(&err.to_string()))}));
                if matches!(m.as_str(), "session/prompt" | "initialize" | "session/new" | "session/load") {
                    emit(json!({"kind": "result", "is_error": true}));
                    emit(json!({"kind": "state", "state": "idle"}));
                }
                return;
            }
            let r = &v["result"];
            match m.as_str() {
                "initialize" => {
                    st.load_session = r["agentCapabilities"]["loadSession"].as_bool().unwrap_or(false);
                    st.prompt_image = r["agentCapabilities"]["promptCapabilities"]["image"].as_bool().unwrap_or(false);
                    let mut params = json!({"cwd": cwd, "mcpServers": st.mcp_servers});
                    if !resume.is_empty() && st.load_session {
                        params["sessionId"] = json!(resume);
                        let _ = call(p, st, "session/load", params);
                    } else {
                        let _ = call(p, st, "session/new", params);
                    }
                }
                "session/new" | "session/load" => {
                    st.session = r["sessionId"].as_str().map(String::from).unwrap_or_else(|| resume.to_string());
                    st.ready = true;
                    emit(json!({"kind": "init", "native_id": st.session, "model": model, "cwd": cwd,
                                "modes": r["modes"]}));
                    update_effort(st, &r["configOptions"], emit);
                    update_models(st, r, emit);
                    update_modes(st, r, emit);
                    let sid = st.session.clone();
                    if !model.is_empty() {
                        if let Some(cid) = st.model_opt["id"].as_str().map(String::from) {
                            let _ = call(p, st, "session/set_config_option", json!({"sessionId": sid, "configId": cid, "value": model}));
                        } else {
                            let _ = call(p, st, "session/set_model", json!({"sessionId": sid, "modelId": model}));
                        }
                    }
                    if !effort.is_empty() {
                        if let Some(cid) = st.effort["id"].as_str().map(String::from) {
                            if st.effort["currentValue"].as_str() != Some(effort) {
                                let _ = call(p, st, "session/set_config_option", json!({"sessionId": sid, "configId": cid, "value": effort}));
                            }
                        }
                    }
                    if !perm_mode.is_empty() && perm_mode != "Default" {
                        let cur = st.mode_opt["currentValue"]
                            .as_str()
                            .or(r["modes"]["currentModeId"].as_str());
                        if cur != Some(perm_mode) {
                            if let Some(cid) = st.mode_opt["id"].as_str().map(String::from) {
                                let _ = call(p, st, "session/set_config_option", json!({"sessionId": sid, "configId": cid, "value": perm_mode}));
                            } else {
                                let _ = call(p, st, "session/set_mode", json!({"sessionId": sid, "modeId": perm_mode}));
                            }
                        }
                    }
                    let q = std::mem::take(&mut st.queued);
                    if q.is_empty() {
                        emit(json!({"kind": "state", "state": "idle"}));
                    }
                    let mut sent = 0;
                    for (t, atts) in q.iter() {
                        match prompt(p, st, t, atts) {
                            Ok(()) => sent += 1,
                            Err(e) => emit(json!({"kind": "error", "text": e})),
                        }
                    }
                    // Nothing went out, so no session/prompt reply will end the turn: end it here.
                    if !q.is_empty() && sent == 0 {
                        emit(json!({"kind": "result", "is_error": true}));
                        emit(json!({"kind": "state", "state": "idle"}));
                    }
                }
                "session/set_config_option" => {
                    update_effort(st, &r["configOptions"], emit);
                    update_models(st, r, emit);
                    update_modes(st, r, emit);
                }
                "session/prompt" => {
                    emit(json!({"kind": "result", "stop_reason": r["stopReason"], "is_error": false}));
                    emit(json!({"kind": "state", "state": "idle"}));
                }
                _ => {}
            }
        }
        // The agent asks us something.
        (Some(m), Some(id)) => {
            if m == "session/request_permission" {
                let tc = &v["params"]["toolCall"];
                let rid = format!("acp-{}", id);
                let opts = v["params"]["options"].as_array().cloned().unwrap_or_default();
                st.perms.insert(rid.clone(), (id, opts.clone()));
                emit(json!({"kind": "permission", "request_id": rid,
                            "tool": tc["title"].as_str().or(tc["kind"].as_str()).unwrap_or("tool"),
                            "input": tc["rawInput"], "options": ["allow", "always", "deny"]}));
            } else {
                let _ = p.write_line(&json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("feather-code does not offer {m}")}}));
            }
        }
        // A notification.
        (Some("session/update"), None) => {
            let u = &v["params"]["update"];
            let key = |st: &St, b: &str| format!("acp:{}:{}:{b}", st.turn, st.seg);
            match u["sessionUpdate"].as_str().unwrap_or("") {
                "agent_message_chunk" => emit(json!({"kind": "delta", "key": key(st, "t"), "block": "text",
                                                      "text": flatten_text(&u["content"])})),
                "agent_thought_chunk" => emit(json!({"kind": "delta", "key": key(st, "r"), "block": "thinking",
                                                      "text": flatten_text(&u["content"])})),
                "user_message_chunk" => {
                    let mut ev = json!({"kind": "user", "text": flatten_text(&u["content"])});
                    let imgs = extract_images(&u["content"]);
                    if !imgs.is_empty() {
                        ev["images"] = json!(imgs);
                    }
                    emit(ev);
                }
                "tool_call" => {
                    st.seg += 1;
                    emit(json!({"kind": "tool", "id": u["toolCallId"],
                                "name": u["title"].as_str().or(u["kind"].as_str()).unwrap_or("tool"),
                                "input": u["rawInput"]}));
                    finish_tool(u, emit);
                }
                "tool_call_update" => finish_tool(u, emit),
                "plan" => emit(json!({"kind": "plan", "entries": u["entries"]})),
                "config_option_update" => {
                    update_effort(st, &u["configOptions"], emit);
                    update_models(st, u, emit);
                    update_modes(st, u, emit);
                }
                "current_mode_update" => {
                    if let Some(mid) = u["currentModeId"].as_str() {
                        emit(json!({"kind": "mode_changed", "mode": mid}));
                    }
                }
                "available_commands_update" => emit(json!({"kind": "commands", "commands": u["availableCommands"]})),
                _ => {}
            }
        }
        _ => {}
    }
}

fn finish_tool(u: &Value, emit: &dyn Fn(Value)) {
    let status = u["status"].as_str().unwrap_or("");
    if status == "completed" || status == "failed" {
        let mut text = flatten_text(&u["content"]);
        if text.is_empty() && !u["rawOutput"].is_null() {
            text = flatten_text(&u["rawOutput"]);
        }
        let mut ev = json!({"kind": "tool_result", "id": u["toolCallId"], "content": text, "is_error": status == "failed"});
        let imgs = extract_images(&u["content"]);
        if !imgs.is_empty() {
            ev["images"] = json!(imgs);
        }
        emit(ev);
    }
}

impl Backend for Acp {
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        if !st.ready {
            st.queued.push((text.to_string(), atts.to_vec()));
            (self.emit)(json!({"kind": "state", "state": "running"}));
            return Ok(());
        }
        prompt(&self.proc, &mut st, text, atts)?;
        (self.emit)(json!({"kind": "state", "state": "running"}));
        Ok(())
    }

    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
        let (id, opts) = self.st.lock().unwrap().perms.remove(request_id).ok_or("no such request")?;
        let want: &[&str] = match decision {
            "always" => &["allow_always", "allow_once"],
            "allow" => &["allow_once", "allow_always"],
            _ => &["reject_once", "reject_always"],
        };
        let pick = want.iter().find_map(|k| opts.iter().find(|o| o["kind"] == *k)).and_then(|o| o["optionId"].as_str());
        let outcome = match pick {
            Some(oid) => json!({"outcome": "selected", "optionId": oid}),
            None => json!({"outcome": "cancelled"}),
        };
        self.proc.write_line(&json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
    }

    fn interrupt(&self) -> Result<(), String> {
        let sid = self.st.lock().unwrap().session.clone();
        self.proc.write_line(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}))
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        let sid = st.session.clone();
        match key {
            "mode" => {
                if let Some(cid) = st.mode_opt["id"].as_str().map(String::from) {
                    call(&self.proc, &mut st, "session/set_config_option",
                        json!({"sessionId": sid, "configId": cid, "value": value}))
                } else {
                    call(&self.proc, &mut st, "session/set_mode",
                        json!({"sessionId": sid, "modeId": value}))
                }
            }
            "model" => {
                if let Some(cid) = st.model_opt["id"].as_str().map(String::from) {
                    call(&self.proc, &mut st, "session/set_config_option",
                        json!({"sessionId": sid, "configId": cid, "value": value}))
                } else {
                    call(&self.proc, &mut st, "session/set_model",
                        json!({"sessionId": sid, "modelId": value}))
                }
            }
            "effort" => {
                let config_id = st.effort["id"].as_str().ok_or("This agent has no effort option")?.to_string();
                call(&self.proc, &mut st, "session/set_config_option",
                    json!({"sessionId": sid, "configId": config_id, "value": value}))
            }
            _ => Err(format!("unknown option {key}")),
        }
    }

    fn stop(&self) {
        self.proc.kill();
    }

    fn pids(&self) -> Vec<u32> {
        vec![self.proc.pid]
    }
}
