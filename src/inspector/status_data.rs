//! Status tab: shows new `InspectorStatusData`.

use super::format::{
    esc, format_budget_status_line, format_checkpoint_row, format_commas, format_duration_ms,
    format_rss_kb, next_permission_selection, permission_detail, permission_row,
};
use super::types::{BudgetInputValues, InspectorStatusData, PendingPermissionItem};
use super::widgets::{refill, sync_choice_items};
use super::{Inspector, UsageVisualState};
use crate::highlight;
use fltk::prelude::*;
use std::time::{Duration, Instant};

/// Syntax styles of a permission's details: some lines of text, then the tool's JSON input.
fn detail_styles(detail: &str) -> String {
    let json = if detail.starts_with('{') {
        0
    } else {
        detail.find("\n{").map_or(detail.len(), |i| i + 1)
    };
    let mut styles = highlight::code("text", &detail[..json]);
    styles.push_str(&highlight::code("json", &detail[json..]));
    styles
}

impl Inspector {
    pub fn set_status(&mut self, data: &InspectorStatusData) {
        let (had_perms, prev_budget) = {
            let s = self.state.borrow();
            (!s.pending_permissions.is_empty(), s.raw_budget_text.clone())
        };
        let has_perms = !data.pending_permissions.is_empty();

        self.state.borrow_mut().updating = true;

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
            sync_choice_items(
                &mut self.choice_agent,
                &self.state,
                |st| &mut st.agent_state,
                &agent_items,
                &data.plugin_agent,
            );
        }

        // Schema choices
        {
            sync_choice_items(
                &mut self.choice_schema,
                &self.state,
                |st| &mut st.schema_state,
                &data.schema_choices,
                &data.schema_slug,
            );
        }

        self.btn_system_prompt
            .set_label(if data.has_custom_system_prompt {
                "Context Viewer ●"
            } else {
                "Context Viewer"
            });

        if data.live_locked {
            self.choice_agent.deactivate();
        } else {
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
        let pid_mem = format!("PID: {pid_str}  ·  Memory: {mem_str}");
        self.lbl_pid_mem.set_label(&esc(&pid_mem));
        self.lbl_pid_mem.set_tooltip(&pid_mem);

        // Usage & Budget visual state + tooltip
        let cost_str = if data.total_cost_usd > 0.0 {
            format!("${:.4}", data.total_cost_usd)
        } else {
            "—".to_string()
        };
        let lim_tip = if data.rate_limits_summary.trim().is_empty() {
            "Limits: —".to_string()
        } else {
            format!("Limits: {}", data.rate_limits_summary.trim())
        };
        self.usage_visual.set_tooltip(&format!(
            "{}\nCost: {cost_str}\n{lim_tip}",
            data.context_tooltip
        ));

        if data.can_compact {
            self.btn_compact.set_label("Compact context");
            self.btn_compact.set_tooltip(
                "Have the agent replace the older part of the conversation with a summary",
            );
        } else {
            self.btn_compact.set_label("Continue in new chat…");
            self.btn_compact.set_tooltip(
                "Continue in a new chat that starts with the first request and the newest messages",
            );
        }
        if data.can_shorten {
            self.btn_compact.activate();
        } else {
            self.btn_compact.deactivate();
        }

        // Collapsible Usage & Budget details
        let tokens_txt = format!(
            "In: {}  ·  Out: {}",
            format_commas(data.input_tokens),
            format_commas(data.output_tokens)
        );
        self.lbl_tokens.set_label(&esc(&tokens_txt));
        self.lbl_tokens.set_tooltip(&tokens_txt);
        let cache_txt = format!(
            "Cache R: {}  ·  W: {}",
            format_commas(data.cache_read_tokens),
            format_commas(data.cache_write_tokens)
        );
        self.lbl_cache_tokens.set_label(&esc(&cache_txt));
        self.lbl_cache_tokens.set_tooltip(&cache_txt);
        let dur_txt = format!("Last turn: {}", format_duration_ms(data.last_duration_ms));
        self.lbl_cost_dur.set_label(&esc(&dur_txt));
        self.lbl_cost_dur.set_tooltip(&dur_txt);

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
            st.usage_visual = UsageVisualState {
                context_used: data.context_used,
                context_window: data.context_window,
                context_compact_at: data.context_compact_at,
                context_label: data.context_label.clone(),
                total_cost_usd: data.total_cost_usd,
                budget_max_cost: data.budget_max_cost,
                budget_warned: data.budget_warned,
                budget_exceeded: data.budget_exceeded,
                rate_limits_summary: data.rate_limits_summary.clone(),
                input_tokens: data.input_tokens,
                output_tokens: data.output_tokens,
                cache_read_tokens: data.cache_read_tokens,
                cache_write_tokens: data.cache_write_tokens,
            };
        }
        let (budget_txt, budget_color_key) = format_budget_status_line(data);
        self.lbl_budget.set_label(&esc(&budget_txt));
        self.lbl_budget.set_tooltip(&budget_txt);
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

