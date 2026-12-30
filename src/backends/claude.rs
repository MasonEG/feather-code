//! Claude Code, driven through `claude -p --input-format stream-json --output-format stream-json`.
//! Permission prompts arrive as `control_request` / `can_use_tool` on stdout (with `--permission-prompt-tool stdio`)
//! and are answered with a `control_response` on stdin.

use super::{
    at_mentions, b64, extract_images, flatten_text, home, version_key, Attachment, Backend, Emit,
    Proc, StartOpts,
};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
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

const CONTEXT_REQUEST: &str = "fc-context";

struct PendingCall {
    token: String,
    input: Value,
    updates: Option<Value>,
}

/// Shared by live sessions and by history replay: turns one stream-json line into UI events.
#[derive(Default)]
pub struct Mapper {
    /// Message being streamed, per parent tool use ("" = the main thread): parallel subagents stream at once.
    cur_msg: HashMap<String, String>,
    streamed: HashSet<String>,
    /// Keyed by Claude's ID so cancellations and replacements retire the right token.
    pending: HashMap<String, PendingCall>,
    /// Last "running"/"idle" sent, so the CLI's own session-state events and `result` do not repeat it.
    pub state: &'static str,
}

/// Claude receives the entire list back. Offer it only if every change is an
/// additive grant we can explain, never a partial preview of a larger update.
fn grant_scope(suggestions: &Value) -> Option<String> {
    fn text(v: &Value) -> Option<&str> {
        v.as_str()
            .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
    }
    let mut changes = Vec::new();
    for update in suggestions.as_array()? {
        let destination = match update["destination"].as_str()? {
            "userSettings" => "global user settings",
            "projectSettings" => "shared project settings",
            "localSettings" => "local project settings",
            "session" => "this session",
            "cliArg" => "CLI arguments",
            _ => return None,
        };
        let change = match update["type"].as_str()? {
            "addRules" if update["behavior"] == "allow" => {
                let mut rules = Vec::new();
                for rule in update["rules"].as_array()? {
                    let tool = text(&rule["toolName"])?;
                    rules.push(match rule.get("ruleContent") {
                        Some(content) => format!("{tool}({})", text(content)?),
                        None => format!("{tool} (all calls)"),
                    });
                }
                if rules.is_empty() {
                    return None;
                }
                format!("allow {}", rules.join(", "))
            }
            "addDirectories" => {
                let dirs = update["directories"].as_array()?;
                if dirs.is_empty() {
                    return None;
                }
                format!(
                    "add working directories {}",
                    dirs.iter()
                        .map(text)
                        .collect::<Option<Vec<_>>>()?
                        .join(", ")
                )
            }
            "setMode" if update["mode"] == "acceptEdits" => {
                "enable automatic edits (acceptEdits)".into()
            }
            _ => return None,
        };
        changes.push(format!("{change} in {destination}"));
    }
    (!changes.is_empty()).then(|| format!("Claude will {}.", changes.join(" and ")))
}

fn permission_response(input: Value, suggestions: Option<Value>, decision: &str) -> Value {
    match (decision, suggestions) {
        ("allow", _) => json!({"behavior": "allow", "updatedInput": input}),
        ("always", Some(updates)) => json!({
            "behavior": "allow", "updatedInput": input, "updatedPermissions": updates
        }),
        _ => json!({"behavior": "deny", "message": "The user denied this in feather-code."}),
    }
}

/// Agent tool result summary from `tool_use_result` (live) or `toolUseResult` (transcripts); never the
/// prompt or content, which are large.
fn agent_meta(o: &Value) -> Value {
    let Some(r) = o
        .get("tool_use_result")
        .or(o.get("toolUseResult"))
        .filter(|r| r.is_object())
    else {
        return Value::Null;
    };
    if r.get("agentId").is_none() && r["status"] != "async_launched" {
        return Value::Null;
    }
    let mut m = serde_json::Map::new();
    for k in [
        "agentId",
        "agentType",
        "status",
        "totalTokens",
        "totalToolUseCount",
        "totalDurationMs",
        "resolvedModel",
        "outputFile",
    ] {
        if let Some(v) = r.get(k).filter(|v| !v.is_null()) {
            m.insert(k.into(), v.clone());
        }
    }
    Value::Object(m)
}

