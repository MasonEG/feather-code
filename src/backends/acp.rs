//! Agent Client Protocol (JSON-RPC 2.0 over stdio), the protocol `openclaw acp` speaks; any other ACP agent works
//! too (set its command in Settings). We offer no file-system or terminal capabilities, so the agent uses its own.

use super::{b64, extract_images, flatten_text, home, Attachment, Backend, Emit, Proc, StartOpts};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub fn locate_openclaw(explicit: &str) -> Option<String> {
    super::find_program(
        explicit,
        "openclaw",
        &[home()
            .join(".openclaw/bin/openclaw")
            .to_string_lossy()
            .into()],
    )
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
            h.join(".gemini/antigravity/bin/agy")
                .to_string_lossy()
                .into(),
        ],
    )
}

#[derive(Default)]
struct St {
    next_id: u64,
    /// Our requests in flight: id -> (method, the mode it asks for if it is `session/set_mode`).
    calls: HashMap<u64, (String, String)>,
    cwd: String,
    /// The conversation to continue (empty = a new one).
    resume: String,
    /// What to select once the conversation is open.
    model: String,
    want_effort: String,
    want_mode: String,
    session: String,
    /// The conversation is open. Until then messages wait in `queued`.
    ready: bool,
    /// Startup failed; the process is being stopped and the UI has been told.
    failed: bool,
    /// We stopped it, so its exit is no failure.
    stopped: bool,
    /// Between `session/load` and its reply the agent streams the old conversation as normal updates.
    loading: bool,
    /// Show that stream (nothing else has it) instead of dropping it.
    show_replay: bool,
    replay_shown: bool,
    /// `session/cancel` sent and the turn has not ended: new permission requests are answered "cancelled".
    cancelling: bool,
    /// Mode last reported by an agent with the older `session/set_mode` call.
    mode: String,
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
    /// Permission requests in flight: our request_id -> request.
    perms: HashMap<String, Ask>,
    /// What the user always allows, for agents that only offer to allow it once.
    always: HashSet<String>,
    /// Answer requests for our own orchestrator tools ourselves while the agent is in its auto mode.
    auto_subagents: bool,
    /// MCP servers forwarded to `session/new` and `session/load`.
    mcp_servers: Vec<Value>,
}

struct Ask {
    /// The agent's JSON-RPC id.
    id: Value,
    once: Option<String>,
    always: Option<String>,
    reject: Option<String>,
    /// Only set when "always" means remembering a one-time option locally.
    grant: Option<String>,
}

pub struct Acp {
    proc: Arc<Proc>,
    st: Arc<Mutex<St>>,
    emit: Emit,
}

fn call(proc: &Proc, st: &mut St, method: &str, params: Value) -> Result<(), String> {
    st.next_id += 1;
    let mode = params["modeId"].as_str().unwrap_or("").to_string();
    st.calls.insert(st.next_id, (method.to_string(), mode));
    proc.write_line(
        &json!({"jsonrpc": "2.0", "id": st.next_id, "method": method, "params": params}),
    )
}

/// Startup failed: tell the UI, hand back the message that was waiting, and stop the process so that the next
/// message starts a new one.
fn fail(p: &Proc, st: &mut St, emit: &dyn Fn(Value), mut text: String, resume_lost: bool) {
    st.failed = true;
    let unsent = !std::mem::take(&mut st.queued).is_empty();
    if resume_lost {
        text.push_str(" The next message starts a new conversation.");
    }
    if unsent {
        text.push_str(" Your message was not sent.");
    }
    p.kill();
    emit(json!({"kind": "error", "text": text}));
    if unsent {
        emit(json!({"kind": "result", "is_error": true}));
    }
    emit(json!({"kind": "state", "state": "exited", "unsent": unsent, "resume_lost": resume_lost}));
}

/// The MCP server and tool of a call. Antigravity gives them as arguments of its own `call_mcp_tool`; the title is
/// only text.
fn mcp_target(call: &Value) -> Option<(&str, &str)> {
    if call["name"] != "call_mcp_tool" {
        return None;
    }
    let input = &call["rawInput"];
    Some((input["ServerName"].as_str()?, input["ToolName"].as_str()?))
}

/// Build the local key and its description together so the prompt says exactly what we match.
fn local_grant(call: &Value) -> Option<(String, String)> {
    if call["name"] == "call_mcp_tool" {
        let (server, tool) = mcp_target(call)?;
        if server.trim().is_empty() || tool.trim().is_empty() {
            return None;
        }
        return Some((
            json!(["mcp", server, tool]).to_string(),
            format!(
                "Feather remembers {tool} on {server} with any arguments while this agent runs."
            ),
        ));
    }
    let field = if call["name"].is_null() {
        "kind"
    } else {
        "name"
    };
    let name = call[field].as_str().filter(|s| !s.trim().is_empty())?;
    let input = &call["rawInput"];
    (!input.is_null()).then(|| (
        json!([field, name, input]).to_string(),
        format!("Feather remembers the same {field} ({name}) and identical input while this agent runs."),
    ))
}

/// Whether a call goes to the tools that start and manage subagents.
fn is_orchestration(call: &Value) -> bool {
    mcp_target(call).is_some_and(|(server, tool)| {
        server == "feather-orchestrator"
            && crate::orch_mcp::mcp_tools_schema()
                .iter()
                .any(|t| t["name"] == tool)
    })
}

/// A selection travels by ID alone. Ambiguous IDs cannot safely represent a decision.
fn option<'a>(options: &'a [Value], kind: &'a str) -> Option<(&'a str, &'a str)> {
    let (id, name) = options.iter().find_map(|o| {
        let id = o["optionId"].as_str()?;
        (o["kind"] == kind && !id.trim().is_empty()).then(|| {
            let name = o["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(kind);
            (id, name)
        })
    })?;
    (options.iter().filter(|v| v["optionId"] == id).count() == 1).then_some((id, name))
}