        let idx = next_permission_selection(
            selected.as_ref(),
            was_empty,
            just_emptied,
            &data.pending_permissions,
        );
        let item = idx.map(|i| data.pending_permissions[i].clone());
        let rows = data.pending_permissions.iter();
        let rows: Vec<String> = rows.map(|p| esc(&permission_row(p))).collect();
        let id = |p: Option<&PendingPermissionItem>| p.map(|p| p.request_id.clone());
        let another = id(selected.as_ref()) != id(item.as_ref());
        refill(&mut self.list_perms, &rows, idx, another);
        let detail = match &item {
            Some(item) => permission_detail(item),
            None if n_perms > 0 => "Select a request to review and answer it.".to_string(),
            None => String::new(),
        };
        // Leave the text alone when unchanged, keeping the reader's scroll and selection.
        if self.perm_buf.text() != detail {
            self.perm_styles.set_text(&detail_styles(&detail));
            self.perm_buf.set_text(&detail);
        }
        if idx.is_some() {
            self.btn_perm_allow.activate();
            self.btn_perm_always.activate();
            self.btn_perm_deny.activate();
        } else {
            self.btn_perm_allow.deactivate();
            self.btn_perm_always.deactivate();
            self.btn_perm_deny.deactivate();
        }
        self.state.borrow_mut().selected_perm = item;

        // Turn Checkpoints dropdown (disabled when empty)
        {
            let mut st = self.state.borrow_mut();
            st.checkpoints = data.checkpoints.clone();
        }
        if !data.checkpoints.is_empty() {
            let prev_turn = self.state.borrow().selected_checkpoint_turn;
            let sel_turn = prev_turn
                .filter(|t| data.checkpoints.iter().any(|c| c.turn_index == *t))
                .unwrap_or_else(|| data.checkpoints.last().map(|c| c.turn_index).unwrap_or(0));
            let cp_items: Vec<(String, String)> = data
                .checkpoints
                .iter()
                .map(|cp| (cp.turn_index.to_string(), format_checkpoint_row(cp)))
                .collect();
            sync_choice_items(
                &mut self.choice_checkpoints,
                &self.state,
                |st| &mut st.checkpoint_state,
                &cp_items,
                &sel_turn.to_string(),
            );
            self.state.borrow_mut().selected_checkpoint_turn = Some(sel_turn);
            if !self.choice_checkpoints.active() {
                self.choice_checkpoints.activate();
            }
            if !self.btn_rewind_checkpoint.active() {
                self.btn_rewind_checkpoint.activate();
            }
        } else {
            let empty_items = [(String::new(), "No turn checkpoints".to_string())];
            sync_choice_items(
                &mut self.choice_checkpoints,
                &self.state,
                |st| &mut st.checkpoint_state,
                &empty_items,
                "",
            );
            self.state.borrow_mut().selected_checkpoint_turn = None;
            if self.choice_checkpoints.active() {
                self.choice_checkpoints.deactivate();
            }
            if self.btn_rewind_checkpoint.active() {
                self.btn_rewind_checkpoint.deactivate();
            }
        }

        // Section header badges
        {
            let mut st = self.state.borrow_mut();
            st.raw_budget_text = budget_txt.clone();
            st.section_badges
                .insert("session".into(), data.state_label.clone());
            let total_toks = data.input_tokens.saturating_add(data.output_tokens);
            let details_badge = if total_toks > 0 {
                format!("{} tok", format_commas(total_toks))
            } else {
                String::new()
            };
            st.section_badges
                .insert("usage_details".into(), details_badge);
            st.updating = false;
        }

        let layout_changed = had_perms != has_perms || prev_budget != budget_txt;
        if layout_changed {
            self.relayout();
        }
        self.usage_visual.redraw();
        self.usage_tokens_bar.redraw();
        self.tab_status.redraw();
        self.status_scroll.redraw();
    }
}
