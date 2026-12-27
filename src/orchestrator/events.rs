//! Events from child backends: status, usage, output, permissions and the stop hook.

use super::*;

/// How long into a turn an idle report without any work before it is taken for the end of the turn before.
const LATE_IDLE: Duration = Duration::from_secs(2);

/// Starts the SubagentStop hooks in the background. Nothing uses their verdict, and callers include the UI thread.
pub(super) fn run_stop_hook(p: StopHookPayload, emit: &Emit) {
    if p.trusted_project && crate::trust::lapsed(&p.cfg, &p.parent_cwd) {
        emit(json!({"kind": "note", "text": crate::trust::LAPSED, "from_hooks": true}));
        return;
    }
    let registry = PluginRegistry::discover(&p.parent_cwd, &p.cfg);
    let entries = registry.hooks_for("SubagentStop");
    if entries.is_empty() {
        return;
    }
    let payload = json!({
        "event": "SubagentStop",
        "subagent_id": p.subagent_id,
        "slot_id": p.slot_id,
        "label": p.label,
        "backend": p.backend,
        "model": p.model,
        "cwd": p.cwd,
        "status": p.status,
        "duration_ms": p.duration_ms,
    });
    hooks::run_hooks_async(
        entries,
        "SubagentStop".to_string(),
        p.hook_target,
        payload,
        p.parent_cwd,
        p.trusted_project,
        Some(hooks::LapseNote {
            emit: emit.clone(),
            said: Default::default(),
        }),
    );
}

fn extract_modified_files(tool_name: &str, input: &Value) -> Vec<String> {
    let lower = tool_name.to_ascii_lowercase();
    let is_modifying = matches!(
        lower.as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "apply_patch"
            | "write_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    );
    if !is_modifying {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for key in [
        "file_path",
        "path",
        "notebook_path",
        "target_file",
        "TargetFile",
    ] {
        if let Some(s) = input
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            paths.push(s.trim().to_string());
        }
    }
    if let Some(changes) = input.get("changes").and_then(Value::as_array) {
        for c in changes {
            if let Some(s) = c
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                paths.push(s.trim().to_string());
            }
        }
    }
    paths
}

impl OrchestratorInner {
    pub(super) fn child_emit(self: &Arc<Self>, id: &str, gen: u64) -> Emit {
        let inner = Arc::clone(self);
        let id = id.to_string();
        Arc::new(move |ev| inner.on_child_event(&id, gen, ev))
    }

