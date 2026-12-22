//! Claude Code, driven through `claude -p --input-format stream-json --output-format stream-json`.
//! Permission prompts arrive as `control_request` / `can_use_tool` on stdout (with `--permission-prompt-tool stdio`)
//! and are answered with a `control_response` on stdin.

use super::{at_mentions, b64, extract_images, flatten_text, home, version_key, Attachment, Backend, Emit, Proc, StartOpts};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Where the CLI lives: $PATH, the npm/native installers' spots, then the copy the Claude desktop app keeps.
pub fn locate(explicit: &str) -> Option<String> {
    let h = home();
    let mut fb: Vec<String> = vec![
        h.join(".claude/local/claude").to_string_lossy().into(),
        h.join(".local/bin/claude").to_string_lossy().into(),
    ];
    let mut desktop: Vec<String> = Vec::new();
    if let Ok(vers) = std::fs::read_dir(h.join(".config/Claude/claude-code")) {
        for v in vers.flatten() {
            if let Ok(hs) = std::fs::read_dir(v.path()) {
                for x in hs.flatten() {
                    let p = x.path().join("claude");
                    if p.is_file() {
                        desktop.push(p.to_string_lossy().into());
                    }
                }
            }
        }
    }
    desktop.sort_by_key(|p| version_key(p));
    fb.extend(desktop);
    super::find_program(explicit, "claude", &fb)
}

/// Shared by live sessions and by history replay: turns one stream-json line into UI events.
#[derive(Default)]
pub struct Mapper {
    /// Message being streamed, per parent tool use ("" = the main thread): parallel subagents stream at once.
    cur_msg: HashMap<String, String>,
    streamed: HashSet<String>,
    /// Permission requests in flight: request_id -> (input, suggestions).
    pub pending: HashMap<String, (Value, Value)>,
    /// Last "running"/"idle" sent, so the CLI's own session-state events and `result` do not repeat it.
    pub state: &'static str,
}

/// Agent tool result summary from `tool_use_result` (live) or `toolUseResult` (transcripts); never the
/// prompt or content, which are large.
fn agent_meta(o: &Value) -> Value {
    let Some(r) = o.get("tool_use_result").or(o.get("toolUseResult")).filter(|r| r.is_object()) else { return Value::Null };
    if r.get("agentId").is_none() && r["status"] != "async_launched" {
        return Value::Null;
    }
    let mut m = serde_json::Map::new();
    for k in ["agentId", "agentType", "status", "totalTokens", "totalToolUseCount", "totalDurationMs", "resolvedModel", "outputFile"] {
        if let Some(v) = r.get(k).filter(|v| !v.is_null()) {
            m.insert(k.into(), v.clone());
        }
    }
    Value::Object(m)
}

impl Mapper {
    /// Emits a running/idle state unless it is the one last sent.
    pub fn set_state(&mut self, s: &'static str, emit: &dyn Fn(Value)) {
        if self.state != s {
            self.state = s;
            emit(json!({"kind": "state", "state": s}));
        }
    }

