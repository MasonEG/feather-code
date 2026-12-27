//! Applies the events a backend posts to its tab.
use super::traces::is_agent_task;
use super::*;

static TURN_COMPLETED_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_completed_seq() -> u64 {
    TURN_COMPLETED_SEQ.fetch_add(1, Ordering::Relaxed) + 1
}

impl Session {
    pub fn accepts(&self, ev: &Value) -> bool {
        ev["generation"]
            .as_u64()
            .is_none_or(|g| g == self.generation)
    }

    pub fn event(&mut self, ev: &Value, cfg: &Value, emit: Emit) {
        if !self.accepts(ev) || ev["replay"] == true {
            // History an agent replayed because nothing here had it: keep it, so that next time it is here.
            if self.accepts(ev) && ev["archive"] == true {
                self.archive_event(ev);
            }
            return;
        }
        let kind_str = ev["kind"].as_str().unwrap_or("");
        if kind_str != "user" || ev.get("turn_index").is_none() {
            self.archive_event(ev);
        }
        if let Some(reg) = &self.plugin_registry {
            crate::plugin_bridge::on_session_event(
                ev,
                reg,
                &self.backend,
                &self.cwd,
                self.trusted_project,
                &mut self.tool_names,
                &emit,
            );
        }
        match ev["kind"].as_str() {
            Some("init") => {
                if let Some(id) = ev["native_id"].as_str().filter(|s| !s.is_empty()) {
                    self.resume = id.into();
                    self.show_replay = Some(false);
                    if self.fork {
                        self.history_path.clear();
                        self.fork = false;
                    }
                    if !self.archive_meta_written {
                        self.archive_key = id.to_string();
                    }
                    self.write_archive_meta();
                }
                if matches!(self.backend.as_str(), "acp" | "antigravity") {
                    if let Some(mode) = ev["modes"]["currentModeId"].as_str() {
                        self.mode = mode.into();
                        self.sync_parent_options();
                    }
                }
            }
            Some("context") => self.note_context(ev),
            Some("commands") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                self.note_commands(ev)
            }
            Some("commands") if self.backend == "claude" => {
                self.claude_efforts = ev["efforts"].clone()
            }
            Some("effort") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                self.acp_effort = ev.clone();
                if let Some(cur) = ev["current"].as_str().filter(|s| !s.is_empty()) {
                    self.effort = cur.into();
                    self.sync_parent_options();
                }
            }
            Some("modes") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                self.acp_modes = ev.clone();
                if let Some(cur) = ev["current"].as_str().filter(|s| !s.is_empty()) {
                    self.mode = cur.into();
                    self.sync_parent_options();
                }
            }
            Some("mode_changed") if matches!(self.backend.as_str(), "acp" | "antigravity") => {
                if let Some(cur) = ev["mode"].as_str().filter(|s| !s.is_empty()) {
                    self.mode = cur.into();
                    self.sync_parent_options();
                    if let Some(obj) = self.acp_modes.as_object_mut() {
                        obj.insert("current".into(), json!(cur));
                    }
                }
            }
            Some("delta") | Some("block") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                if !parent.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(parent) {
                        let block = ev["block"].as_str().unwrap_or("text");
                        let text = ev["text"].as_str().unwrap_or("");
                        if block == "text" && !text.is_empty() {
                            if ev["kind"].as_str() == Some("delta") {
                                trace.output.push_str(text);
                                if !trace.streaming_delta
                                    && !trace.transcript.is_empty()
                                    && !trace.transcript.ends_with('\n')
                                {
                                    trace.transcript.push('\n');
                                }
                                trace.transcript.push_str(text);
                                trace.streaming_delta = true;
                            } else {
                                trace.streaming_delta = false;
                                if !trace.output.is_empty() && !trace.output.ends_with('\n') {
                                    trace.output.push('\n');
                                }
                                trace.output.push_str(text);
                                if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n')
                                {
                                    trace.transcript.push('\n');
                                }
                                trace.transcript.push_str(text);
                            }
                            trace.trim();
                        }
                    }
                }
            }
            Some("tool") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                let raw_name = ev["name"].as_str().unwrap_or("");
                let id = ev["id"].as_str().unwrap_or("");
                let input = &ev["input"];
                if parent.is_empty() {
                    if matches!(raw_name, "Agent" | "Task") && !id.is_empty() {
                        let sub_type = input["subagent_type"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(raw_name);
                        let desc = input["description"]
                            .as_str()
                            .or(input["prompt"].as_str())
                            .unwrap_or("")
                            .trim();
                        let short_desc: String =
                            desc.lines().next().unwrap_or("").chars().take(60).collect();
                        let label = if short_desc.is_empty() {
                            sub_type.to_string()
                        } else {
                            format!("{sub_type}: {short_desc}")
                        };
                        let model = input["model"].as_str().unwrap_or("").trim().to_string();
                        let mut transcript = String::new();
                        if let Some(prompt) =
                            input["prompt"].as_str().filter(|s| !s.trim().is_empty())
                        {
                            transcript.push_str(&format!("[prompt] {}\n", prompt.trim()));
                        }
                        self.record_native_subagent(NativeSubagentTrace {
                            id: id.to_string(),
                            tool_use_id: id.to_string(),
                            task_id: String::new(),
                            label,
                            subagent_type: sub_type.to_string(),
                            status: "running".to_string(),
                            model,
                            transcript,
                            output: String::new(),
                            error: None,
                            tool_count: 0,
                            duration_ms: 0,
                            files_touched: Vec::new(),
                            streaming_delta: false,
                        });
                    } else {
                        self.attribution
                            .record_tool_file_edit("Main", raw_name, input, &self.cwd);
                    }
                } else if let Some(trace) = self.native_subagents.get_mut(parent) {
                    trace.streaming_delta = false;
                    trace.tool_count += 1;
                    if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                        trace.transcript.push('\n');
                    }
                    trace.transcript.push_str(&format!("[tool] {raw_name}\n"));
                    trace.trim();
                    let attr_label = format!("Task:{}", trace.subagent_type);
                    for p in crate::inspector::extract_tool_file_paths(raw_name, input) {
                        if !trace.files_touched.iter().any(|existing| existing == &p) {
                            trace.files_touched.push(p.clone());
                        }
                        self.attribution.record(&attr_label, &p, &self.cwd);
                    }
                }
            }
            Some("tool_result") => {
                let parent = ev["parent"].as_str().unwrap_or("");
                let id = ev["id"].as_str().unwrap_or("");
                let failed = ev["is_error"] == true;
                let content = ev["content"].as_str().unwrap_or("");
                if !parent.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(parent) {
                        trace.streaming_delta = false;
                        let snippet: String = content
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect();
                        let prefix = if failed { "[tool error]" } else { "[tool ok]" };
                        if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                            trace.transcript.push('\n');
                        }
                        if snippet.is_empty() {
                            trace.transcript.push_str(&format!("{prefix}\n"));
                        } else {
                            trace.transcript.push_str(&format!("{prefix} {snippet}\n"));
                        }
                        trace.trim();
                    }
                } else if !id.is_empty() {
                    if let Some(trace) = self.native_subagents.get_mut(id) {
                        if let Some(n) = ev["meta"]["totalToolUseCount"].as_u64() {
                            trace.tool_count = trace.tool_count.max(n as usize);
                        }
                        if let Some(ms) = ev["meta"]["totalDurationMs"].as_u64() {
                            trace.duration_ms = ms;
                        }
                        if let Some(m) = ev["meta"]["resolvedModel"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                        {
                            trace.model = m.to_string();
                        }
                        let async_launched =
                            ev["meta"]["status"].as_str() == Some("async_launched");
                        if !async_launched && trace.status == "running" {
                            trace.status = if failed { "failed" } else { "completed" }.to_string();
                        }
                        if failed {
                            let err_snip: String = content
                                .lines()
                                .next()
                                .unwrap_or("Subagent failed")
                                .chars()
                                .take(200)
                                .collect();
                            trace.error = Some(err_snip);
                        }
                        if !async_launched
                            && !content.trim().is_empty()
                            && trace.output.trim().is_empty()
                        {
                            trace.output = content.to_string();
                            if !trace.transcript.is_empty() && !trace.transcript.ends_with('\n') {
                                trace.transcript.push('\n');
                            }
                            trace.transcript.push_str(content);
                            trace.trim();
                        }
                    }
                }
            }
            Some("task") => {
                let id = ev["task_id"].as_str().unwrap_or("");
                let op = ev["op"].as_str().unwrap_or("");
                let tuid = ev["tool_use_id"].as_str().unwrap_or("");
                let agent = is_agent_task(ev);
                let background = ev["background"] == true || ev["patch"]["is_backgrounded"] == true;
                if !id.is_empty() {
                    let status = match op {
                        "end" => ev["status"].as_str().unwrap_or("completed"),
                        "completed" | "stopped" => op,
                        "update" => ev["patch"]["status"].as_str().unwrap_or("running"),
                        _ => "running",
                    };
                    let label = ev["description"]
                        .as_str()
                        .or(ev["summary"].as_str())
                        .unwrap_or("")
                        .trim();
                    if let Some(t) = self.bg_tasks.iter_mut().find(|t| t.id == id) {
                        t.status = status.into();
                        t.agent = agent.unwrap_or(t.agent);
                        t.background |= background;
                        if !label.is_empty() {
                            t.label = label.chars().take(60).collect();
                        }
                        if !tuid.is_empty() {
                            t.tool_use_id = tuid.into();
                        }
                    } else if ev["ambient"] != true {
                        self.bg_tasks.push(BgTask {
                            id: id.into(),
                            label: if label.is_empty() {
                                id.into()
                            } else {
                                label.chars().take(60).collect()
                            },
                            status: status.into(),
                            tool_use_id: tuid.into(),
                            agent: agent.unwrap_or(self.native_subagents.contains_key(tuid)),
                            background,
                        });
                    }
                }

                // Update matching NativeSubagentTrace (or create when started directly via task event).
                let trace_key = if !tuid.is_empty() {
                    Some(tuid.to_string())
                } else if !id.is_empty() {
                    self.native_subagents
                        .iter()
                        .find(|(_, t)| t.task_id == id || t.id == id)
                        .map(|(k, _)| k.clone())
                } else {
                    None
                };
                if let Some(key) = trace_key {
                    if !self.native_subagents.contains_key(&key)
                        && ev["ambient"] != true
                        && agent == Some(true)
                        && matches!(op, "start" | "started" | "progress" | "")
                    {
                        let sub_type = ev["subagent_type"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("Task");
                        let desc = ev["description"]
                            .as_str()
                            .or(ev["summary"].as_str())
                            .unwrap_or("")
                            .trim();
                        let short: String = desc.chars().take(60).collect();
                        let label = if short.is_empty() {
                            sub_type.to_string()
                        } else {
                            format!("{sub_type}: {short}")
                        };
                        self.record_native_subagent(NativeSubagentTrace {
                            id: key.clone(),
                            tool_use_id: key.clone(),
                            task_id: id.to_string(),
                            label,
                            subagent_type: sub_type.to_string(),
                            status: "running".to_string(),
                            model: String::new(),
                            transcript: String::new(),
                            output: String::new(),
                            error: None,
                            tool_count: 0,
                            duration_ms: 0,
                            files_touched: Vec::new(),
                            streaming_delta: false,
                        });
                    }
                    if let Some(trace) = self.native_subagents.get_mut(&key) {
                        if !id.is_empty() {
                            trace.task_id = id.to_string();
                        }
                        if let Some(n) = ev["tools"].as_u64() {
                            trace.tool_count = trace.tool_count.max(n as usize);
                        }
                        if let Some(ms) = ev["ms"].as_u64() {
                            trace.duration_ms = ms;
                        }
                        match op {
                            "start" | "started" => {
                                trace.status = "running".to_string();
                            }
                            "progress" => {
                                trace.status = "running".to_string();
                                if let Some(s) =
                                    ev["summary"].as_str().filter(|s| !s.trim().is_empty())
                                {
                                    let line = format!("[progress] {}", s.trim());
                                    if !trace.transcript.ends_with(&line) {
                                        if !trace.transcript.is_empty()
                                            && !trace.transcript.ends_with('\n')
                                        {
                                            trace.transcript.push('\n');
                                        }
                                        trace.transcript.push_str(&format!("{line}\n"));
                                    }
                                }
                            }
                            "update" => {
                                if let Some(st) = ev["patch"]["status"].as_str() {
                                    trace.status = st.to_string();
                                }
                            }
                            "end" | "completed" | "stopped" => {
                                let st = if op == "end" {
                                    ev["status"].as_str().unwrap_or("completed")
                                } else {
                                    op
                                };
                                trace.status = st.to_string();
                                if let Some(sum) =
                                    ev["summary"].as_str().filter(|s| !s.trim().is_empty())
                                {
                                    if trace.output.trim().is_empty() {
                                        trace.output = sum.to_string();
                                    }
                                    if st == "failed" && trace.error.is_none() {
                                        trace.error = Some(sum.to_string());
                                    }
                                    if !trace.transcript.contains(sum.trim()) {
                                        if !trace.transcript.is_empty()
                                            && !trace.transcript.ends_with('\n')
                                        {
                                            trace.transcript.push('\n');
                                        }
                                        trace.transcript.push_str(sum);
                                    }
                                }
                            }
                            _ => {}
                        }
                        trace.trim();
                    }
                }
            }
            Some("tasks") => {
                if let Some(arr) = ev["tasks"].as_array() {
                    let known = std::mem::take(&mut self.bg_tasks);
                    self.bg_tasks = arr
                        .iter()
                        .filter_map(|v| {
                            let id = v["task_id"].as_str().or(v["id"].as_str())?;
                            let status = v["status"].as_str().unwrap_or("running");
                            let label = v["description"]
                                .as_str()
                                .or(v["summary"].as_str())
                                .unwrap_or(id);
                            let was = known.iter().find(|t| t.id == id);
                            let agent = is_agent_task(v).or(was.map(|t| t.agent));
                            Some(BgTask {
                                agent: agent.unwrap_or(false),
                                background: true,
                                id: id.into(),
                                label: label.chars().take(60).collect(),
                                status: status.into(),
                                tool_use_id: v["tool_use_id"].as_str().unwrap_or("").into(),
                            })
                        })
                        .collect();
                }
            }
            Some("permission_cancelled") => {
                let id = ev["request_id"].as_str().unwrap_or("");
                self.pending_main_perms.retain(|p| p.request_id != id);
            }
            Some("limits") => {
                let formatted = format_rate_limits(&ev["windows"]);
                if !formatted.is_empty() {
                    self.rate_limits_summary = formatted;
                }
            }
            Some("orch_event") => {
                if let Some(sub_ev) = ev.get("event") {
                    match sub_ev["kind"].as_str() {
                        Some("tool") => {
                            let sub_id = ev["subagent_id"].as_str().unwrap_or("");
                            let tool_name = sub_ev["name"].as_str().unwrap_or("");
                            let input = &sub_ev["input"];
                            let (label, sub_cwd) = self
                                .orchestrator
                                .as_ref()
                                .and_then(|o| {
                                    o.subagent_snapshots()
                                        .into_iter()
                                        .find(|s| s.id == sub_id)
                                        .map(|s| {
                                            let lbl = if s.label.trim().is_empty() {
                                                s.id
                                            } else {
                                                s.label
                                            };
                                            (lbl, s.cwd)
                                        })
                                })
                                .unwrap_or_else(|| (sub_id.to_string(), self.cwd.clone()));
                            self.attribution
                                .record_tool_file_edit(&label, tool_name, input, &sub_cwd);
                        }
                        Some("result") => {
                            let sub_id = ev["subagent_id"].as_str().unwrap_or("");
                            let cost = ev["cost"]
                                .as_f64()
                                .or_else(|| sub_ev["cost"].as_f64())
                                .or_else(|| sub_ev["total_cost_usd"].as_f64())
                                .or_else(|| sub_ev["cost_usd"].as_f64())
                                .unwrap_or(0.0);
                            let usage = ev
                                .get("usage")
                                .filter(|v| v.is_object())
                                .or_else(|| sub_ev.get("usage").filter(|v| v.is_object()));
                            let in_tok =
                                usage.and_then(|u| u["input_tokens"].as_u64()).unwrap_or(0);
                            let out_tok =
                                usage.and_then(|u| u["output_tokens"].as_u64()).unwrap_or(0);
                            self.record_subagent_usage_for(sub_id, cost, in_tok, out_tok);
                            self.evaluate_budget(cfg, &emit);
                        }
                        _ => {}
                    }
                }
            }
            Some("error") => {
                self.last_turn_is_error = true;
            }
            Some("result") => {
                if let Some(started) = self.turn_started_at.take() {
                    self.last_turn_duration = Some(started.elapsed());
                }
                let result_ms = ev["duration_ms"]
                    .as_u64()
                    .or_else(|| ev["duration_ms"].as_f64().map(|v| v.max(0.0) as u64));
                if let Some(ms) = result_ms {
                    self.last_duration_ms = ms;
                }
                if let Some(cost) = ev["cost"].as_f64() {
                    self.add_cost(cost);
                }
                if let Some(u) = ev.get("usage").filter(|v| v.is_object()) {
                    self.input_tokens += u["input_tokens"].as_u64().unwrap_or(0);
                    self.output_tokens += u["output_tokens"].as_u64().unwrap_or(0);
                    self.cache_read_tokens += u["cache_read_input_tokens"]
                        .as_u64()
                        .or_else(|| u["cached_input_tokens"].as_u64())
                        .unwrap_or(0);
                    self.cache_write_tokens +=
                        u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                }
                if ev["is_error"] == true {
                    self.last_turn_is_error = true;
                    self.unqueue();
                }
                let summary_ms = result_ms
                    .unwrap_or_else(|| self.last_turn_duration.map_or(0, |d| d.as_millis() as u64));
                self.last_turn_summary = Some(TurnSummary {
                    backend: self.backend.clone(),
                    model: self.model.clone(),
                    duration_ms: summary_ms,
                    cost_usd: self.total_cost_usd(),
                    is_error: self.last_turn_is_error,
                    completed_seq: next_completed_seq(),
                });
                self.evaluate_budget(cfg, &emit);
            }
            Some("state") => match ev["state"].as_str() {
                Some("running" | "waiting") => {
                    self.running = true;
                    self.exited = false;
                    if self.turn_started_at.is_none() {
                        self.turn_started_at = Some(Instant::now());
                    }
                }
                Some("exited") => {
                    if ev["unsent"] == true {
                        self.take_back_last_sent();
                    }
                    if ev["resume_lost"] == true {
                        self.resume.clear();
                    }
                    self.exited = true;
                    // `live` stays for stop() to see, or the SessionEnd hooks would not run.
                    self.stop();
                }
                // The initial idle announcement precedes the first running event.
                Some("idle") if ev.get("program").is_none() => {
                    if ev["unsent"] == true {
                        self.take_back_last_sent();
                    }
                    let was_running = self.running;
                    self.running = false;
                    self.exited = false;
                    if let Some(started) = self.turn_started_at.take() {
                        self.last_turn_duration = Some(started.elapsed());
                    }
                    if ev["failed"] == true {
                        self.last_turn_is_error = true;
                    }
                    if self.last_turn_summary.is_none() && (was_running || self.turns_sent > 0) {
                        let summary_ms = self
                            .last_turn_duration
                            .map_or(self.last_duration_ms, |d| d.as_millis() as u64);
                        self.last_turn_summary = Some(TurnSummary {
                            backend: self.backend.clone(),
                            model: self.model.clone(),
                            duration_ms: summary_ms,
                            cost_usd: self.total_cost_usd(),
                            is_error: self.last_turn_is_error,
                            completed_seq: next_completed_seq(),
                        });
                    } else if ev["failed"] == true {
                        if let Some(summary) = &mut self.last_turn_summary {
                            summary.is_error = true;
                        }
                    }
                    if ev["failed"] == true {
                        self.unqueue();
                    } else if !self.queue.is_empty() {
                        if let Err(err) = self.dispatch(cfg, emit.clone()) {
                            emit(json!({"kind":"error","text":err}));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn turn_duration_and_compare_turn_summary_lifecycle() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.backend = "claude".into();
        tab.model = "sonnet".into();
        tab.live = Some(MockBackend::new(false));
        let emit: Emit = Arc::new(|_| {});

        tab.draft = "Compare turn 1".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.turn_started_at.is_some());
        assert!(tab.last_turn_summary.is_none());

        tab.event(
            &json!({"kind": "result", "duration_ms": 1234, "cost": 0.042, "is_error": false}),
            &cfg,
            emit.clone(),
        );
        assert!(tab.last_turn_duration.is_some());
        let s1 = tab.last_turn_summary.clone().unwrap();
        assert_eq!(s1.backend, "claude");
        assert_eq!(s1.model, "sonnet");
        assert_eq!(s1.duration_ms, 1234);
        assert!((s1.cost_usd - 0.042).abs() < 1e-9);
        assert!(!s1.is_error);
        tab.event(
            &json!({"kind": "state", "state": "idle"}),
            &cfg,
            emit.clone(),
        );
        assert!(!tab.running);
        assert_eq!(
            tab.last_turn_summary.as_ref().unwrap().completed_seq,
            s1.completed_seq
        );

        // Idle without result also populates summary on error/completion
        tab.draft = "Compare turn 2".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert!(tab.running);
        assert!(tab.last_turn_summary.is_none());
        tab.event(
            &json!({"kind": "state", "state": "idle", "failed": true}),
            &cfg,
            emit,
        );
        let s2 = tab.last_turn_summary.clone().unwrap();
        assert!(s2.is_error);
        assert!(s2.completed_seq > s1.completed_seq);
    }
}