    fn on_child_event(self: &Arc<Self>, subagent_id: &str, gen: u64, ev: Value) {
        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
        let mut stop_hook_payload: Option<StopHookPayload> = None;
        let mut sub_snapshot: Option<SubagentSnapshot> = None;
        let mut perm_event: Option<Value> = None;
        let mut dropped: Vec<Value> = Vec::new();
        let mut should_notify = false;
        let mut first_end = false;
        let mut start_finishing = false;
        let mut record: Option<(&str, Value)> = None;
        let mut total_cost = None;
        let mut stale = false;

        {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            let Some(idx) = st.subagents.iter().position(|r| r.id == subagent_id) else {
                return;
            };

            let mut perm_to_push: Option<PendingPermission> = None;
            let mut became_inactive = false;

            if kind == "result" {
                let rec = &mut st.subagents[idx];
                let cost = ["cost", "total_cost_usd", "cost_usd"]
                    .iter()
                    .find_map(|k| ev.get(*k).and_then(Value::as_f64));
                if let Some(cost) = cost {
                    // The only place that adds a child's costs up: what is sent on is its total so far.
                    rec.cost_seen = if crate::backends::cost_is_per_turn(&rec.backend) {
                        rec.cost_seen + cost.max(0.0)
                    } else {
                        rec.cost_seen.max(rec.cost_base + cost)
                    };
                    total_cost = Some(rec.cost_seen);
                }
            }
            // The process was stopped or unloaded: it no longer speaks for this child, but what it spent counts.
            if st.subagents[idx].gen != gen {
                if kind != "result" {
                    return;
                }
                stale = true;
            }

            if !stale {
                let rec = &mut st.subagents[idx];
                rec.last_event = Instant::now();
                if matches!(
                    kind,
                    "delta" | "block" | "tool" | "tool_result" | "permission" | "error" | "result"
                ) {
                    rec.turn_active = true;
                }
                match kind {
                    "init" => {
                        if let Some(id) = ev.get("native_id").and_then(Value::as_str) {
                            rec.native_id = id.to_string();
                        }
                        if let Some(can) = ev.get("can_reopen").and_then(Value::as_bool) {
                            rec.can_reopen = can;
                        }
                    }
                    "tasks" => {
                        rec.bg_tasks = ev
                            .get("tasks")
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                    }
                    "delta" => {
                        let block = ev.get("block").and_then(Value::as_str).unwrap_or("text");
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let is_root = ev.get("parent").is_none_or(Value::is_null);
                        if block == "text" && is_root && !text.is_empty() {
                            rec.output.push_str(text);
                            if rec.streaming_delta {
                                rec.live_lines.append(text);
                            } else {
                                rec.streaming_delta = true;
                                rec.push_live_line(text.to_string());
                            }
                        }
                    }
                    "block" => {
                        rec.streaming_delta = false;
                        let block = ev.get("block").and_then(Value::as_str).unwrap_or("text");
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("");
                        let is_root = ev.get("parent").is_none_or(Value::is_null);
                        if block == "text" && is_root && !text.is_empty() {
                            if !rec.output.is_empty() && !rec.output.ends_with('\n') {
                                rec.output.push('\n');
                            }
                            rec.output.push_str(text);
                            rec.push_live_line(text.to_string());
                        }
                    }
                    "tool" => {
                        rec.streaming_delta = false;
                        rec.tool_count += 1;
                        let name = ev.get("name").and_then(Value::as_str).unwrap_or("tool");
                        let input = ev.get("input").unwrap_or(&Value::Null);
                        for p in extract_modified_files(name, input) {
                            rec.add_touched_file(&p);
                        }
                        let text = describe_tool(name, input);
                        rec.push_live_line(format!("[tool] {text}"));
                        let call = ev.get("id").and_then(Value::as_str).unwrap_or("");
                        rec.running_tools.push(RunningTool {
                            id: call.to_string(),
                            text,
                            since: Instant::now(),
                        });
                        record = Some((
                            "tool",
                            json!({"id": rec.id, "call": call, "tool": name, "input": super::run_log::clip(input)}),
                        ));
                    }
                    "tool_result" => {
                        let is_err = ev.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let content = ev.get("content").and_then(Value::as_str).unwrap_or("");
                        let call = ev.get("id").and_then(Value::as_str).unwrap_or("");
                        let at = rec.running_tools.iter().position(|t| t.id == call);
                        let took = at.map(|at| rec.running_tools.remove(at).since.elapsed());
                        record = Some((
                            "tool_result",
                            json!({"id": rec.id, "call": call, "is_error": is_err,
                                "duration_ms": took.map(|t| t.as_millis() as u64),
                                "content": super::run_log::clip(&json!(content))}),
                        ));
                        let snippet: String = content
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect();
                        let prefix = if is_err { "[tool error]" } else { "[tool ok]" };
                        rec.push_live_line(if snippet.is_empty() {
                            prefix.to_string()
                        } else {
                            format!("{prefix} {snippet}")
                        });
                    }
                    "error" => {
                        let text = ev.get("text").and_then(Value::as_str).unwrap_or("error");
                        if !text.is_empty() {
                            rec.error = Some(text.to_string());
                            rec.push_live_line(format!("[error] {text}"));
                            record = Some(("error", json!({"id": rec.id, "text": text})));
                        }
                    }
                    "permission" => {
                        let request_id = ev
                            .get("request_id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let tool = ev
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let reason = ev
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let input = ev.get("input").cloned().unwrap_or(Value::Null);
                        let options: Vec<String> = ev
                            .get("options")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect()
                            })
                            .filter(|v: &Vec<String>| !v.is_empty())
                            .unwrap_or_else(|| {
                                vec!["allow".into(), "always".into(), "deny".into()]
                            });
                        let perm = PendingPermission {
                            subagent_id: rec.id.clone(),
                            subagent_label: rec.label.clone(),
                            request_id,
                            tool,
                            reason,
                            input,
                            options,
                            since_ms: super::run_log::now_ms(),
                            told: HashSet::new(),
                        };
                        rec.streaming_delta = false;
                        rec.push_live_line(format!(
                            "[approval] waiting for you: {}",
                            describe_tool(&perm.tool, &perm.input)
                        ));
                        record = Some((
                            "permission_request",
                            json!({"id": rec.id, "request_id": perm.request_id, "tool": perm.tool,
                                "reason": perm.reason, "input": super::run_log::clip(&perm.input)}),
                        ));
                        perm_event = Some(json!({
                            "kind": "orch_permission",
                            "subagent_id": rec.id,
                            "permission": perm,
                        }));
                        perm_to_push = Some(perm);
                    }
                    "result" if !rec.finishing => {
                        rec.streaming_delta = false;
                        let is_err = ev.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        if let Some(ms) = ev.get("duration_ms").and_then(Value::as_u64) {
                            rec.duration_ms = ms;
                        }
                        rec.usage = ev.get("usage").cloned().unwrap_or(Value::Null);
                        if is_err {
                            let err_text = ev
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|s| !s.trim().is_empty())
                                .map(String::from)
                                .or_else(|| rec.error.clone())
                                .unwrap_or_else(|| "Subagent turn failed".to_string());
                            rec.error = Some(err_text);
                            rec.status = "failed".to_string();
                        } else {
                            if rec.output.len() == rec.turn_start {
                                if let Some(t) = ev
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                {
                                    rec.output.push_str(t);
                                }
                            }
                            rec.status = "completed".to_string();
                        }
                        became_inactive = true;
                    }
                    "state" => {
                        let state_str = ev.get("state").and_then(Value::as_str).unwrap_or("");
                        match state_str {
                            // A new message was sent before the agent said that it was done with the last one.
                            "idle"
                                if !rec.turn_active
                                    && rec.status == "running"
                                    && !rec.finishing
                                    && ev.get("failed") != Some(&Value::Bool(true))
                                    && rec.started_at.elapsed() < LATE_IDLE => {}
                            "idle" => {
                                if ev.get("program").is_none() {
                                    rec.settled = true;
                                }
                                // Ignore initial startup `state: idle` emitted before turn 1.
                                if rec.turns_sent >= 1
                                    && rec.status == "running"
                                    && !rec.finishing
                                    && ev.get("program").is_none()
                                {
                                    let failed =
                                        ev.get("failed").and_then(Value::as_bool).unwrap_or(false);
                                    if failed {
                                        if rec.error.is_none() {
                                            rec.error = Some("Subagent turn failed".to_string());
                                        }
                                        rec.status = "failed".to_string();
                                    } else {
                                        rec.status = "completed".to_string();
                                    }
                                    became_inactive = true;
                                }
                            }
                            "exited" => {
                                rec.live = None;
                                rec.running_tools.clear();
                                rec.bg_tasks = 0;
                                rec.settled = true;
                                if ev.get("resume_lost") == Some(&Value::Bool(true)) {
                                    rec.native_id.clear();
                                }
                                let code = ev.get("code").and_then(Value::as_i64);
                                let nonzero = code.is_some_and(|c| c != 0);
                                // While finishing, the turn itself has ended well.
                                if rec.status != "stopped"
                                    && !rec.finishing
                                    && (rec.status == "running" || nonzero)
                                {
                                    // No code means a signal ended it, here before it gave a result.
                                    if code != Some(0) || rec.error.is_some() {
                                        if rec.error.is_none() {
                                            rec.error = Some(match code {
                                                Some(c) => {
                                                    format!("Subagent process exited with code {c}")
                                                }
                                                None => {
                                                    "Subagent process was killed before it finished"
                                                        .to_string()
                                                }
                                            });
                                        }
                                        rec.status = "failed".to_string();
                                    } else {
                                        rec.status = "exited".to_string();
                                    }
                                }
                                became_inactive = !rec.finishing;
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }

                if became_inactive
                    && rec.status == "completed"
                    && rec.active_counted
                    && rec.needs_finishing()
                {
                    rec.status = "running".to_string();
                    rec.finishing = true;
                    became_inactive = false;
                    start_finishing = true;
                }
                if became_inactive {
                    // A repeated end, such as idle after the result, is not worth another record.
                    should_notify = true;
                    first_end = rec.active_counted;
                    stop_hook_payload = self.retire(rec);
                }
            }

            if let Some(perm) = perm_to_push {
                st.pending_permissions.push(perm);
            }
            if kind == "permission_cancelled" {
                let req = ev.get("request_id").and_then(Value::as_str).unwrap_or("");
                dropped =
                    st.drop_approvals(|p| p.subagent_id == subagent_id && p.request_id == req);
            }
            if kind == "state" && ev.get("state").and_then(Value::as_str) == Some("exited") {
                dropped = st.drop_approvals(|p| p.subagent_id == subagent_id);
            }
            if !stale
                && (became_inactive
                    || matches!(
                        kind,
                        "tool"
                            | "tool_result"
                            | "error"
                            | "state"
                            | "result"
                            | "permission"
                            | "permission_cancelled"
                    ))
            {
                sub_snapshot = Some(st.subagents[idx].snapshot(&st));
            }
        }

        if let Some((kind, fields)) = record {
            self.log(kind, fields);
        }
        if first_end {
            self.log_end(subagent_id);
        }
        if let Some(payload) = stop_hook_payload {
            run_stop_hook(payload, &self.parent_emit);
        }
        if should_notify || matches!(kind, "state" | "permission") {
            self.state.1.notify_all();
        }
        if should_notify {
            self.unload_idle();
        }
        if start_finishing {
            self.start_finishing(subagent_id, gen);
        }
        if let Some(pev) = perm_event {
            (self.parent_emit)(pev);
        }
        self.report_dropped(dropped);
        if let Some(snap) = sub_snapshot {
            (self.parent_emit)(json!({
                "kind": "orch_subagent",
                "subagent": snap,
            }));
        }
        let is_result = kind == "result";
        let mut forwarded_ev = ev;
        let mut orch_ev = json!({
            "kind": "orch_event",
            "subagent_id": subagent_id,
        });
        if is_result {
            if let Some(cost) = total_cost {
                forwarded_ev["cost"] = json!(cost);
                orch_ev["cost"] = json!(cost);
            }
            if let Some(usage) = forwarded_ev.get("usage").filter(|u| !u.is_null()) {
                orch_ev["usage"] = usage.clone();
            }
        }
        orch_ev["event"] = forwarded_ev;
        (self.parent_emit)(orch_ev);
    }
}