fn request_permission(params: &Value, id: Value, p: &Proc, st: &mut St, emit: &dyn Fn(Value)) {
    // A replacement must retire the old prompt even if this call is auto-approved.
    if let Some(old) = st
        .perms
        .iter()
        .find_map(|(token, ask)| (ask.id == id).then(|| token.clone()))
    {
        st.perms.remove(&old);
        emit(json!({"kind":"permission_cancelled", "request_id":old}));
    }
    let tc = &params["toolCall"];
    let opts = params["options"].as_array().map_or(&[][..], Vec::as_slice);
    let once = option(opts, "allow_once").map(|(id, _)| id);
    let native = option(opts, "allow_always");
    // A malformed native option must never turn into a broader local grant.
    let local = once
        .filter(|_| !opts.iter().any(|o| o["kind"] == "allow_always"))
        .and_then(|_| local_grant(tc));
    if let Some(once) = once {
        let mode = st.mode_opt["currentValue"].as_str().unwrap_or(&st.mode);
        let granted = local.as_ref().is_some_and(|(g, _)| st.always.contains(g))
            || (st.auto_subagents && mode == "auto" && is_orchestration(tc));
        if granted && select_option(p, &id, once).is_ok() {
            return;
        }
    }

    let mut options = Vec::new();
    if once.is_some() {
        options.push("allow");
    }
    let (grant, scope) = match (native, local) {
        (Some((_, name)), _) => {
            options.push("always");
            (
                None,
                format!("The ACP agent controls the scope and duration of “{name}”."),
            )
        }
        (None, Some((key, description))) => {
            options.push("always");
            (Some(key), description)
        }
        _ => (
            None,
            "The agent offers no repeat grant for this call.".into(),
        ),
    };
    // Denial can always cancel. Never turn a one-time denial into reject_always.
    options.push("deny");
    let rid = super::permission_id();
    st.perms.insert(
        rid.clone(),
        Ask {
            id,
            once: once.map(str::to_owned),
            always: native.map(|(id, _)| id.to_owned()),
            reject: option(opts, "reject_once").map(|(id, _)| id.to_owned()),
            grant,
        },
    );
    emit(json!({"kind": "permission", "request_id": rid,
                "tool": tc["title"].as_str().or(tc["kind"].as_str()).unwrap_or("tool"),
                "input": tc["rawInput"], "options": options, "grant_scope": scope}));
}

fn select_option(p: &Proc, id: &Value, option: &str) -> Result<(), String> {
    p.write_line(&json!({"jsonrpc": "2.0", "id": id,
        "result": {"outcome": {"outcome": "selected", "optionId": option}}}))
}

fn cancel_permission(p: &Proc, id: &Value) -> Result<(), String> {
    p.write_line(
        &json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": {"outcome": "cancelled"}}}),
    )
}

/// Answers every open permission request with "cancelled", as ACP requires when a turn is cancelled.
fn cancel_permissions(p: &Proc, st: &mut St, emit: &dyn Fn(Value)) {
    for (rid, ask) in std::mem::take(&mut st.perms) {
        let _ = cancel_permission(p, &ask.id);
        emit(json!({"kind": "permission_cancelled", "request_id": rid}));
    }
}

/// Largest image sent inline to an ACP agent.
const MAX_INLINE_IMAGE: u64 = 5 << 20;

