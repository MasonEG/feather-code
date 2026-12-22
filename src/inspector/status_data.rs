//! Status tab: shows new `InspectorStatusData`.

use super::format::{
    esc, format_budget_status_line, format_checkpoint_row, format_commas, format_context_row,
    format_duration_ms, format_rss_kb, next_permission_selection, permission_detail,
    permission_row,
};
use super::types::{BudgetInputValues, InspectorStatusData};
use super::widgets::sync_choice_items;
use super::Inspector;
use crate::util::escape_menu_label;
use fltk::prelude::*;
use std::time::{Duration, Instant};

impl Inspector {
    pub fn set_status(&mut self, data: &InspectorStatusData) {
        let had_perms = !self.state.borrow().pending_permissions.is_empty();
        let had_checkpoints = !self.state.borrow().checkpoints.is_empty();
        let had_context = !self.state.borrow().context_entries.is_empty();
        let has_perms = !data.pending_permissions.is_empty();
        let has_checkpoints = !data.checkpoints.is_empty();
        let has_context = !data.context_entries.is_empty();

        self.state.borrow_mut().updating = true;

        // Backend choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_backend,
                &mut st.backend_state,
                &data.backend_choices,
                &data.backend,
            );
        }

        // Model choices (avoid clobbering in-progress typing when focused, and only rebuild menu on change)
        let model_focused = self.input_model.has_focus()
            || self.input_model.input().has_focus()
            || self.input_model.menu_button().has_focus();
        if !model_focused {
            let need_rebuild = {
                let st = self.state.borrow();
                !st.model_choices_initialized || st.model_choices != data.model_choices
            };
            if need_rebuild {
                self.input_model.clear();
                self.input_model.add("Default");
                for m in &data.model_choices {
                    self.input_model.add(&escape_menu_label(m));
                }
                let mut st = self.state.borrow_mut();
                st.model_choices = data.model_choices.clone();
                st.model_choices_initialized = true;
            }
            let target_model = if data.model.trim().is_empty() {
                "Default"
            } else {
                data.model.trim()
            };
            if need_rebuild || self.input_model.value().as_deref() != Some(target_model) {
                self.input_model.set_value(target_model);
            }
        }

        // Effort choices
        {
            let mut st = self.state.borrow_mut();
            if data.effort_choices.is_empty() {
                let fallback = [(String::new(), "Default".to_string())];
                sync_choice_items(&mut self.choice_effort, &mut st.effort_state, &fallback, "");
                if self.choice_effort.active() {
                    self.choice_effort.deactivate();
                }
            } else {
                sync_choice_items(
                    &mut self.choice_effort,
                    &mut st.effort_state,
                    &data.effort_choices,
                    &data.effort,
                );
                if !self.choice_effort.active() {
                    self.choice_effort.activate();
                }
            }
        }

        // Mode choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_mode,
                &mut st.mode_state,
                &data.mode_choices,
                &data.mode,
            );
        }

        // Agent choices
        {
            let mut agent_items: Vec<(String, String)> =
                Vec::with_capacity(data.agent_choices.len() + 2);
            agent_items.push((String::new(), "Default agent".to_string()));
            for a in &data.agent_choices {
                agent_items.push((a.clone(), a.clone()));
            }
            if !data.plugin_agent.is_empty()
                && !agent_items.iter().any(|(v, _)| v == &data.plugin_agent)
            {
                agent_items.push((data.plugin_agent.clone(), data.plugin_agent.clone()));
            }
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_agent,
                &mut st.agent_state,
                &agent_items,
                &data.plugin_agent,
            );
        }

        // Schema choices
        {
            let mut st = self.state.borrow_mut();
            sync_choice_items(
                &mut self.choice_schema,
                &mut st.schema_state,
                &data.schema_choices,
                &data.schema_slug,
            );
        }

        if data.live_locked {
            self.choice_backend.deactivate();
            self.choice_agent.deactivate();
        } else {
            self.choice_backend.activate();
            self.choice_agent.activate();
        }

        // Live Session State
        let state_txt = if data.state_label.trim().is_empty() {
            "Ready"
        } else {
            data.state_label.trim()
        };
        let state_glyph = match state_txt {
            "Running" | "Waiting" => "●",
            "Loading history" => "◌",
            "Not connected" | "Exited" => "○",
            _ => "●",
        };
        self.lbl_state
            .set_label(&esc(&format!("State: {state_glyph} {state_txt}")));
        if let Some(theme) = self.state.borrow().theme.clone() {
            let color_key = match state_txt {
                "Running" | "Waiting" => "good",
                "Not connected" | "Exited" => "bad",
                "Loading history" => "accent",
                _ => "text",
            };
            self.lbl_state.set_label_color(theme.color(color_key));
        }

        let sid = if data.native_session_id.trim().is_empty() {
            "—"
        } else {
            data.native_session_id.trim()
        };
        self.lbl_session_id
            .set_label(&esc(&format!("Session ID: {sid}")));
        self.lbl_session_id
            .set_tooltip(&format!("Session ID: {sid}"));

        let pid_str = data
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "—".to_string());
        let mem_str = format_rss_kb(data.rss_kb);
        self.lbl_pid_mem
            .set_label(&esc(&format!("PID: {pid_str}  ·  Memory: {mem_str}")));

        // Tokens, Cost & Rate Limits
        self.lbl_tokens.set_label(&esc(&format!(
            "In: {}  ·  Out: {}",
            format_commas(data.input_tokens),
            format_commas(data.output_tokens)
        )));
        self.lbl_cache_tokens.set_label(&esc(&format!(
            "Cache R: {}  ·  W: {}",
            format_commas(data.cache_read_tokens),
            format_commas(data.cache_write_tokens)
        )));
        let cost_str = if data.total_cost_usd > 0.0 {
            format!("${:.4}", data.total_cost_usd)
        } else {
            "—".to_string()
        };
        self.lbl_cost_dur.set_label(&esc(&format!(
            "Cost: {cost_str}  ·  Last: {}",
            format_duration_ms(data.last_duration_ms)
        )));
        let context = if data.context_label.is_empty() {
            "Context: —"
        } else {
            &format!("Context: {}", data.context_label)
        };
        self.lbl_context.set_label(&esc(context));
        self.lbl_context.set_tooltip(&data.context_tooltip);
        if data.can_compact {
            self.btn_compact.set_label("Compact");
            self.btn_compact.set_tooltip(
                "Have the agent replace the older part of the conversation with a summary",
            );
        } else {
            self.btn_compact.set_label("Continue…");
            self.btn_compact.set_tooltip(
                "Continue in a new chat that starts with the first request and the newest messages",
            );
        }
        if data.can_shorten {
            self.btn_compact.activate();
        } else {
            self.btn_compact.deactivate();
        }
        let rl = if data.rate_limits_summary.trim().is_empty() {
            "Limits: —".to_string()
        } else {
            format!("Limits: {}", data.rate_limits_summary.trim())
        };
        self.lbl_rate_limits.set_label(&esc(&rl));

        // Cost & Token Guardrails
        {
            let mut st = self.state.borrow_mut();
            st.budget_current = BudgetInputValues {
                warn_cost_usd: data.budget_warn_cost,
                max_cost_usd: data.budget_max_cost,
                warn_tokens: data.budget_warn_tokens,
                max_tokens: data.budget_max_tokens,
            };
            st.budget_warned = data.budget_warned;
            st.budget_exceeded = data.budget_exceeded;
        }
        let (budget_txt, budget_color_key) = format_budget_status_line(data);
        self.lbl_budget.set_label(&esc(&budget_txt));
        if let Some(theme) = self.state.borrow().theme.clone() {
            self.lbl_budget
                .set_label_color(theme.color(budget_color_key));
        }
        let has_any_budget = data.budget_exceeded
            || data.budget_warned
            || data.budget_warn_cost.is_some()
            || data.budget_max_cost.is_some()
            || data.budget_warn_tokens.is_some()
            || data.budget_max_tokens.is_some();
        if has_any_budget {
            self.btn_clear_budget.activate();
        } else {
            self.btn_clear_budget.deactivate();
        }

        // Plugins & MCP
        let plugs = if data.plugins_summary.trim().is_empty() {
            "Plugins: None".to_string()
        } else {
            format!("Plugins: {}", data.plugins_summary.trim())
        };
        self.lbl_plugins.set_label(&esc(&plugs));
        let mcps = if data.mcp_summary.trim().is_empty() {
            "MCP: None".to_string()
        } else {
            format!("MCP: {}", data.mcp_summary.trim())
        };
        self.lbl_mcp.set_label(&esc(&mcps));

        // Pending Permissions
        let (selected, was_empty, just_emptied) = {
            let mut st = self.state.borrow_mut();
            let was_empty = st.pending_permissions.is_empty();
            st.pending_permissions = data.pending_permissions.clone();
            if !was_empty && data.pending_permissions.is_empty() {
                st.perms_emptied_at = Some(Instant::now());
            }
            let just_emptied = st
                .perms_emptied_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1));
            (st.selected_perm.take(), was_empty, just_emptied)
        };
        let n_perms = data.pending_permissions.len();
        self.tab_status.set_label(&if n_perms == 0 {
            "Status".to_string()
        } else {
            format!("Status ({n_perms})")
        });
        self.hdr_perms.set_label(&if n_perms == 0 {
            "Pending Permissions".to_string()
        } else {
            format!("Pending Permissions ({n_perms})")
        });

        self.list_perms.clear();
        for p in &data.pending_permissions {
            self.list_perms.add(&esc(&permission_row(p)));
        }
        let idx = next_permission_selection(
            selected.as_ref(),
            was_empty,
            just_emptied,
            &data.pending_permissions,
        );
        let item = idx.map(|i| data.pending_permissions[i].clone());
        let detail = match &item {
            Some(item) => permission_detail(item),
            None if n_perms > 0 => "Select a request to review and answer it.".to_string(),
            None => String::new(),
        };
        // Leave the text alone when unchanged, keeping the reader's scroll and selection.
        if self.perm_buf.text() != detail {
            self.perm_buf.set_text(&detail);
        }
        if let Some(i) = idx {
            self.list_perms.select((i + 1) as i32);
            self.btn_perm_allow.activate();
            self.btn_perm_always.activate();
            self.btn_perm_deny.activate();
        } else {
            self.btn_perm_allow.deactivate();
            self.btn_perm_always.deactivate();
            self.btn_perm_deny.deactivate();
        }
        self.state.borrow_mut().selected_perm = item;

        // Turn Checkpoints
        {
            let mut st = self.state.borrow_mut();
            st.checkpoints = data.checkpoints.clone();
        }
        self.hdr_checkpoints
            .set_label(&if data.checkpoints.is_empty() {
                "Turn Checkpoints".to_string()
            } else {
                format!("Turn Checkpoints ({})", data.checkpoints.len())
            });
        self.list_checkpoints.clear();
        for cp in &data.checkpoints {
            self.list_checkpoints.add(&esc(&format_checkpoint_row(cp)));
        }
        if !data.checkpoints.is_empty() {
            let prev_turn = self.state.borrow().selected_checkpoint_turn;
            let idx = prev_turn
                .and_then(|t| data.checkpoints.iter().position(|c| c.turn_index == t))
                .unwrap_or(data.checkpoints.len() - 1);
            self.list_checkpoints.select((idx + 1) as i32);
            self.state.borrow_mut().selected_checkpoint_turn =
                Some(data.checkpoints[idx].turn_index);
            self.btn_rewind_checkpoint.activate();
        } else {
            self.state.borrow_mut().selected_checkpoint_turn = None;
            self.btn_rewind_checkpoint.deactivate();
        }

        // Active Context & Rules
        {
            let mut st = self.state.borrow_mut();
            st.context_entries = data.context_entries.clone();
        }
        self.hdr_context
            .set_label(&if data.context_entries.is_empty() {
                "Active Context & Rules".to_string()
            } else {
                format!("Active Context & Rules ({})", data.context_entries.len())
            });
        self.list_context.clear();
        for entry in &data.context_entries {
            self.list_context.add(&esc(&format_context_row(entry)));
        }
        if !data.context_entries.is_empty() {
            let prev_path = self.state.borrow().selected_context_path.clone();
            let idx = prev_path
                .and_then(|p| data.context_entries.iter().position(|e| e.path == p))
                .unwrap_or(0);
            self.list_context.select((idx + 1) as i32);
            self.state.borrow_mut().selected_context_path =
                Some(data.context_entries[idx].path.clone());
            self.btn_ctx_edit.activate();
            self.btn_ctx_reveal.activate();
        } else {
            self.state.borrow_mut().selected_context_path = None;
            self.btn_ctx_edit.deactivate();
            self.btn_ctx_reveal.deactivate();
        }

        self.state.borrow_mut().updating = false;

        if had_perms != has_perms
            || had_checkpoints != has_checkpoints
            || had_context != has_context
        {
            let (bx, by, bw, bh) = self.state.borrow().last_bounds;
            if bw > 0 && bh > 0 {
                self.layout(bx, by, bw, bh);
            }
        }
        self.tab_status.redraw();
        self.status_scroll.redraw();
    }
}
