//! Claude Code, driven through `claude -p --input-format stream-json --output-format stream-json`.
//! Permission prompts arrive as `control_request` / `can_use_tool` on stdout (with `--permission-prompt-tool stdio`)
//! and are answered with a `control_response` on stdin.

use super::{flatten_text, home, version_key, Backend, Emit, Proc, StartOpts};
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
    cur_msg: String,
    streamed: HashSet<String>,
    /// Permission requests in flight: request_id -> (input, suggestions).
    pub pending: HashMap<String, (Value, Value)>,
}

impl Mapper {
    pub fn line(&mut self, o: &Value, emit: &dyn Fn(Value), live: bool) -> Option<Value> {
        let t = o.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let parent = o.get("parent_tool_use_id").cloned().unwrap_or(Value::Null);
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
                _ => {}
            },
            "stream_event" => {
                let e = &o["event"];
                match e.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    "message_start" => {
                        self.cur_msg = e["message"]["id"].as_str().unwrap_or("").to_string();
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
                            self.streamed.insert(self.cur_msg.clone());
                            emit(json!({"kind": "delta", "key": format!("{}:{}", self.cur_msg, idx),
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
                if let Some(s) = c.as_str() {
                    if !live && !is_meta_text(s) && o.get("isMeta").and_then(|v| v.as_bool()) != Some(true) {
                        emit(json!({"kind": "user", "text": s}));
                    }
                } else if let Some(a) = c.as_array() {
                    for b in a {
                        match b["type"].as_str() {
                            Some("tool_result") => emit(json!({
                                "kind": "tool_result", "id": b["tool_use_id"],
                                "content": flatten_text(&b["content"]),
                                "is_error": b["is_error"].as_bool().unwrap_or(false), "parent": parent
                            })),
                            Some("text") if !live => {
                                let s = b["text"].as_str().unwrap_or("");
                                if !is_meta_text(s) && o.get("isMeta").and_then(|v| v.as_bool()) != Some(true) {
                                    emit(json!({"kind": "user", "text": s}));
                                }
                            }
                            _ => {}
                        }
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
                emit(json!({"kind": "state", "state": "idle"}));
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
                        "reason": r["decision_reason"], "options": ["allow", "always", "deny"]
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
                if r["request_id"].as_str() == Some("fc-init") {
                    let cmds: Vec<Value> = r["response"]["commands"]
                        .as_array()
                        .map(|a| a.iter().map(|c| json!({"name": c["name"], "description": c["description"]})).collect())
                        .unwrap_or_default();
                    emit(json!({"kind": "commands", "commands": cmds, "models": r["response"]["models"]}));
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
        cmd.args(&o.extra_args);
        cmd.env("CLAUDE_CODE_ENTRYPOINT", "sdk-feather-code");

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
        proc.write_line(&json!({"type": "control_request", "request_id": "fc-init", "request": {"subtype": "initialize"}}))?;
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
    fn send(&self, text: &str) -> Result<(), String> {
        (self.emit)(json!({"kind": "state", "state": "running"}));
        self.proc.write_line(&json!({
            "type": "user", "parent_tool_use_id": null, "session_id": "",
            "message": {"role": "user", "content": [{"type": "text", "text": text}]}
        }))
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