/// Prompt blocks: images inline when the agent takes them, everything else as a `resource_link`, then the text.
fn blocks(st: &St, text: &str, atts: &[Attachment]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for a in atts {
        let small = std::fs::metadata(&a.path)
            .map(|m| m.is_file() && m.len() <= MAX_INLINE_IMAGE)
            .unwrap_or(false);
        if st.prompt_image && a.is_api_image() && small {
            let bytes = std::fs::read(&a.path).map_err(|e| format!("{}: {e}", a.path))?;
            out.push(json!({"type": "image", "mimeType": a.mime, "data": b64(&bytes)}));
        } else {
            let name = std::path::Path::new(&a.path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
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
    call(
        proc,
        st,
        "session/prompt",
        json!({"sessionId": sid, "prompt": content}),
    )
}

impl Acp {
    /// `o.program` is the agent command line (e.g. "openclaw acp" or "agy acp"); empty detects by backend.
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Acp, String> {
        let argv: Vec<String> = if o.backend == "antigravity" {
            let trimmed = o.program.trim();
            if trimmed.is_empty() || trimmed == "agy" {
                let p = locate_agy("").ok_or(
                    "Antigravity CLI (agy) not found: install it or set its path in Menu → Connections…",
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
            let p = locate_openclaw("").ok_or(
                "OpenClaw not found: install it or set an ACP agent command in Menu → Connections…",
            )?;
            vec![p, "acp".into()]
        } else {
            o.program.split_whitespace().map(String::from).collect()
        };
        let mut cmd = crate::platform::command(&argv[0]);
        cmd.args(&argv[1..]).args(&o.extra_args).current_dir(&o.cwd);
        for (k, v) in &o.env {
            cmd.env(k, v);
        }

        let st = Arc::new(Mutex::new(St {
            mcp_servers: o.mcp_servers.clone(),
            cwd: o.cwd.clone(),
            resume: o.resume.clone(),
            model: o.model.clone(),
            want_effort: o.effort.clone(),
            want_mode: o.permission_mode.clone(),
            show_replay: o.show_replay,
            auto_subagents: o.auto_subagents,
            ..Default::default()
        }));
        let slot: Arc<Mutex<Option<Arc<Proc>>>> = Arc::new(Mutex::new(None));
        let (s2, st2, st3, e2, e3) = (
            slot.clone(),
            st.clone(),
            st.clone(),
            emit.clone(),
            emit.clone(),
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
                on_message(&v, p, &mut st, &*e2);
            },
            move |code| {
                let (failed, early, unsent) = {
                    let mut st = st3.lock().unwrap();
                    let early = !st.ready && !st.stopped;
                    (
                        st.failed,
                        early,
                        early && !std::mem::take(&mut st.queued).is_empty(),
                    )
                };
                if failed {
                    return; // already reported
                }
                if early {
                    let status = code
                        .map(|c| format!(" with status {c}"))
                        .unwrap_or_default();
                    let lost = if unsent {
                        " Your message was not sent."
                    } else {
                        ""
                    };
                    e3(
                        json!({"kind": "error", "text": format!("The agent exited{status} before it was ready.{lost}")}),
                    );
                }
                if unsent {
                    e3(json!({"kind": "result", "is_error": true}));
                }
                e3(json!({"kind": "state", "state": "exited", "code": code, "unsent": unsent}));
            },
        )?;
        *slot.lock().unwrap() = Some(proc.clone());
        {
            let mut g = st.lock().unwrap();
            call(
                &proc,
                &mut g,
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                    "clientInfo": {"name": "feather-code", "version": env!("CARGO_PKG_VERSION")}
                }),
            )?;
        }
        emit(json!({"kind": "state", "state": "running", "program": argv.join(" ")}));
        Ok(Acp { proc, st, emit })
    }
}

fn update_effort(st: &mut St, opts: &Value, emit: &dyn Fn(Value)) {
    st.effort = opts
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["category"] == "thought_level" && o["type"] == "select")
        .cloned()
        .unwrap_or_default();
    // ACP allows either a flat list or named groups of select values.
    let choices: Vec<&Value> = st.effort["options"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|option| {
            option["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(option))
        })
        .filter(|o| {
            o["value"].is_string() && o["name"].as_str().is_some_and(|name| !name.is_empty())
        })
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
            .flat_map(|o| {
                o["options"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(o))
            })
        {
            if let Some(val) = item["value"].as_str() {
                models.push(json!(val));
            }
        }
    } else if let Some(avail) = r["models"]["availableModels"].as_array() {
        for m in avail {
            if let Some(id) = m["modelId"]
                .as_str()
                .or(m["id"].as_str())
                .or(m["value"].as_str())
            {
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

fn on_message(v: &Value, p: &Proc, st: &mut St, emit: &dyn Fn(Value)) {
    if st.failed {
        return;
    }
    let method = v["method"].as_str();
    let id = v.get("id").cloned();
    match (method, id) {
        // A response to one of ours.
        (None, Some(id)) => {
            let Some((m, mode)) = id.as_u64().and_then(|i| st.calls.remove(&i)) else {
                return;
            };
            if m == "session/prompt" {
                st.cancelling = false;
                cancel_permissions(p, st, emit); // the turn is over, so nobody waits for these
            }
            if let Some(err) = v.get("error") {
                let why = err["message"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                match m.as_str() {
                    "initialize" => fail(
                        p,
                        st,
                        emit,
                        format!("The agent did not start: {why}."),
                        false,
                    ),
                    "session/new" => fail(
                        p,
                        st,
                        emit,
                        format!("The agent could not open a conversation: {why}."),
                        false,
                    ),
                    // Asking for the same conversation again would fail for ever, unless the agent only wants
                    // a login first (-32000, "authentication required").
                    "session/load" => fail(
                        p,
                        st,
                        emit,
                        format!("The agent could not reopen this conversation: {why}."),
                        err["code"] != -32000,
                    ),
                    _ => {
                        emit(json!({"kind": "error", "text": format!("{m}: {why}")}));
                        if m == "session/prompt" {
                            emit(json!({"kind": "result", "is_error": true}));
                            emit(json!({"kind": "state", "state": "idle"}));
                        } else if m == "session/set_mode" && !st.mode.is_empty() {
                            // The UI already shows the refused mode: put the real one back.
                            emit(json!({"kind": "mode_changed", "mode": st.mode}));
                        }
                    }
                }
                return;
            }
            let r = &v["result"];
            match m.as_str() {
                "initialize" => {
                    st.load_session = r["agentCapabilities"]["loadSession"]
                        .as_bool()
                        .unwrap_or(false);
                    st.prompt_image = r["agentCapabilities"]["promptCapabilities"]["image"]
                        .as_bool()
                        .unwrap_or(false);
                    let mut params = json!({"cwd": st.cwd, "mcpServers": st.mcp_servers});
                    if !st.resume.is_empty() && st.load_session {
                        params["sessionId"] = json!(st.resume);
                        st.loading = true;
                        let _ = call(p, st, "session/load", params);
                    } else {
                        let _ = call(p, st, "session/new", params);
                    }
                }
                "session/new" | "session/load" => {
                    st.session = r["sessionId"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| st.resume.clone());
                    st.ready = true;
                    st.loading = false;
                    if std::mem::take(&mut st.replay_shown) {
                        emit(
                            json!({"kind": "note", "text": "End of earlier messages", "replay": true, "archive": true}),
                        );
                    }
                    let (model, effort, perm_mode) = (
                        st.model.clone(),
                        st.want_effort.clone(),
                        st.want_mode.clone(),
                    );
                    st.mode = r["modes"]["currentModeId"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    emit(
                        json!({"kind": "init", "native_id": st.session, "model": model, "cwd": st.cwd,
                                "can_reopen": st.load_session, "modes": r["modes"]}),
                    );
                    update_effort(st, &r["configOptions"], emit);
                    update_models(st, r, emit);
                    update_modes(st, r, emit);
                    let sid = st.session.clone();
                    if !model.is_empty() {
                        if let Some(cid) = st.model_opt["id"].as_str().map(String::from) {
                            let _ = call(
                                p,
                                st,
                                "session/set_config_option",
                                json!({"sessionId": sid, "configId": cid, "value": model}),
                            );
                        } else {
                            let _ = call(
                                p,
                                st,
                                "session/set_model",
                                json!({"sessionId": sid, "modelId": model}),
                            );
                        }
                    }
                    if !effort.is_empty() {
                        if let Some(cid) = st.effort["id"].as_str().map(String::from) {
                            if st.effort["currentValue"].as_str() != Some(effort.as_str()) {
                                let _ = call(
                                    p,
                                    st,
                                    "session/set_config_option",
                                    json!({"sessionId": sid, "configId": cid, "value": effort}),
                                );
                            }
                        }
                    }
                    if !perm_mode.is_empty() && perm_mode != "Default" {
                        let cur = st.mode_opt["currentValue"]
                            .as_str()
                            .or(r["modes"]["currentModeId"].as_str());
                        if cur != Some(perm_mode.as_str()) {
                            if let Some(cid) = st.mode_opt["id"].as_str().map(String::from) {
                                let _ = call(
                                    p,
                                    st,
                                    "session/set_config_option",
                                    json!({"sessionId": sid, "configId": cid, "value": perm_mode}),
                                );
                            } else {
                                let _ = call(
                                    p,
                                    st,
                                    "session/set_mode",
                                    json!({"sessionId": sid, "modeId": perm_mode}),
                                );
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
                        emit(json!({"kind": "state", "state": "idle", "unsent": true}));
                    }
                }
                // Replies `{}`: the mode is now the one we asked for.
                "session/set_mode" => {
                    st.mode = mode;
                    emit(json!({"kind": "mode_changed", "mode": st.mode}));
                }
                "session/set_config_option" => {
                    update_effort(st, &r["configOptions"], emit);
                    update_models(st, r, emit);
                    update_modes(st, r, emit);
                }
                "session/prompt" => {
                    emit(
                        json!({"kind": "result", "stop_reason": r["stopReason"], "is_error": false}),
                    );
                    emit(json!({"kind": "state", "state": "idle"}));
                }
                _ => {}
            }
        }
        // The agent asks us something.
        (Some(m), Some(id)) => {
            if m == "session/request_permission" && st.cancelling {
                let _ = cancel_permission(p, &id);
            } else if m == "session/request_permission" {
                request_permission(&v["params"], id, p, st, emit);
            } else {
                let _ = p.write_line(&json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": format!("feather-code does not offer {m}")}}));
            }
        }
        // A notification.
        (Some("session/update"), None) => {
            let u = &v["params"]["update"];
            let key = |st: &St, b: &str| format!("acp:{}:{}:{b}", st.turn, st.seg);
            // While loading, old messages and tools arrive looking like new ones. Settings are always current.
            let old = st.loading
                && !matches!(
                    u["sessionUpdate"].as_str(),
                    Some(
                        "config_option_update"
                            | "current_mode_update"
                            | "available_commands_update"
                            | "usage_update"
                    )
                );
            if old && !st.show_replay {
                return; // the transcript already came from disk
            }
            let emit: &dyn Fn(Value) = &|mut ev| {
                if old {
                    ev["replay"] = json!(true);
                    ev["archive"] = json!(true);
                }
                emit(ev)
            };
            if old && !std::mem::replace(&mut st.replay_shown, true) {
                emit(json!({"kind": "note", "text": "Earlier messages in this conversation"}));
            }
            match u["sessionUpdate"].as_str().unwrap_or("") {
                "agent_message_chunk" => emit(
                    json!({"kind": "delta", "key": key(st, "t"), "block": "text",
                                                      "text": flatten_text(&u["content"])}),
                ),
                "agent_thought_chunk" => emit(
                    json!({"kind": "delta", "key": key(st, "r"), "block": "thinking",
                                                      "text": flatten_text(&u["content"])}),
                ),
                "user_message_chunk" => {
                    st.seg += 1;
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
                        st.mode = mid.to_string();
                        if st.mode_opt["currentValue"].is_string() {
                            st.mode_opt["currentValue"] = json!(mid);
                        }
                        emit(json!({"kind": "mode_changed", "mode": mid}));
                    }
                }
                "usage_update" => {
                    emit(json!({"kind": "context", "used": u["used"], "window": u["size"]}))
                }
                "available_commands_update" => {
                    emit(json!({"kind": "commands", "commands": u["availableCommands"]}))
                }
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
        if st.failed {
            return Err("The agent did not start. Send the message again to retry.".into());
        }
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
        let mut st = self.st.lock().unwrap();
        let ask = st.perms.get(request_id).ok_or(super::NOT_WAITING)?;
        let selected = match decision {
            "allow" => &ask.once,
            "always" if ask.grant.is_some() => &ask.once,
            "always" => &ask.always,
            "deny" => &ask.reject,
            _ => &None,
        };
        match selected {
            Some(option) => select_option(&self.proc, &ask.id, option)?,
            None => cancel_permission(&self.proc, &ask.id)?,
        }
        let ask = st.perms.remove(request_id).unwrap();
        if decision == "always" {
            st.always.extend(ask.grant);
        }
        Ok(())
    }

    fn interrupt(&self) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        if st.failed {
            return Ok(());
        }
        if !st.ready {
            // Nothing to cancel at the agent yet: the message is still here. Startup goes on for the next one.
            let unsent = !std::mem::take(&mut st.queued).is_empty();
            drop(st);
            (self.emit)(json!({"kind": "state", "state": "idle", "unsent": unsent}));
            return Ok(());
        }
        st.cancelling = st.calls.values().any(|(m, _)| m == "session/prompt");
        let sid = st.session.clone();
        let sent = self.proc.write_line(
            &json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": sid}}),
        );
        cancel_permissions(&self.proc, &mut st, &*self.emit);
        sent
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        let mut st = self.st.lock().unwrap();
        if key == "auto_subagents" {
            st.auto_subagents = value == "allow";
            return Ok(());
        }
        if !st.ready {
            // Applied when the conversation opens.
            match key {
                "mode" => st.want_mode = value.into(),
                "model" => st.model = value.into(),
                "effort" => st.want_effort = value.into(),
                _ => return Err(format!("unknown option {key}")),
            }
            return Ok(());
        }
        let sid = st.session.clone();
        match key {
            "effort" if value.is_empty() => Ok(()), // "default": the agent already has one
            "mode" => {
                if let Some(cid) = st.mode_opt["id"].as_str().map(String::from) {
                    call(
                        &self.proc,
                        &mut st,
                        "session/set_config_option",
                        json!({"sessionId": sid, "configId": cid, "value": value}),
                    )
                } else {
                    call(
                        &self.proc,
                        &mut st,
                        "session/set_mode",
                        json!({"sessionId": sid, "modeId": value}),
                    )
                }
            }
            "model" => {
                if let Some(cid) = st.model_opt["id"].as_str().map(String::from) {
                    call(
                        &self.proc,
                        &mut st,
                        "session/set_config_option",
                        json!({"sessionId": sid, "configId": cid, "value": value}),
                    )
                } else {
                    call(
                        &self.proc,
                        &mut st,
                        "session/set_model",
                        json!({"sessionId": sid, "modelId": value}),
                    )
                }
            }
            "effort" => {
                let config_id = st.effort["id"]
                    .as_str()
                    .ok_or("This agent has no effort option")?
                    .to_string();
                call(
                    &self.proc,
                    &mut st,
                    "session/set_config_option",
                    json!({"sessionId": sid, "configId": config_id, "value": value}),
                )
            }
            _ => Err(format!("unknown option {key}")),
        }
    }

    fn stop(&self) {
        self.st.lock().unwrap().stopped = true;
        self.proc.kill();
    }

    fn pids(&self) -> Vec<u32> {
        vec![self.proc.pid]
    }

    fn stop_groups(&self) -> Vec<u32> {
        self.proc.groups()
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Events, TempDir};
    use super::*;

    /// Speaks just enough ACP. argv: behaviour, file to log what we send to.
    const AGENT: &str = r#"
import json, sys
how, log = sys.argv[1], open(sys.argv[2], "a")
def out(**v): print(json.dumps(dict(jsonrpc="2.0", **v)), flush=True)
def update(kind, **v): out(method="session/update", params={"sessionId": "s1", "update": dict(sessionUpdate=kind, **v)})
def text(t): return {"type": "text", "text": t}
def ask(i): out(id=i, method="session/request_permission", params={"toolCall": {"title": "Run"}, "options": [
    {"optionId": "y", "kind": "allow_once"}, {"optionId": "n", "kind": "reject_once"}]})
modes = {"currentModeId": "default", "availableModes": [{"id": "default"}, {"id": "plan"}, {"id": "auto"}]}
prompt_id = None
if how == "exit": sys.exit(4)
for line in sys.stdin:
    log.write(line); log.flush()
    m = json.loads(line); method = m.get("method"); i = m.get("id")
    if method == "initialize":
        if how == "hang": continue
        if how == "init_fail": out(id=i, error={"code": -32603, "message": "no license"})
        else: out(id=i, result={"agentCapabilities": {"loadSession": True}})
    elif method == "session/new":
        if how == "new_fail": out(id=i, error={"code": -32000, "message": "log in first"})
        else: out(id=i, result={"sessionId": "s1", "modes": modes})
    elif method == "session/load":
        if how == "load_fail": out(id=i, error={"code": -32602, "message": "unknown session"}); continue
        if how == "load_auth": out(id=i, error={"code": -32000, "message": "log in first"}); continue
        update("available_commands_update", availableCommands=[{"name": "c"}])
        update("usage_update", used=53000, size=200000)
        update("user_message_chunk", content=text("old question"))
        update("agent_message_chunk", content=text("old answer"))
        update("tool_call", toolCallId="t0", title="old tool", status="completed")
        out(id=i, result={"modes": modes})
    elif method == "session/set_mode":
        if m["params"]["modeId"] == "bad": out(id=i, error={"code": -32602, "message": "no such mode"})
        else: out(id=i, result={})
    elif method == "session/prompt":
        if how == "perm": prompt_id = i; ask(77); continue
        if how == "choices":
            prompt_id = i
            out(id=90, method="session/request_permission", params=json.loads(m["params"]["prompt"][0]["text"]))
            continue
        if how == "mcp":
            prompt_id = i
            server, tool, title = m["params"]["prompt"][0]["text"].split()
            out(id=90, method="session/request_permission", params={"toolCall": {"name": "call_mcp_tool", "title": title,
                "rawInput": {"ServerName": server, "ToolName": tool, "Arguments": {"n": i}}}, "options": [
                {"optionId": "y", "kind": "allow_once"}, {"optionId": "n", "kind": "reject_once"}]}); continue
        update("agent_message_chunk", content=text("one"))
        update("tool_call", toolCallId="t1", title="tool", status="completed")
        update("agent_message_chunk", content=text("two"))
        out(id=i, result={"stopReason": "end_turn"})
    elif method == "session/cancel":
        ask(78)
    elif i == 90:
        out(id=prompt_id, result={"stopReason": "end_turn"})
    elif i == 78:
        out(id=prompt_id, result={"stopReason": "cancelled"})
"#;

    struct Fake {
        acp: Acp,
        ev: Events,
        dir: TempDir,
    }

    impl Fake {
        fn start(how: &str, opts: StartOpts) -> Fake {
            let dir = TempDir::new();
            let d = dir.0.display();
            std::fs::write(dir.0.join("agent.py"), AGENT).unwrap();
            let ev = Events::default();
            let opts = StartOpts {
                backend: "acp".into(),
                cwd: d.to_string(),
                program: format!("python3 {d}/agent.py {how} {d}/log"),
                ..opts
            };
            Fake {
                acp: Acp::start(&opts, ev.emit()).unwrap(),
                ev,
                dir,
            }
        }

        /// What the agent received.
        fn log(&self) -> Vec<Value> {
            std::fs::read_to_string(self.dir.0.join("log"))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        fn wait_state(&self, state: &str) -> Value {
            self.ev
                .wait(state, |v| v["kind"] == "state" && v["state"] == state)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.acp.stop();
        }
    }

    fn resuming(show_replay: bool) -> StartOpts {
        StartOpts {
            resume: "s1".into(),
            show_replay,
            ..Default::default()
        }
    }

    #[test]
    fn a_failed_startup_reports_once_returns_the_message_and_stops_the_process() {
        for (how, resume, why, lost) in [
            ("init_fail", "", "no license", false),
            ("new_fail", "", "log in first", false),
            ("load_fail", "s1", "unknown session", true),
            ("load_auth", "s1", "log in first", false),
            ("exit", "", "status 4", false),
        ] {
            let f = Fake::start(
                how,
                StartOpts {
                    resume: resume.into(),
                    ..Default::default()
                },
            );
            f.acp.send("hello", &[]).ok();
            let end = f.wait_state("exited");
            assert_eq!(end["unsent"], true, "{how}");
            assert_eq!(end["resume_lost"] == true, lost, "{how}");
            assert!(
                f.acp.proc.write_line(&json!(1)).is_err() || how == "exit",
                "{how}: still open"
            );
            std::thread::sleep(std::time::Duration::from_millis(400)); // a second report would come with the exit
            assert_eq!(f.ev.count(|v| v["state"] == "exited"), 1, "{how}");
            let errors: Vec<Value> =
                f.ev.all()
                    .into_iter()
                    .filter(|v| v["kind"] == "error")
                    .collect();
            assert_eq!(errors.len(), 1, "{how}: {errors:?}");
            assert!(
                errors[0]["text"].as_str().unwrap().contains(why),
                "{how}: {errors:?}"
            );
        }
    }

    #[test]
    fn interrupting_before_the_session_exists_returns_the_message() {
        let f = Fake::start("hang", StartOpts::default());
        f.acp.send("hello", &[]).unwrap();
        f.acp.interrupt().unwrap();
        assert_eq!(f.wait_state("idle")["unsent"], true);
        assert!(f.acp.st.lock().unwrap().queued.is_empty());
        f.acp.interrupt().unwrap();
        assert_eq!(f.ev.count(|v| v["unsent"] == true), 1);
        assert!(!f.log().iter().any(|m| m["method"] == "session/cancel"));
    }

    #[test]
    fn interrupting_cancels_open_and_late_permission_requests() {
        let f = Fake::start("perm", StartOpts::default());
        f.acp.send("go", &[]).unwrap();
        let ask = f.ev.wait("permission", |v| v["kind"] == "permission");
        assert_eq!(ask["options"], json!(["allow", "deny"]));
        assert!(ask["grant_scope"].as_str().unwrap().contains("no repeat"));
        f.acp.interrupt().unwrap();
        let gone =
            f.ev.wait("cancelled", |v| v["kind"] == "permission_cancelled");
        assert_eq!(gone["request_id"], ask["request_id"]);
        // The agent asks again after the cancel, and ends the turn only when that is answered too.
        let end = f.ev.wait("result", |v| v["kind"] == "result");
        assert_eq!(end["stop_reason"], "cancelled");
        assert_eq!(f.ev.count(|v| v["kind"] == "permission"), 1);
        let answers: Vec<Value> = f
            .log()
            .into_iter()
            .filter(|m| m.get("method").is_none())
            .collect();
        assert_eq!(
            answers.iter().map(|m| m["id"].clone()).collect::<Vec<_>>(),
            [77, 78]
        );
        assert!(answers
            .iter()
            .all(|m| m["result"]["outcome"]["outcome"] == "cancelled"));
        assert!(f
            .acp
            .respond(ask["request_id"].as_str().unwrap(), "allow")
            .is_err());
    }

    /// Runs a turn that asks once and returns how often the user was asked in total.
    fn ask_turn(f: &Fake, call: &str, answer: &str) -> usize {
        let results = |f: &Fake| f.ev.count(|v| v["kind"] == "result");
        let asked = |f: &Fake| f.ev.count(|v| v["kind"] == "permission");
        let (done, before) = (results(f), asked(f));
        f.acp.send(call, &[]).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while results(f) == done {
            assert!(std::time::Instant::now() < end, "{call}: no end");
            if asked(f) > before {
                let ask =
                    f.ev.all()
                        .into_iter()
                        .rev()
                        .find(|e| e["kind"] == "permission")
                        .unwrap();
                f.acp
                    .respond(ask["request_id"].as_str().unwrap(), answer)
                    .ok();
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        asked(f)
    }

    #[test]
    fn always_holds_for_an_agent_that_only_offers_once() {
        let f = Fake::start("mcp", StartOpts::default());
        assert_eq!(ask_turn(&f, "srv go a", "allow"), 1);
        let ask = f.ev.wait("permission", |v| v["kind"] == "permission");
        assert_eq!(ask["options"], json!(["allow", "always", "deny"]));
        assert_eq!(
            ask["grant_scope"],
            "Feather remembers go on srv with any arguments while this agent runs."
        );
        assert_eq!(ask_turn(&f, "srv go a", "always"), 2);
        // Other arguments and another title are the same tool; another tool or server is not.
        assert_eq!(ask_turn(&f, "srv go b", "deny"), 2);
        assert_eq!(ask_turn(&f, "srv stop a", "deny"), 3);
        assert_eq!(ask_turn(&f, "other go a", "deny"), 4);
        let command = |c: &str| json!({"name": "run_command", "rawInput": {"CommandLine": c}});
        assert_ne!(local_grant(&command("ls")), local_grant(&command("rm x")));
        assert_eq!(local_grant(&json!({"title": "Run"})), None);
        assert_eq!(
            local_grant(&json!({"name":"call_mcp_tool","rawInput":{}})),
            None
        );
    }

    #[test]
    fn local_grants_require_a_valid_once_option_and_match_identical_inputs() {
        let f = Fake::start("choices", StartOpts::default());
        let request = |arg: &str, opts: Value| {
            json!({
                "toolCall":{"name":"run_command","rawInput":{"command":arg}}, "options":opts
            })
            .to_string()
        };
        let once = json!([{"kind":"allow_once","optionId":"yes"}]);
        assert_eq!(ask_turn(&f, &request("one", json!([])), "always"), 1);
        assert!(f.acp.st.lock().unwrap().always.is_empty());
        assert_eq!(ask_turn(&f, &request("one", once.clone()), "always"), 2);
        assert_eq!(ask_turn(&f, &request("one", once.clone()), "deny"), 2);
        assert_eq!(ask_turn(&f, &request("two", once), "deny"), 3);
        let asks: Vec<_> =
            f.ev.all()
                .into_iter()
                .filter(|e| e["kind"] == "permission")
                .collect();
        assert_eq!(asks[0]["options"], json!(["deny"]));
        assert!(asks[1]["grant_scope"]
            .as_str()
            .unwrap()
            .contains("identical input"));
        let replies: Vec<_> = f
            .log()
            .into_iter()
            .filter(|v| v["id"] == 90)
            .map(|v| v["result"]["outcome"].clone())
            .collect();
        assert_eq!(replies[0]["outcome"], "cancelled");
        assert_eq!(replies[1]["optionId"], "yes");
        assert_eq!(replies[2]["optionId"], "yes");
        assert_eq!(replies[3]["outcome"], "cancelled");
    }

    #[test]
    fn only_explicit_always_can_select_a_native_repeat_grant() {
        let f = Fake::start(
            "choices",
            StartOpts {
                permission_mode: "auto".into(),
                auto_subagents: true,
                ..Default::default()
            },
        );
        f.ev.wait("auto mode", |v| {
            v["kind"] == "mode_changed" && v["mode"] == "auto"
        });
        let request = |opts: Value| {
            json!({
                "toolCall":{"name":"call_mcp_tool","rawInput":{
                    "ServerName":"feather-orchestrator", "ToolName":"spawn_subagent"}},
                "options":opts
            })
            .to_string()
        };
        let native = json!({"kind":"allow_always","optionId":"remember","name":"Allow in project"});
        let call = request(json!([native, {"kind":"reject_always","optionId":"never"}]));
        assert_eq!(ask_turn(&f, &call, "allow"), 1);
        let ask = f.ev.wait("permission", |v| v["kind"] == "permission");
        assert_eq!(ask["options"], json!(["always", "deny"]));
        let scope = ask["grant_scope"].as_str().unwrap();
        assert!(scope.contains("Allow in project") && scope.contains("ACP agent"));
        assert_eq!(ask_turn(&f, &call, "deny"), 2);
        assert_eq!(ask_turn(&f, &call, "always"), 3);
        assert!(f.acp.st.lock().unwrap().always.is_empty());
        assert_eq!(
            ask_turn(
                &f,
                &request(json!([native, {"kind":"allow_once","optionId":"once"}])),
                "deny"
            ),
            3
        );
        let replies: Vec<_> = f
            .log()
            .into_iter()
            .filter(|v| v["id"] == 90)
            .map(|v| v["result"]["outcome"].clone())
            .collect();
        assert_eq!(replies[0]["outcome"], "cancelled");
        assert_eq!(replies[1]["outcome"], "cancelled");
        assert_eq!(replies[2]["optionId"], "remember");
        assert_eq!(replies[3]["optionId"], "once");
    }

    #[test]
    fn replacement_retires_the_previous_acp_review() {
        let f = Fake::start("choices", StartOpts::default());
        let agent = &f.acp;
        for cmd in ["ls", "pwd"] {
            request_permission(
                &json!({"toolCall":{"name":"run_command","rawInput":{"command":cmd}},
                "options":[{"kind":"allow_once","optionId":"once"}]}),
                json!(90),
                &agent.proc,
                &mut agent.st.lock().unwrap(),
                &*agent.emit,
            );
        }
        let events: Vec<_> =
            f.ev.all()
                .into_iter()
                .filter(|e| e["request_id"].is_string())
                .collect();
        let old = events[0]["request_id"].as_str().unwrap();
        assert_eq!(
            events[1],
            json!({"kind":"permission_cancelled","request_id":old})
        );
        assert_eq!(
            agent.respond(old, "always").unwrap_err(),
            super::super::NOT_WAITING
        );
        let st = agent.st.lock().unwrap();
        assert!(st.always.is_empty());
        assert_eq!(st.perms.len(), 1);
        assert!(st
            .perms
            .contains_key(events[2]["request_id"].as_str().unwrap()));
    }

    #[test]
    fn ambiguous_native_grants_cannot_fall_back_to_local_grants() {
        let f = Fake::start("choices", StartOpts::default());
        let params = json!({"toolCall":{"name":"run_command","rawInput":{"command":"ls"}},
            "options":[{"kind":"allow_once","optionId":"once"},
                       {"kind":"allow_always","optionId":"dup"},
                       {"kind":"reject_once","optionId":"dup"}]});
        assert_eq!(ask_turn(&f, &params.to_string(), "always"), 1);
        let ask = f.ev.wait("permission", |v| v["kind"] == "permission");
        assert_eq!(ask["options"], json!(["allow", "deny"]));
        assert!(f.acp.st.lock().unwrap().always.is_empty());
    }

    #[test]
    fn missing_or_ambiguous_acp_choices_never_authorize_calls() {
        let f = Fake::start("choices", StartOpts::default());
        for (i, params) in [
            json!({"toolCall":{"name":"unknown","rawInput":{}}}),
            json!({"options":[{"kind":"allow_once"},{"kind":"allow_always","optionId":" "}]}),
            json!({"options":[{"kind":"allow_once","optionId":"a"},{"kind":"allow_always","optionId":"a"}]}),
        ].iter().enumerate() {
            assert_eq!(ask_turn(&f, &params.to_string(), "allow"), i + 1);
        }
        assert_eq!(
            f.ev.count(|v| v["kind"] == "permission" && v["options"] == json!(["deny"])),
            3
        );
        assert_eq!(
            f.log()
                .iter()
                .filter(|v| v["result"]["outcome"]["outcome"] == "cancelled")
                .count(),
            3
        );
    }

    #[test]
    fn auto_mode_starts_subagents_without_asking_if_the_setting_says_so() {
        let spawn = "feather-orchestrator spawn_subagent t";
        let start = |mode: &str, auto_subagents| {
            let f = Fake::start(
                "mcp",
                StartOpts {
                    permission_mode: mode.into(),
                    auto_subagents,
                    ..Default::default()
                },
            );
            if mode == "auto" {
                f.ev.wait("auto mode", |v| {
                    v["kind"] == "mode_changed" && v["mode"] == "auto"
                });
            }
            f
        };
        let f = start("auto", true);
        assert_eq!(ask_turn(&f, spawn, "deny"), 0);
        assert_eq!(ask_turn(&f, "feather-orchestrator made_up t", "deny"), 1);
        assert_eq!(ask_turn(&f, "srv spawn_subagent t", "deny"), 2);
        f.acp.set_option("auto_subagents", "ask").unwrap();
        assert_eq!(ask_turn(&f, spawn, "deny"), 3);
        assert_eq!(ask_turn(&start("auto", false), spawn, "deny"), 1);
        assert_eq!(ask_turn(&start("default", true), spawn, "deny"), 1);
        // A command that only looks like it.
        let fake = json!({"name": "run_command", "title": "MCP Tool spawn_subagent",
            "rawInput": {"ServerName": "feather-orchestrator", "ToolName": "spawn_subagent"}});
        assert!(!is_orchestration(&fake));
    }

    #[test]
    fn resuming_drops_the_replay_when_the_transcript_is_already_here() {
        let f = Fake::start("ok", resuming(false));
        f.acp.send("new", &[]).unwrap();
        f.ev.wait("result", |v| v["kind"] == "result");
        assert_eq!(
            f.ev.count(|v| v["replay"] == true || v["kind"] == "user"),
            0
        );
        assert_eq!(f.ev.count(|v| v["kind"] == "commands"), 1);
        let context = f.ev.wait("context", |v| v["kind"] == "context");
        assert_eq!(
            context,
            json!({"kind": "context", "used": 53_000, "window": 200_000})
        );
        let ev = f.ev.all();
        let texts: Vec<&Value> = ev.iter().filter(|v| v["kind"] == "delta").collect();
        assert_eq!(
            (&texts[0]["text"], &texts[1]["text"], texts.len()),
            (&json!("one"), &json!("two"), 2)
        );
        assert_ne!(texts[0]["key"], texts[1]["key"]);
        assert_eq!(ev.iter().filter(|v| v["kind"] == "tool").count(), 1);
    }

    #[test]
    fn resuming_shows_the_replay_marked_as_old_when_nothing_else_has_it() {
        let f = Fake::start("ok", resuming(true));
        f.acp.send("new", &[]).unwrap();
        f.ev.wait("result", |v| v["kind"] == "result");
        let old: Vec<String> =
            f.ev.all()
                .iter()
                .filter(|v| v["replay"] == true)
                .map(|v| v["kind"].as_str().unwrap().to_string())
                .collect();
        assert_eq!(
            old,
            ["note", "user", "delta", "tool", "tool_result", "note"]
        );
        assert_eq!(
            f.ev.count(|v| v["kind"] == "tool" && v["replay"] != true),
            1
        );
    }

    #[test]
    fn the_older_set_mode_call_confirms_or_reverts_the_mode() {
        let f = Fake::start(
            "ok",
            StartOpts {
                permission_mode: "plan".into(),
                ..Default::default()
            },
        );
        f.ev.wait("plan mode", |v| {
            v["kind"] == "mode_changed" && v["mode"] == "plan"
        });
        f.acp.set_option("mode", "default").unwrap();
        f.ev.wait("default mode", |v| {
            v["kind"] == "mode_changed" && v["mode"] == "default"
        });
        f.acp.set_option("mode", "bad").unwrap();
        f.ev.wait("error", |v| v["kind"] == "error");
        // Sent right after the error, under the same lock that this takes.
        drop(f.acp.st.lock().unwrap());
        let modes: Vec<Value> =
            f.ev.all()
                .into_iter()
                .filter(|v| v["kind"] == "mode_changed")
                .map(|v| v["mode"].clone())
                .collect();
        assert_eq!(modes, ["plan", "default", "default"]);
    }
}