impl Mapper {
    fn take_permission(&mut self, token: &str) -> Option<(String, PendingCall)> {
        let id = self
            .pending
            .iter()
            .find_map(|(id, call)| (call.token == token).then(|| id.clone()))?;
        self.pending.remove_entry(&id)
    }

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
                Some("compact_boundary") => {
                    // Live and in transcripts the names differ.
                    let m = o
                        .get("compact_metadata")
                        .or(o.get("compactMetadata"))
                        .unwrap_or(&Value::Null);
                    let tokens = |a: &str, b: &str| m[a].as_u64().or(m[b].as_u64());
                    let before = tokens("pre_tokens", "preTokens");
                    let after = tokens("post_tokens", "postTokens");
                    let short = crate::session::short_tokens;
                    let text = match (before, after) {
                        (Some(b), Some(a)) => {
                            format!("Context compacted: {} → {} tokens", short(b), short(a))
                        }
                        (Some(b), None) => format!("Context compacted, from {} tokens", short(b)),
                        _ => "Context compacted".into(),
                    };
                    emit(json!({"kind": "note", "text": text}));
                    if live {
                        emit(json!({"kind": "context", "used": after.unwrap_or(0)}));
                    }
                }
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
                        self.cur_msg
                            .insert(pkey, e["message"]["id"].as_str().unwrap_or("").to_string());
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
                if live && parent.is_null() {
                    // Keeps the meter moving in a long turn; the exact figures come after it.
                    let used: u64 = [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                        "output_tokens",
                    ]
                    .iter()
                    .filter_map(|k| m["usage"][*k].as_u64())
                    .sum();
                    if used > 0 {
                        emit(json!({"kind": "context", "used": used}));
                    }
                }
                let id = m["id"].as_str().unwrap_or("").to_string();
                let was_streamed = self.streamed.contains(&id);
                if let Some(content) = m["content"].as_array() {
                    for (i, b) in content.iter().enumerate() {
                        match b["type"].as_str() {
                            Some("text") | Some("thinking") if !was_streamed => {
                                let block = b["type"].as_str().unwrap();
                                let text = b
                                    .get("text")
                                    .or(b.get("thinking"))
                                    .and_then(|t| t.as_str())
                                    .unwrap_or("");
                                if !text.is_empty() {
                                    emit(
                                        json!({"kind": "block", "key": format!("{id}:{i}:{}", o["uuid"]),
                                                "block": block, "text": text, "parent": parent}),
                                    );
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
                    "text": if o["is_error"] != true {
                        Value::Null
                    } else if let Some(e) = o["errors"].as_array().filter(|_| o["result"].is_null()) {
                        json!(e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
                    } else {
                        o["result"].clone()
                    },
                    "stop_reason": o["stop_reason"],
                }));
                self.set_state("idle", emit);
                if live {
                    // "summary" is worked out locally; "full" would make requests to the API.
                    return Some(
                        json!({"type": "control_request", "request_id": CONTEXT_REQUEST,
                        "request": {"subtype": "get_context_usage", "detail": "summary"}}),
                    );
                }
            }
            "rate_limit_event" => {
                emit(json!({"kind": "limits", "windows": o["rate_limit_info"]["unifiedWindows"]}));
            }
            "control_request" => {
                let rid = o["request_id"].as_str().unwrap_or("").to_string();
                let r = &o["request"];
                if r["subtype"].as_str() == Some("can_use_tool") {
                    let suggestions = &r["permission_suggestions"];
                    let scope = grant_scope(suggestions);
                    let options: &[&str] = if scope.is_some() {
                        &["allow", "always", "deny"]
                    } else {
                        &["allow", "deny"]
                    };
                    let token = super::permission_id();
                    if let Some(old) = self.pending.insert(
                        rid,
                        PendingCall {
                            token: token.clone(),
                            input: r["input"].clone(),
                            updates: scope.as_ref().map(|_| suggestions.clone()),
                        },
                    ) {
                        emit(json!({"kind":"permission_cancelled", "request_id":old.token}));
                    }
                    emit(json!({
                        "kind": "permission", "request_id": token, "tool": r["tool_name"], "input": r["input"],
                        "reason": r["decision_reason"], "options": options,
                        "grant_scope": scope.as_deref().unwrap_or("Claude supplied no usable repeat grant."),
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
            // Interrupted, or answered some other way (a hook, a classifier): stop asking the person.
            "control_cancel_request" => {
                if let Some(call) = o["request_id"]
                    .as_str()
                    .and_then(|r| self.pending.remove(r))
                {
                    emit(json!({"kind": "permission_cancelled", "request_id": call.token}));
                }
            }
            "control_response" => {
                let r = &o["response"];
                let rid = r["request_id"].as_str().unwrap_or("");
                let init = rid == "fc-init" || rid == "fc-init2";
                if init && r["subtype"].as_str() != Some("error") {
                    let cmds: Vec<Value> = r["response"]["commands"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(
                                    |c| json!({"name": c["name"], "description": c["description"]}),
                                )
                                .collect()
                        })
                        .unwrap_or_default();
                    let agents: Vec<Value> = r["response"]["agents"]
                        .as_array()
                        .map(|a| a.iter().map(|x| json!({"name": x["name"], "description": x["description"], "model": x["model"]})).collect())
                        .unwrap_or_default();
                    let models = &r["response"]["models"];
                    emit(
                        json!({"kind": "commands", "commands": cmds, "models": models,
                                "efforts": model_efforts(models), "agents": agents}),
                    );
                } else if rid == CONTEXT_REQUEST {
                    // Older CLIs refuse it, and the meter does without.
                    let c = &r["response"];
                    if let Some(used) = c["totalTokens"].as_u64() {
                        let auto = c["isAutoCompactEnabled"] == true;
                        emit(json!({"kind": "context", "used": used,
                            "window": c["maxTokens"].as_u64().unwrap_or(0),
                            "compact_at": c["autoCompactThreshold"].as_u64().filter(|_| auto).unwrap_or(0)}));
                    }
                } else if rid == "fc-init" {
                    // An older CLI may refuse the newer initialize fields: ask again without them.
                    return Some(
                        json!({"type": "control_request", "request_id": "fc-init2", "request": {"subtype": "initialize"}}),
                    );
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
    s.starts_with("<command-")
        || s.starts_with("<local-command")
        || s.starts_with("<system-reminder")
        || s.starts_with("Caveat: The messages below")
        || s.starts_with("[Request interrupted")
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
            && std::fs::metadata(&a.path)
                .map(|m| m.is_file() && m.len() <= MAX_INLINE_IMAGE)
                .unwrap_or(false);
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
        blocks.push(
            json!({"type": "text", "text": if body.is_empty() { "(see attached)" } else { &body }}),
        );
    }
    Ok(blocks)
}

fn model_efforts(models: &Value) -> serde_json::Map<String, Value> {
    let Some(models) = models.as_array() else {
        return Default::default();
    };
    let reports_support = models.iter().any(|m| m["supportsEffort"].is_boolean());
    models
        .iter()
        .filter_map(|m| {
            let name = m["value"].as_str()?.to_string();
            if let Some(levels) = m["supportedEffortLevels"].as_array() {
                Some((
                    name,
                    json!(levels.iter().filter_map(Value::as_str).collect::<Vec<_>>()),
                ))
            } else if m["supportsEffort"] == false
                || (reports_support && m["supportsEffort"].is_null())
            {
                Some((name, json!([])))
            } else {
                None
            }
        })
        .collect()
}

pub struct Claude {
    proc: Arc<Proc>,
    mapper: Arc<Mutex<Mapper>>,
    seq: Mutex<u64>,
    emit: Emit,
    /// A message went out and we did not stop it: an exit before the conversation is open is a failure.
    waiting: Arc<AtomicBool>,
}

/// The flags that hold a session to its tool lists.
fn limit_args(o: &StartOpts) -> Vec<String> {
    use crate::tool_policy::{canonical, is_mcp};
    let join = |list: &[String]| -> String {
        let names: Vec<String> = list.iter().map(|t| canonical(t)).collect();
        names.join(",")
    };
    let mut args = Vec::new();
    if !o.tools.is_empty() {
        // `--tools` covers built-in tools only; MCP servers are limited by using no other config.
        let builtin: Vec<String> = o.tools.iter().filter(|t| !is_mcp(t)).cloned().collect();
        args.push(format!("--tools={}", join(&builtin)));
        if !o.mcp_config.is_empty() && !o.strict_mcp {
            args.push("--strict-mcp-config".into());
        }
    }
    if !o.disallowed_tools.is_empty() {
        args.push(format!("--disallowedTools={}", join(&o.disallowed_tools)));
    }
    args
}

impl Claude {
    pub fn start(o: &StartOpts, emit: Emit) -> Result<Claude, String> {
        let prog = locate(&o.program)
            .ok_or("Claude Code CLI not found: install it or set its path in Settings")?;
        let mut cmd = crate::platform::command(&prog);
        cmd.current_dir(&o.cwd).args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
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
        cmd.args(limit_args(o));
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
        let (watched, opening) = super::watch_opening(&emit);
        let (e2, e3) = (watched.clone(), emit.clone());
        let waiting = Arc::new(AtomicBool::new(false));
        let (waiting2, resuming) = (waiting.clone(), !o.resume.is_empty());
        // The reader needs to answer some control requests itself; it gets stdin once the process exists.
        let slot: Arc<Mutex<Option<Arc<Proc>>>> = Arc::new(Mutex::new(None));
        let s2 = slot.clone();
        let proc = Proc::spawn(
            cmd,
            watched,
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
            move |code| {
                let reported = waiting2.load(Ordering::Acquire)
                    && opening
                        .lock()
                        .unwrap()
                        .report_unopened(&e3, "Claude", resuming, false, code);
                if !reported {
                    e3(json!({"kind": "state", "state": "exited", "code": code}));
                }
            },
        )?;
        *slot.lock().unwrap() = Some(proc.clone());
        // Subagent text and progress summaries through initialize, not flags: an unknown flag makes older CLIs
        // exit, an unknown field only gets an error reply, and the mapper then retries without them.
        proc.write_line(
            &json!({"type": "control_request", "request_id": "fc-init", "request": {
            "subtype": "initialize", "forwardSubagentText": true, "agentProgressSummaries": true}}),
        )?;
        mapper.lock().unwrap().state = "idle";
        emit(json!({"kind": "state", "state": "idle", "program": prog}));
        Ok(Claude {
            proc,
            mapper,
            seq: Mutex::new(0),
            emit,
            waiting,
        })
    }

    fn control(&self, req: Value) -> Result<(), String> {
        let mut s = self.seq.lock().unwrap();
        *s += 1;
        self.proc.write_line(
            &json!({"type": "control_request", "request_id": format!("fc-{}", *s), "request": req}),
        )
    }
}

impl Backend for Claude {
    fn send(&self, text: &str, atts: &[Attachment]) -> Result<(), String> {
        let content = content_blocks(text, atts)?;
        self.waiting.store(true, Ordering::Release);
        self.mapper.lock().unwrap().state = "running";
        (self.emit)(json!({"kind": "state", "state": "running"}));
        self.proc.write_line(&json!({
            "type": "user", "parent_tool_use_id": null, "session_id": "",
            "message": {"role": "user", "content": content}
        }))
    }

    fn task(&self, action: &str, arg: &str) -> Result<(), String> {
        match action {
            "stop" if !arg.is_empty() => {
                self.control(json!({"subtype": "stop_task", "task_id": arg}))
            }
            "background" if arg.is_empty() => self.control(json!({"subtype": "background_tasks"})),
            "background" => {
                self.control(json!({"subtype": "background_tasks", "tool_use_id": arg}))
            }
            _ => Err(format!("unknown task action {action}")),
        }
    }

    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
        let mut mapper = self.mapper.lock().unwrap();
        let (request_id, call) = mapper
            .take_permission(request_id)
            .ok_or(super::NOT_WAITING)?;
        let response = permission_response(call.input, call.updates, decision);
        self.proc.write_line(&json!({"type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response}}))
    }

    fn interrupt(&self) -> Result<(), String> {
        self.control(json!({"subtype": "interrupt"}))
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        match key {
            "permission_mode" => {
                self.control(json!({"subtype": "set_permission_mode", "mode": value}))
            }
            "effort" => self.control(json!({
                "subtype": "apply_flag_settings",
                "settings": {"effortLevel": if value.is_empty() { None } else { Some(value) }}
            })),
            "model" => self.control(json!({"subtype": "set_model", "model": value})),
            _ => Err(format!("unknown option {key}")),
        }
    }

    fn stop(&self) {
        self.waiting.store(false, Ordering::Release);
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
    use super::*;

    fn run(m: &mut Mapper, lines: &[Value], live: bool) -> (Vec<Value>, Vec<Value>) {
        let out = std::cell::RefCell::new(Vec::new());
        let replies = lines
            .iter()
            .filter_map(|l| m.line(l, &|v| out.borrow_mut().push(v), live))
            .collect();
        (out.into_inner(), replies)
    }

    #[test]
    fn a_streamed_turn_becomes_deltas_tools_and_one_result() {
        let (ev, _) = run(
            &mut Mapper {
                state: "running",
                ..Default::default()
            },
            &[
                json!({"type": "system", "subtype": "init", "session_id": "s1", "model": "sonnet", "cwd": "/w", "tools": ["a", "b"]}),
                json!({"type": "stream_event", "event": {"type": "message_start", "message": {"id": "m1"}}}),
                json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": "Hi"}}}),
                // Repeats the streamed text, which must not show twice, and adds the tool.
                json!({"type": "assistant", "message": {"id": "m1", "content": [
                {"type": "text", "text": "Hi"}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
                json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "out"}], "is_error": true}]}}),
                json!({"type": "result", "total_cost_usd": 0.5, "is_error": false, "usage": {"input_tokens": 3}}),
                // The CLI reports the same state change again.
                json!({"type": "system", "subtype": "session_state_changed", "state": "idle"}),
            ],
            true,
        );
        let kinds: Vec<&str> = ev.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            ["init", "delta", "tool", "tool_result", "result", "state"]
        );
        assert_eq!(
            (&ev[0]["native_id"], &ev[0]["tools"]),
            (&json!("s1"), &json!(2))
        );
        assert_eq!(
            (&ev[1]["key"], &ev[1]["text"]),
            (&json!("m1:0"), &json!("Hi"))
        );
        assert_eq!(
            (&ev[3]["content"], &ev[3]["is_error"]),
            (&json!("out"), &json!(true))
        );
        assert_eq!(ev[4]["cost"], 0.5);
        assert_eq!(ev[5]["state"], "idle");
    }

    #[test]
    fn tool_lists_become_flags() {
        let mut o = StartOpts {
            mcp_config: "m.json".into(),
            ..Default::default()
        };
        assert!(limit_args(&o).is_empty());
        o.tools = vec!["Read".into(), "mcp__git".into(), "run_command".into()];
        o.disallowed_tools = vec!["Edit".into(), "mcp__git__push".into()];
        assert_eq!(
            limit_args(&o),
            [
                "--tools=Read,Bash",
                "--strict-mcp-config",
                "--disallowedTools=Edit,mcp__git__push"
            ]
        );
        o.tools = vec!["mcp__git".into()];
        o.disallowed_tools.clear();
        o.strict_mcp = true;
        assert_eq!(limit_args(&o), ["--tools="]);
    }

    #[test]
    fn repeat_grants_preview_and_submit_the_same_claude_updates() {
        let suggestions = json!([
            {"type":"addRules","behavior":"allow","destination":"localSettings","rules":[
                {"toolName":"Bash","ruleContent":"git status:*"},{"toolName":"Read"}]},
            {"type":"addDirectories","directories":["/work/docs"],"destination":"session"},
            {"type":"setMode","mode":"acceptEdits","destination":"session"}
        ]);
        let input = json!({"command":"git status"});
        let ask = json!({"type":"control_request","request_id":"r",
            "request":{"subtype":"can_use_tool","tool_name":"Bash","input":input,
                       "permission_suggestions": suggestions}});
        let mut mapper = Mapper::default();
        let (ev, _) = run(&mut mapper, &[ask], true);
        assert_eq!(ev[0]["options"], json!(["allow", "always", "deny"]));
        let scope = ev[0]["grant_scope"].as_str().unwrap();
        for part in [
            "Bash(git status:*)",
            "Read (all calls)",
            "local project settings",
            "/work/docs",
            "this session",
            "acceptEdits",
        ] {
            assert!(scope.contains(part), "{scope}");
        }
        let (
            _,
            PendingCall {
                input: pending,
                updates,
                ..
            },
        ) = mapper
            .take_permission(ev[0]["request_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            permission_response(pending.clone(), updates.clone(), "allow"),
            json!({"behavior":"allow","updatedInput":input})
        );
        assert_eq!(
            permission_response(pending, updates, "always"),
            json!({"behavior":"allow","updatedInput":input,"updatedPermissions":suggestions})
        );
    }

    #[test]
    fn unusable_claude_suggestions_cannot_be_granted() {
        let rule = json!({"type":"addRules","behavior":"allow","destination":"session",
                          "rules":[{"toolName":"Read"}]});
        for suggestions in [
            Value::Null,
            json!([]),
            rule.clone(),
            json!([{}]),
            json!([rule, null]),
            json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[]}]),
            json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":""}]}]),
            json!([{"type":"addRules","behavior":"deny","destination":"session","rules":[{"toolName":"Read"}]}]),
            json!([rule, {"type":"setMode","mode":"bypassPermissions","destination":"session"}]),
        ] {
            let ask = json!({"type":"control_request","request_id":"r",
                "request":{"subtype":"can_use_tool","permission_suggestions":suggestions}});
            let mut mapper = Mapper::default();
            let (ev, _) = run(&mut mapper, &[ask], true);
            assert_eq!(ev[0]["options"], json!(["allow", "deny"]), "{suggestions}");
            assert!(ev[0]["grant_scope"].as_str().unwrap().contains("no usable"));
            let (
                _,
                PendingCall {
                    input: pending,
                    updates,
                    ..
                },
            ) = mapper
                .take_permission(ev[0]["request_id"].as_str().unwrap())
                .unwrap();
            assert_eq!(
                permission_response(pending, updates, "always")["behavior"],
                "deny"
            );
        }
    }

    #[test]
    fn a_reused_protocol_id_cannot_receive_a_stale_approval() {
        let mut mapper = Mapper::default();
        let ask = |cmd| {
            json!({"type":"control_request","request_id":"same",
            "request":{"subtype":"can_use_tool","input":{"command":cmd}}})
        };
        let (ev, _) = run(&mut mapper, &[ask("ls"), ask("pwd")], true);
        let old = ev[0]["request_id"].as_str().unwrap();
        assert_eq!(
            ev[1],
            json!({"kind":"permission_cancelled","request_id":old})
        );
        assert!(mapper.take_permission(old).is_none());
        let (id, call) = mapper
            .take_permission(ev[2]["request_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(id, "same");
        assert_eq!(call.input["command"], "pwd");
    }

    #[test]
    fn a_withdrawn_permission_request_is_dropped_once() {
        let mut m = Mapper::default();
        let ask = json!({"type": "control_request", "request_id": "r1",
                         "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}}});
        let cancel = json!({"type": "control_cancel_request", "request_id": "r1"});
        let (ev, replies) = run(&mut m, &[ask, cancel.clone(), cancel], true);
        assert!(replies.is_empty());
        assert_eq!(ev.len(), 2);
        assert_eq!(ev[0]["kind"], "permission");
        assert_eq!(ev[0]["options"], json!(["allow", "deny"]));
        assert_eq!(
            ev[1],
            json!({"kind": "permission_cancelled", "request_id": ev[0]["request_id"]})
        );
        assert!(m.pending.is_empty());
    }

    #[test]
    fn control_requests_we_do_not_serve_get_an_error_and_old_clis_a_plain_initialize() {
        let (ev, replies) = run(
            &mut Mapper::default(),
            &[
                json!({"type": "control_request", "request_id": "h1", "request": {"subtype": "hook_callback"}}),
                json!({"type": "control_response", "response": {"subtype": "error", "request_id": "fc-init", "error": "x"}}),
            ],
            true,
        );
        assert!(ev.is_empty());
        assert_eq!(
            (
                &replies[0]["response"]["subtype"],
                &replies[0]["response"]["request_id"]
            ),
            (&json!("error"), &json!("h1"))
        );
        assert_eq!(replies[1]["request"], json!({"subtype": "initialize"}));
    }

    #[test]
    fn context_use_is_asked_for_after_each_turn_and_reported() {
        let context = |ev: &[Value]| -> Vec<Value> {
            ev.iter()
                .filter(|v| v["kind"] == "context")
                .cloned()
                .collect()
        };
        let usage = json!({"input_tokens": 2, "cache_creation_input_tokens": 10, "cache_read_input_tokens": 100, "output_tokens": 5});
        let lines = [
            json!({"type": "assistant", "message": {"id": "a", "content": [], "usage": usage}}),
            json!({"type": "assistant", "parent_tool_use_id": "t", "message": {"id": "b", "content": [], "usage": usage}}),
            json!({"type": "result"}),
            json!({"type": "control_response", "response": {"subtype": "success", "request_id": "fc-context", "response":
                {"totalTokens": 29_494, "maxTokens": 1_000_000, "autoCompactThreshold": 967_000, "isAutoCompactEnabled": true}}}),
            json!({"type": "control_response", "response": {"subtype": "error", "request_id": "fc-context", "error": "unknown"}}),
            json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "manual", "pre_tokens": 367_394, "post_tokens": 52_193}}),
            json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"trigger": "auto", "pre_tokens": 9_000}}),
        ];
        let (ev, replies) = run(&mut Mapper::default(), &lines, true);
        assert_eq!(
            context(&ev),
            [
                json!({"kind": "context", "used": 117}),
                json!({"kind": "context", "used": 29_494, "window": 1_000_000, "compact_at": 967_000}),
                json!({"kind": "context", "used": 52_193}),
                json!({"kind": "context", "used": 0}),
            ]
        );
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0]["request"],
            json!({"subtype": "get_context_usage", "detail": "summary"})
        );
        assert_eq!(ev.iter().filter(|v| v["kind"] == "error").count(), 0);
        let notes: Vec<&Value> = ev.iter().filter(|v| v["kind"] == "note").collect();
        assert_eq!(notes[0]["text"], "Context compacted: 367k → 52k tokens");
        assert_eq!(notes[1]["text"], "Context compacted, from 9k tokens");

        let old = [
            json!({"type": "system", "subtype": "compact_boundary", "compactMetadata": {"preTokens": 9_000, "postTokens": 1_000}}),
            json!({"type": "result"}),
        ];
        let (ev, replies) = run(&mut Mapper::default(), &old, false);
        assert!(context(&ev).is_empty() && replies.is_empty());
        assert_eq!(ev[0]["text"], "Context compacted: 9k → 1k tokens");
    }