    pub fn line(&mut self, o: &Value, emit: &dyn Fn(Value), live: bool) -> Option<Value> {
        let t = o.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let parent = o.get("parent_tool_use_id").cloned().unwrap_or(Value::Null);
        let pkey = parent.as_str().unwrap_or("").to_string();
        match t {
            "system" => match o.get("subtype").and_then(|s| s.as_str()) {
                Some("init") => emit(json!({
                    "kind": "init",
                    "native_id": o["session_id"],
                    "model": o["model"],
                    "cwd": o["cwd"],
                    "tools": o.get("tools").and_then(|t| t.as_array()).map(|a| a.len()).unwrap_or(0),
                    "mcp": o["mcp_servers"],
                    "permission_mode": o["permissionMode"],
                })),
                Some("compact_boundary") => emit(json!({"kind": "note", "text": "Context compacted"})),
                Some("task_started") => emit(json!({
                    "kind": "task", "op": "start", "task_id": o["task_id"], "tool_use_id": o["tool_use_id"],
                    "description": o["description"], "subagent_type": o["subagent_type"], "task_type": o["task_type"],
                    "background": o["is_backgrounded"].as_bool().unwrap_or(false), "depth": o["spawn_depth"],
                    "parent_task": o["parent_task_id"], "workflow": o["workflow_name"],
                    "ambient": o["ambient"].as_bool().unwrap_or(false) || o["skip_transcript"].as_bool().unwrap_or(false),
                    "parent": parent,
                })),
                Some("task_progress") => emit(json!({
                    "kind": "task", "op": "progress", "task_id": o["task_id"], "tool_use_id": o["tool_use_id"],
                    "description": o["description"], "tokens": o["usage"]["total_tokens"], "tools": o["usage"]["tool_uses"],
                    "ms": o["usage"]["duration_ms"], "last_tool": o["last_tool_name"], "summary": o["summary"],
                    "parent": parent,
                })),
                Some("task_updated") => emit(json!({
                    "kind": "task", "op": "update", "task_id": o["task_id"], "patch": o["patch"], "parent": parent,
                })),
                Some("task_notification") => emit(json!({
                    "kind": "task", "op": "end", "task_id": o["task_id"], "tool_use_id": o["tool_use_id"],
                    "status": o["status"], "summary": o["summary"], "output_file": o["output_file"],
                    "tokens": o["usage"]["total_tokens"], "tools": o["usage"]["tool_uses"], "ms": o["usage"]["duration_ms"],
                    "parent": parent,
                })),
                Some("background_tasks_changed") => emit(json!({
                    "kind": "tasks", "tasks": if o["tasks"].is_array() { o["tasks"].clone() } else { json!([]) },
                })),
                // Only with CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS: turns the CLI starts on its own (after a
                // background task ends) would otherwise run while the tab says idle. requires_action is
                // covered by the permission event.
                Some("session_state_changed") if live => match o["state"].as_str() {
                    Some("idle") => self.set_state("idle", emit),
                    Some("running") => self.set_state("running", emit),
                    _ => {}
                },
                _ => {}
            },
            "tool_progress" if live => emit(json!({
                "kind": "tool_progress", "id": o["tool_use_id"], "secs": o["elapsed_time_seconds"],
                "parent": parent, "task_id": o["task_id"],
            })),
            "stream_event" => {
                let e = &o["event"];
                match e.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "message_start" => {
                        self.cur_msg.insert(pkey, e["message"]["id"].as_str().unwrap_or("").to_string());
                    }
                    "content_block_delta" => {
                        let idx = e["index"].as_u64().unwrap_or(0);
                        let d = &e["delta"];
                        let (block, text) = match d["type"].as_str() {
                            Some("text_delta") => ("text", d["text"].as_str()),
                            Some("thinking_delta") => ("thinking", d["thinking"].as_str()),
                            _ => ("", None),
                        };
                        if let Some(text) = text {
                            let msg = self.cur_msg.get(&pkey).cloned().unwrap_or_default();
                            self.streamed.insert(msg.clone());
                            emit(json!({"kind": "delta", "key": format!("{msg}:{idx}"),
                                        "block": block, "text": text, "parent": parent}));
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                let m = &o["message"];
                let id = m["id"].as_str().unwrap_or("").to_string();
                let was_streamed = self.streamed.contains(&id);
                if let Some(content) = m["content"].as_array() {
                    for (i, b) in content.iter().enumerate() {
                        match b["type"].as_str() {
                            Some("text") | Some("thinking") if !was_streamed => {
                                let block = b["type"].as_str().unwrap();
                                let text = b.get("text").or(b.get("thinking")).and_then(|t| t.as_str()).unwrap_or("");
                                if !text.is_empty() {
                                    emit(json!({"kind": "block", "key": format!("{id}:{i}:{}", o["uuid"]),
                                                "block": block, "text": text, "parent": parent}));
                                }
                            }
                            Some("tool_use") | Some("server_tool_use") => emit(json!({
                                "kind": "tool", "id": b["id"], "name": b["name"], "input": b["input"], "parent": parent
                            })),
                            _ => {}
                        }
                    }
                }
            }
            "user" => {
                let c = &o["message"]["content"];
                let meta_line = o.get("isMeta").and_then(|v| v.as_bool()) == Some(true);
                // Live user echoes are drawn by the UI itself; a subagent's prompt shows in its lane.
                let show_text = !live && parent.is_null() && !meta_line;
                if let Some(s) = c.as_str() {
                    if show_text && !is_meta_text(s) {
                        emit(json!({"kind": "user", "text": s}));
                    }
                } else if let Some(a) = c.as_array() {
                    let mut meta = agent_meta(o);
                    let mut texts: Vec<&str> = Vec::new();
                    let mut images = Vec::new();
                    for b in a {
                        match b["type"].as_str() {
                            Some("tool_result") => {
                                let mut ev = json!({
                                    "kind": "tool_result", "id": b["tool_use_id"],
                                    "content": flatten_text(&b["content"]),
                                    "is_error": b["is_error"].as_bool().unwrap_or(false), "parent": parent
                                });
                                let imgs = extract_images(&b["content"]);
                                if !imgs.is_empty() {
                                    ev["images"] = json!(imgs);
                                }
                                // One result summary per message: it goes with its (normally only) tool_result.
                                if !meta.is_null() {
                                    ev["meta"] = std::mem::take(&mut meta);
                                }
                                emit(ev);
                            }
                            Some("text") if show_text => {
                                let s = b["text"].as_str().unwrap_or("");
                                if !is_meta_text(s) {
                                    texts.push(s);
                                }
                            }
                            Some("image") if show_text => images.extend(extract_images(b)),
                            _ => {}
                        }
                    }
                    if !texts.is_empty() || !images.is_empty() {
                        let mut ev = json!({"kind": "user", "text": texts.join("\n")});
                        if !images.is_empty() {
                            ev["images"] = json!(images);
                        }
                        emit(ev);
                    }
                }
            }
            "result" => {
                emit(json!({
                    "kind": "result",
                    "cost": o["total_cost_usd"],
                    "duration_ms": o["duration_ms"],
                    "usage": o["usage"],
                    "is_error": o["is_error"],
                    "text": if o["is_error"].as_bool() == Some(true) { o["result"].clone() } else { Value::Null },
                    "stop_reason": o["stop_reason"],
                }));
                self.set_state("idle", emit);
            }
            "rate_limit_event" => {
                emit(json!({"kind": "limits", "windows": o["rate_limit_info"]["unifiedWindows"]}));
            }
            "control_request" => {
                let rid = o["request_id"].as_str().unwrap_or("").to_string();
                let r = &o["request"];
                if r["subtype"].as_str() == Some("can_use_tool") {
                    self.pending.insert(rid.clone(), (r["input"].clone(), r["permission_suggestions"].clone()));
                    emit(json!({
                        "kind": "permission", "request_id": rid, "tool": r["tool_name"], "input": r["input"],
                        "reason": r["decision_reason"], "options": ["allow", "always", "deny"],
                        "tool_use_id": r["tool_use_id"], "agent_id": r["agent_id"],
                        "title": r["title"], "description": r["description"],
                    }));
                } else {
                    // Hooks and SDK MCP servers are not ours: say so, or the CLI waits forever.
                    return Some(json!({"type": "control_response", "response": {
                        "subtype": "error", "request_id": rid,
                        "error": format!("feather-code does not handle {}", r["subtype"])}}));
                }
            }
            "control_response" => {
                let r = &o["response"];
                let rid = r["request_id"].as_str().unwrap_or("");
                let init = rid == "fc-init" || rid == "fc-init2";
                if init && r["subtype"].as_str() != Some("error") {
                    let cmds: Vec<Value> = r["response"]["commands"]
                        .as_array()
                        .map(|a| a.iter().map(|c| json!({"name": c["name"], "description": c["description"]})).collect())
                        .unwrap_or_default();
                    let agents: Vec<Value> = r["response"]["agents"]
                        .as_array()
                        .map(|a| a.iter().map(|x| json!({"name": x["name"], "description": x["description"], "model": x["model"]})).collect())
                        .unwrap_or_default();
                    let models = &r["response"]["models"];
                    emit(json!({"kind": "commands", "commands": cmds, "models": models,
                                "efforts": model_efforts(models), "agents": agents}));
                } else if rid == "fc-init" {
                    // An older CLI may refuse the newer initialize fields: ask again without them.
                    return Some(json!({"type": "control_request", "request_id": "fc-init2", "request": {"subtype": "initialize"}}));
                } else if r["subtype"].as_str() == Some("error") {
                    emit(json!({"kind": "error", "text": r["error"]}));
                }
            }
            _ => {}
        }
        None
    }
}

/// Lines Claude Code stores in the transcript that are not things the person typed.
fn is_meta_text(s: &str) -> bool {
    let s = s.trim_start();
    s.starts_with("<command-") || s.starts_with("<local-command") || s.starts_with("<system-reminder")
        || s.starts_with("Caveat: The messages below") || s.starts_with("[Request interrupted")
}

/// Largest image sent inline: 3.75 MB raw is 5 MB as base64, the API's limit per image.
const MAX_INLINE_IMAGE: u64 = 3_932_160;

/// A user message's content: image blocks for the image types the API takes, `@path` mentions (read by Claude
/// Code itself) for other files and oversized images, then the text.
fn content_blocks(text: &str, atts: &[Attachment]) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    let mut mention: Vec<&str> = Vec::new();
    for a in atts {
        let inline = a.is_api_image()
            && std::fs::metadata(&a.path).map(|m| m.is_file() && m.len() <= MAX_INLINE_IMAGE).unwrap_or(false);
        if inline {
            let bytes = std::fs::read(&a.path).map_err(|e| format!("{}: {e}", a.path))?;
            blocks.push(json!({"type": "image", "source": {"type": "base64", "media_type": a.mime, "data": b64(&bytes)}}));
        } else {
            mention.push(&a.path);
        }
    }
    let mut body = at_mentions(mention.into_iter());
    if !text.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(text);
    }
    // Claude refuses an empty text block; leave it out when an image carries the message.
    if !body.is_empty() || blocks.is_empty() {
        blocks.push(json!({"type": "text", "text": if body.is_empty() { "(see attached)" } else { &body }}));
    }
    Ok(blocks)
}

