//! Applies an event from a tab's agent to the tab and the window.
use super::*;

/// How a message to the main agent is announced. `channel` is set for a mention in a group chat.
fn message_heading(from: &str, channel: Option<&str>) -> String {
    match channel.filter(|c| !c.is_empty()) {
        Some(channel) => format!("{from} mentioned you in {channel}"),
        None => format!("Message from {from}"),
    }
}

impl Desktop {
    fn note_withdrawn(&mut self, i: usize, tool: &str) {
        self.tabs[i].show(&json!({
            "kind": "note",
            "text": format!("The agent no longer needs an answer about {tool}."),
        }));
    }

    pub(super) fn event(&mut self, id: usize, ev: Value) {
        WITHDRAWN.handled(id, &ev);
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let kind = ev["kind"].as_str().unwrap_or("");
        if !self.tabs[i].session.accepts(&ev) {
            return;
        }
        if !matches!(
            kind,
            "orch_chat"
                | "orch_subagent"
                | "orch_event"
                | "orch_message"
                | "orch_permission"
                | "orch_permission_resolved"
        ) {
            if kind == "user" {
                if let Some(turn_idx) = ev.get("turn_index").and_then(Value::as_u64) {
                    let blocks = self.tabs[i].log.as_ref().map_or(0, |l| l.block_count());
                    self.tabs[i]
                        .session
                        .finalize_checkpoint_blocks(turn_idx as usize, blocks);
                }
            }
            self.tabs[i].show(&ev);
        }
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        s.event(&ev, &self.cfg, emitter(self.tx, id));
        if kind == "commands" {
            // An agent can tell of one without the other.
            if let Some(models) = ev["models"].as_array() {
                tab.models = models
                    .iter()
                    .filter_map(|m| m.as_str().or(m["value"].as_str()).map(String::from))
                    .collect();
            }
            let mut should_persist = false;
            if let Some(commands) = ev["commands"].as_array() {
                tab.commands = commands
                    .iter()
                    .filter_map(|c| {
                        let name = c["name"].as_str().or_else(|| c.as_str())?;
                        let desc = c["description"].as_str().unwrap_or("");
                        Some((name.to_owned(), desc.to_owned()))
                    })
                    .collect();
                let (backend, cwd) = (&tab.session.backend, &tab.session.cwd);
                should_persist =
                    connections::store_commands(&mut self.cfg, backend, cwd, &tab.commands);
            }
            if ev["models"].is_array() && !tab.models.is_empty() {
                connections::store_models(&mut self.cfg, &tab.session.backend, &tab.models);
                should_persist = true;
            }
            if i == self.active {
                self.ui.update_efforts(&tab.session);
                self.sync_inspector_status();
                self.commands_changed();
            }
            if should_persist {
                let _ = self.persist();
            }
            return;
        }
        if matches!(kind, "limits" | "context") {
            if i == self.active {
                self.ui.status(&self.tabs[i], &self.memory, &self.cfg);
                self.sync_inspector_status();
            }
            return;
        }
        if kind == "orch_chat" {
            // A mention arrives as its own `orch_message`; a post alone asks for no attention.
            if i == self.active {
                self.sync_inspector_subagents();
            }
            return;
        }
        if kind == "orch_message" {
            if ev["to"].as_str() == Some("main") {
                let from = ev["from_label"].as_str().unwrap_or("Subagent");
                let text = ev["text"].as_str().unwrap_or("");
                let heading = message_heading(from, ev["channel"].as_str());
                let mut short: String = text.chars().take(500).collect();
                if short.len() < text.len() {
                    short.push('…');
                }
                self.tabs[i].show(&json!({
                    "kind": "note",
                    "text": format!("{heading}: {short}"),
                }));
                let fg_active = self.ui.window_focused && i == self.active;
                if should_notify_attention_event(&self.cfg, fg_active) {
                    let title = self.tabs[i].title();
                    let _ = sys::desktop_notify(&format!("{heading}: {title}"), &short);
                }
            }
            if i == self.active {
                self.sync_inspector_subagents();
            }
            return;
        }
        if kind == "orch_subagent" {
            let sub_id = ev["subagent"]["id"].as_str().unwrap_or("").to_string();
            let sub_label = ev["subagent"]["label"]
                .as_str()
                .unwrap_or(&sub_id)
                .to_string();
            let sub_status = ev["subagent"]["status"].as_str().unwrap_or("");
            if matches!(sub_status, "completed" | "failed" | "stopped" | "exited") {
                self.schedule_changes_refresh(i, false);
            }
            if matches!(sub_status, "completed" | "failed")
                && !sub_id.is_empty()
                && self.tabs[i].notified_subagents.insert(sub_id)
            {
                let fg_active = self.ui.window_focused && i == self.active;
                if should_notify_attention_event(&self.cfg, fg_active) {
                    let title = self.tabs[i].title();
                    let _ =
                        sys::desktop_notify(&format!("Subagent {sub_status}: {title}"), &sub_label);
                }
            }
            if i == self.active {
                self.sync_inspector_subagents();
                self.sync_inspector_status();
            }
            return;
        }
        if kind == "orch_event" {
            let sub_kind = ev["event"]["kind"].as_str().unwrap_or("");
            if sub_kind == "tool_result" {
                self.schedule_changes_refresh(i, false);
            }
            if i == self.active {
                let is_sub_tab = self.ui.inspector.root.visible()
                    && self.ui.inspector.active_tab() == InspectorTab::Subagents;
                if is_sub_tab || sub_kind != "delta" {
                    self.sync_inspector_subagents();
                }
                if sub_kind == "result" {
                    self.sync_inspector_status();
                }
            }
            return;
        }
        if matches!(kind, "orch_permission" | "orch_permission_resolved") {
            if kind == "orch_permission" {
                let request = crate::orchestrator::describe_tool(
                    ev["permission"]["tool"].as_str().unwrap_or("a tool"),
                    &ev["permission"]["input"],
                );
                let who = ev["permission"]["subagent_label"]
                    .as_str()
                    .unwrap_or("A subagent");
                self.tabs[i].show(&json!({
                    "kind": "note",
                    "text": format!("{who} waits for your approval: {request}. Answer in the Inspector's Status tab (Ctrl+J)."),
                }));
                let fg_active = self.ui.window_focused && i == self.active;
                if should_notify_attention_event(&self.cfg, fg_active) {
                    let title = self.tabs[i].title();
                    let _ = sys::desktop_notify(
                        &format!("Subagent permission: {title}"),
                        &format!("{who} waits for your approval: {request}"),
                    );
                }
            }
            self.refresh();
            return;
        }
        if matches!(kind, "tool_result" | "result") {
            self.schedule_changes_refresh(i, false);
        }
        if kind == "tool_result"
            && i == self.active
            && (ev
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty())
                || !self.tabs[i].session.native_subagents.is_empty())
        {
            self.sync_inspector_subagents();
        }
        if matches!(kind, "delta" | "block" | "tool") {
            let has_parent = ev
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty());
            let is_agent_tool =
                kind == "tool" && matches!(ev["name"].as_str(), Some("Agent" | "Task"));
            if i == self.active && (has_parent || is_agent_tool) {
                let is_sub_tab = self.ui.inspector.root.visible()
                    && self.ui.inspector.active_tab() == InspectorTab::Subagents;
                if is_sub_tab || kind != "delta" {
                    self.sync_inspector_subagents();
                }
            }
        }
        if kind == "task" && ev["op"].as_str() == Some("end") {
            self.schedule_changes_refresh(i, false);
        }
        let title = self.tabs[i].title();
        if kind == "permission" {
            let tool = ev["tool"].as_str().unwrap_or("tool");
            let reason = ev["reason"].as_str().unwrap_or("");
            if i != self.active {
                self.tabs[i].session.queue_main_permission(&ev);
                self.tabs[i].unread = true;
                if should_notify_attention_event(&self.cfg, false) {
                    let body = if reason.trim().is_empty() {
                        format!("{tool} requires approval")
                    } else {
                        format!("{tool}: {reason}")
                    };
                    let _ = sys::desktop_notify(&format!("Permission needed: {title}"), &body);
                }
                self.refresh();
                return;
            }
            // The agent may have been interrupted before this request got its turn.
            if WITHDRAWN.contains(id, &ev) {
                self.note_withdrawn(i, tool);
                return;
            }
            if !self.ui.window_focused && notifications_enabled(&self.cfg) {
                let body = if reason.trim().is_empty() {
                    format!("{tool} requires approval")
                } else {
                    format!("{tool}: {reason}")
                };
                let _ = sys::desktop_notify(&format!("Permission needed: {title}"), &body);
            }
            let (options, grant_scope) = crate::permission_modes::request_choices(&ev);
            let request = inspector_sync::permission_content(
                "Main",
                tool,
                reason,
                &ev["input"],
                options,
                grant_scope,
            );
            let decision = theme::permission_dialog(&title, &request, &self.theme, &|| {
                WITHDRAWN.contains(id, &ev)
            });
            let Some(decision) = decision else {
                self.note_withdrawn(i, tool);
                return;
            };
            if let Some(b) = &self.tabs[i].session.live {
                if let Err(e) = b.respond(ev["request_id"].as_str().unwrap_or(""), decision) {
                    crate::prompt::alert(&e)
                }
            }
        }
        if i == self.active
            && matches!(self.tabs[i].session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "effort" | "state")
        {
            self.ui.update_efforts(&self.tabs[i].session);
        }
        if i == self.active
            && matches!(self.tabs[i].session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "modes" | "mode_changed" | "init" | "state")
        {
            self.ui.update_modes(&self.tabs[i].session);
        }
        if kind == "result"
            || (kind == "state"
                && ev["state"].as_str() == Some("idle")
                && ev.get("program").is_none())
        {
            if let Some(summary) = self.tabs[i].session.last_turn_summary.clone() {
                if summary.completed_seq != self.tabs[i].last_notified_turn_seq {
                    self.tabs[i].last_notified_turn_seq = summary.completed_seq;
                    let had_subagents = !self.tabs[i].session.native_subagents.is_empty()
                        || self.tabs[i]
                            .session
                            .orchestrator
                            .as_ref()
                            .is_some_and(|o| !o.subagent_snapshots().is_empty());
                    let fg_active = self.ui.window_focused && i == self.active;
                    if should_notify_turn_finished(
                        &self.cfg,
                        fg_active,
                        self.tabs[i].session.last_turn_duration,
                        summary.duration_ms,
                        had_subagents,
                    ) {
                        let secs = summary.duration_ms as f64 / 1000.0;
                        let _ = sys::desktop_notify(
                            &format!("Finished: {title}"),
                            &format!("{} completed in {secs:.1}s", summary.backend),
                        );
                    }
                }
            }
            self.maybe_emit_compare_summary(i);
        }
        if matches!(
            kind,
            "state"
                | "result"
                | "init"
                | "user"
                | "error"
                | "effort"
                | "modes"
                | "mode_changed"
                | "task"
                | "tasks"
                | "permission_cancelled"
        ) {
            if kind == "state" && ev["state"] == "exited" {
                self.tabs[i].rss_kb = None;
            }
            if i != self.active && matches!(kind, "result" | "error") {
                self.tabs[i].unread = true;
            }
            if i == self.active {
                self.ui.lock_options(self.tabs[i].session.live.is_some());
            }
            self.refresh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mention_names_its_chat() {
        assert_eq!(message_heading("sub-1", None), "Message from sub-1");
        assert_eq!(message_heading("sub-1", Some("")), "Message from sub-1");
        assert_eq!(
            message_heading("Reviewer", Some("#global")),
            "Reviewer mentioned you in #global"
        );
    }
}