    #[test]
    fn user_text_shows_in_replay_only_and_without_internal_lines() {
        let lines = [
            json!({"type": "user", "message": {"content": "hello"}}),
            json!({"type": "user", "message": {"content": "<command-name>/x</command-name>"}}),
            json!({"type": "user", "isMeta": true, "message": {"content": "meta"}}),
        ];
        assert_eq!(
            run(&mut Mapper::default(), &lines, false).0,
            [json!({"kind": "user", "text": "hello"})]
        );
        assert!(run(&mut Mapper::default(), &lines, true).0.is_empty());
    }

    #[test]
    fn a_session_that_cannot_be_resumed_returns_the_message_and_is_given_up() {
        use super::super::testing::{Events, TempDir};
        let dir = TempDir::new();
        let start = |script: &str| {
            let ev = Events::default();
            let program = dir.script(script);
            let cwd = dir.0.display().to_string();
            let opts = StartOpts {
                program,
                cwd,
                resume: "gone".into(),
                ..Default::default()
            };
            let c = Claude::start(&opts, ev.emit()).unwrap();
            c.send("hi", &[]).unwrap();
            (c, ev)
        };
        let gone = |v: &Value| v["state"] == "exited";
        // `read` twice: the initialize request, then the message.
        let (_c, ev) = start(
            r#"read a; read b
echo '{"type":"result","is_error":true,"errors":["No conversation found with session ID: gone"]}'; exit 1"#,
        );
        let end = ev.wait("exit", gone);
        assert_eq!(
            (&end["unsent"], &end["resume_lost"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(ev.count(|v| v["kind"] == "result"), 1);
        assert!(ev.all().iter().any(|v| v["text"]
            .as_str()
            .is_some_and(|t| t.contains("session ID: gone"))));

        let (_c, ev) = start(
            r#"read a; read b; echo '{"type":"system","subtype":"init","session_id":"gone"}'; exit 1"#,
        );
        assert_ne!(ev.wait("exit", gone)["unsent"], true, "it had the message");

        let (c, ev) = start("exec sleep 60");
        c.stop();
        assert_ne!(ev.wait("exit", gone)["unsent"], true, "we ended it");
    }
}