fn model_efforts(models: &Value) -> serde_json::Map<String, Value> {
    let Some(models) = models.as_array() else { return Default::default() };
    let reports_support = models.iter().any(|m| m["supportsEffort"].is_boolean());
    models.iter().filter_map(|m| {
        let name = m["value"].as_str()?.to_string();
        if let Some(levels) = m["supportedEffortLevels"].as_array() {
            Some((name, json!(levels.iter().filter_map(Value::as_str).collect::<Vec<_>>())))
        } else if m["supportsEffort"] == false || (reports_support && m["supportsEffort"].is_null()) {
            Some((name, json!([])))
        } else {
            None
        }
    }).collect()
}

pub struct Claude {
    proc: Arc<Proc>,
    mapper: Arc<Mutex<Mapper>>,
    seq: Mutex<u64>,
    emit: Emit,
}

impl Claude {
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Claude, String> {
        let prog = locate(&o.program).ok_or("Claude Code CLI not found: install it or set its path in Settings")?;
        let mut cmd = Command::new(&prog);
        cmd.current_dir(&o.cwd).args([
            "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--include-partial-messages", "--permission-prompt-tool", "stdio",
        ]);
        if !o.model.is_empty() {
            cmd.args(["--model", &o.model]);
        }
        if !o.permission_mode.is_empty() {
            cmd.args(["--permission-mode", &o.permission_mode]);
        }
        if !o.resume.is_empty() {
            cmd.args(["--resume", &o.resume]);
        }
        if !o.mcp_config.is_empty() {
            cmd.args(["--mcp-config", &o.mcp_config]);
            if o.strict_mcp {
                cmd.arg("--strict-mcp-config");
            }
        }
        if !o.agent.is_empty() {
            cmd.args(["--agent", &o.agent]);
        }
        if !o.agents_json.is_empty() {
            cmd.args(["--agents", &o.agents_json]);
        }
        if !o.system_prompt.is_empty() {
            cmd.args(["--append-system-prompt", &o.system_prompt]);
        }
        cmd.args(&o.extra_args);
        if !o.effort.is_empty() {
            cmd.args(["--effort", &o.effort]);
        }
        cmd.env("CLAUDE_CODE_ENTRYPOINT", "sdk-feather-code");
        // Report turns the CLI starts by itself (after background work), not only the ones we send.
        cmd.env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1");
        for (k, v) in &o.env {
            cmd.env(k, v);
        }

        let mapper = Arc::new(Mutex::new(Mapper::default()));
        let m2 = mapper.clone();
        let e2 = emit.clone();
        let e3 = emit.clone();
        // The reader needs to answer some control requests itself; it gets stdin once the process exists.
        let slot: Arc<Mutex<Option<Arc<Proc>>>> = Arc::new(Mutex::new(None));
        let s2 = slot.clone();
        let proc = Proc::spawn(
            cmd,
            emit.clone(),
            move |line| {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    e2(json!({"kind": "stderr", "text": line}));
                    return;
                };
                let reply = m2.lock().unwrap().line(&v, &*e2, true);
                if let (Some(r), Some(p)) = (reply, s2.lock().unwrap().as_ref()) {
                    let _ = p.write_line(&r);
                }
            },
            move |code| e3(json!({"kind": "state", "state": "exited", "code": code})),
        )?;
        *slot.lock().unwrap() = Some(proc.clone());
        // Subagent text and progress summaries through initialize, not flags: an unknown flag makes older CLIs
        // exit, an unknown field only gets an error reply, and the mapper then retries without them.
        proc.write_line(&json!({"type": "control_request", "request_id": "fc-init", "request": {
            "subtype": "initialize", "forwardSubagentText": true, "agentProgressSummaries": true}}))?;
        mapper.lock().unwrap().state = "idle";
        emit(json!({"kind": "state", "state": "idle", "program": prog}));
        Ok(Claude { proc, mapper, seq: Mutex::new(0), emit })
    }

    fn control(&self, req: Value) -> Result<(), String> {
        let mut s = self.seq.lock().unwrap();
        *s += 1;
        self.proc.write_line(&json!({"type": "control_request", "request_id": format!("fc-{}", *s), "request": req}))
    }
}

impl Backend for Claude {
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
        let content = content_blocks(text, atts)?;
        self.mapper.lock().unwrap().state = "running";
        (self.emit)(json!({"kind": "state", "state": "running"}));
        self.proc.write_line(&json!({
            "type": "user", "parent_tool_use_id": null, "session_id": "",
            "message": {"role": "user", "content": content}
        }))
    }

    fn task(&self, action: &str, arg: &str) -> Result<(), String> {
        match action {
            "stop" if !arg.is_empty() => self.control(json!({"subtype": "stop_task", "task_id": arg})),
            "background" if arg.is_empty() => self.control(json!({"subtype": "background_tasks"})),
            "background" => self.control(json!({"subtype": "background_tasks", "tool_use_id": arg})),
            _ => Err(format!("unknown task action {action}")),
        }
    }

    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
        let (input, suggestions) = self.mapper.lock().unwrap().pending.remove(request_id).unwrap_or_default();
        let response = match decision {
            "allow" => json!({"behavior": "allow", "updatedInput": input}),
            "always" => {
                let mut r = json!({"behavior": "allow", "updatedInput": input});
                if suggestions.is_array() {
                    r["updatedPermissions"] = suggestions;
                }
                r
            }
            _ => json!({"behavior": "deny", "message": "The user denied this in feather-code."}),
        };
        self.proc.write_line(&json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response}}))
    }

    fn interrupt(&self) -> Result<(), String> {
        self.control(json!({"subtype": "interrupt"}))
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "permission_mode" => self.control(json!({"subtype": "set_permission_mode", "mode": value})),
            "effort" => self.control(json!({
                "subtype": "apply_flag_settings",
                "settings": {"effortLevel": if value.is_empty() { None } else { Some(value) }}
            })),
            "model" => self.control(json!({"subtype": "set_model", "model": value})),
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
