//! Status tab: shows new `InspectorStatusData`.

use super::format::{
    esc, format_budget_status_line, format_checkpoint_row, format_commas,
    format_context_row_compact, format_context_summary, format_duration_ms,
    format_extensions_badge, format_rss_kb, next_permission_selection, permission_detail,
    permission_row,
};
use super::types::{BudgetInputValues, InspectorStatusData, PendingPermissionItem};
use super::widgets::{refill, sync_choice_items};
use super::Inspector;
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
        let (
            had_perms,
            had_checkpoints,
            prev_ctx_count,
            prev_plugins,
            prev_mcp,
            prev_budget,
            prev_rates,
            prev_ctx_sum,
        ) = {
            let s = self.state.borrow();
            (
                !s.pending_permissions.is_empty(),
                !s.checkpoints.is_empty(),
                s.context_entries.len(),
                s.raw_plugins_text.clone(),
                s.raw_mcp_text.clone(),
                s.raw_budget_text.clone(),
                s.raw_rate_limits_text.clone(),
                s.raw_context_summary_text.clone(),
            )
        };
        let has_perms = !data.pending_permissions.is_empty();
        let has_checkpoints = !data.checkpoints.is_empty();

        self.state.borrow_mut().updating = true;

        // Backend choices
        {
            sync_choice_items(
                &mut self.choice_backend,
                &self.state,
                |st| &mut st.backend_state,
                &data.backend_choices,
                &data.backend,
            );
        }

        // Model choices (avoid clobbering in-progress typing when focused)
        let model_focused = self.input_model.has_focus();
        if !model_focused {
            let need_rebuild = {
                let st = self.state.borrow();
                !st.model_choices_initialized || st.model_choices != data.model_choices
            };
            if need_rebuild {
                self.input_model.set_models(data.model_choices.clone());
                let mut st = self.state.borrow_mut();
                st.model_choices = data.model_choices.clone();
                st.model_choices_initialized = true;
            }
            let target_model = if data.model.trim().is_empty() {
                "Default"
            } else {
                data.model.trim()
            };
            if need_rebuild || self.input_model.value() != target_model {
                self.input_model.set_value(target_model);
            }
        }

        // Effort choices
        {
            if data.effort_choices.is_empty() {
                let fallback = [(String::new(), "Default".to_string())];
                sync_choice_items(
                    &mut self.choice_effort,
                    &self.state,
                    |st| &mut st.effort_state,
                    &fallback,
                    "",
                );
                if self.choice_effort.active() {
                    self.choice_effort.deactivate();
                }
            } else {
                sync_choice_items(
                    &mut self.choice_effort,
                    &self.state,
                    |st| &mut st.effort_state,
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
            sync_choice_items(
                &mut self.choice_mode,
                &self.state,
                |st| &mut st.mode_state,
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
                "Custom ● Edit…"
            } else {
                "View / Edit…"
            });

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
        let pid_mem = format!("PID: {pid_str}  ·  Memory: {mem_str}");
        self.lbl_pid_mem.set_label(&esc(&pid_mem));
        self.lbl_pid_mem.set_tooltip(&pid_mem);

        // Tokens, Cost & Rate Limits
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
        let cost_str = if data.total_cost_usd > 0.0 {
            format!("${:.4}", data.total_cost_usd)
        } else {
            "—".to_string()
        };
        let cost_dur = format!(
            "Cost: {cost_str}  ·  Last: {}",
            format_duration_ms(data.last_duration_ms)
        );
        self.lbl_cost_dur.set_label(&esc(&cost_dur));
        self.lbl_cost_dur.set_tooltip(&cost_dur);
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
        self.lbl_rate_limits.set_tooltip(&rl);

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

        // Plugins & MCP (wrapped with exact measured heights + full hover tooltips)
        let plugs = if data.plugins_summary.trim().is_empty() {
            "Plugins: None".to_string()
        } else {
            format!("Plugins: {}", data.plugins_summary.trim())
        };
        self.lbl_plugins.set_label(&esc(&plugs));
        self.lbl_plugins.set_tooltip(&plugs);
        let mcps = if data.mcp_summary.trim().is_empty() {
            "MCP: None".to_string()
        } else {
            format!("MCP: {}", data.mcp_summary.trim())
        };
        self.lbl_mcp.set_label(&esc(&mcps));
        self.lbl_mcp.set_tooltip(&mcps);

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

        // Turn Checkpoints
        {
            let mut st = self.state.borrow_mut();
            st.checkpoints = data.checkpoints.clone();
        }
        let rows = data.checkpoints.iter();
        let rows: Vec<String> = rows.map(|cp| esc(&format_checkpoint_row(cp))).collect();
        if !data.checkpoints.is_empty() {
            let prev_turn = self.state.borrow().selected_checkpoint_turn;
            let idx = prev_turn
                .and_then(|t| data.checkpoints.iter().position(|c| c.turn_index == t))
                .unwrap_or(data.checkpoints.len() - 1);
            let turn = Some(data.checkpoints[idx].turn_index);
            refill(
                &mut self.list_checkpoints,
                &rows,
                Some(idx),
                turn != prev_turn,
            );
            self.state.borrow_mut().selected_checkpoint_turn = turn;
            self.btn_rewind_checkpoint.activate();
        } else {
            self.list_checkpoints.clear();
            self.state.borrow_mut().selected_checkpoint_turn = None;
            self.btn_rewind_checkpoint.deactivate();
        }

        // Active Context & Rules (sorted active-first, simplified display)
        let mut sorted_ctx = data.context_entries.clone();
        sorted_ctx.sort_by(|a, b| {
            b.active_for_backend
                .cmp(&a.active_for_backend)
                .then_with(|| a.kind.as_str().cmp(b.kind.as_str()))
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
        });
        let ctx_summary = format_context_summary(&sorted_ctx);
        self.lbl_context_summary.set_label(&esc(&ctx_summary));
        self.lbl_context_summary.set_tooltip(&ctx_summary);

        let rows = sorted_ctx.iter();
        let rows: Vec<String> = rows
            .map(|entry| esc(&format_context_row_compact(entry)))
            .collect();
        if !sorted_ctx.is_empty() {
            let prev_path = self.state.borrow().selected_context_path.clone();
            let same = prev_path.and_then(|p| sorted_ctx.iter().position(|e| e.path == p));
            let idx = same.unwrap_or(0);
            refill(&mut self.list_context, &rows, Some(idx), same.is_none());
            self.state.borrow_mut().selected_context_path = Some(sorted_ctx[idx].path.clone());
            self.btn_ctx_reveal.activate();
        } else {
            self.list_context.clear();
            self.state.borrow_mut().selected_context_path = None;
            self.btn_ctx_reveal.deactivate();
        }

        let new_ctx_count = sorted_ctx.len();
        let active_ctx_count = sorted_ctx.iter().filter(|e| e.active_for_backend).count();
        {
            let mut st = self.state.borrow_mut();
            st.context_entries = sorted_ctx;
            st.raw_plugins_text = plugs.clone();
            st.raw_mcp_text = mcps.clone();
            st.raw_budget_text = budget_txt.clone();
            st.raw_rate_limits_text = rl.clone();
            st.raw_context_summary_text = ctx_summary.clone();

            // Section header badges (shown right-aligned, especially helpful when minimized).
            let backend_lbl = data
                .backend_choices
                .iter()
                .find(|(id, _)| id == &data.backend)
                .map(|(_, l)| l.as_str())
                .unwrap_or(data.backend.as_str());
            st.section_badges.insert(
                "controls".into(),
                if data.model.trim().is_empty() {
                    backend_lbl.to_string()
                } else {
                    format!("{backend_lbl} · {}", data.model.trim())
                },
            );
            st.section_badges
                .insert("session".into(), data.state_label.clone());
            st.section_badges.insert(
                "usage".into(),
                if data.total_cost_usd > 0.0 {
                    format!("${:.4}", data.total_cost_usd)
                } else if !data.context_label.is_empty() {
                    data.context_label.clone()
                } else {
                    String::new()
                },
            );
            st.section_badges.insert(
                "extensions".into(),
                format_extensions_badge(&data.plugins_summary, &data.mcp_summary),
            );
            st.section_badges.insert(
                "checkpoints".into(),
                if data.checkpoints.is_empty() {
                    "0".into()
                } else {
                    format!("{}", data.checkpoints.len())
                },
            );
            st.section_badges.insert(
                "context".into(),
                if new_ctx_count == 0 {
                    "0".into()
                } else {
                    format!("{active_ctx_count}/{new_ctx_count}")
                },
            );
            st.updating = false;
        }
        self.hdr_checkpoints.set_label("Turn Checkpoints");
        self.hdr_context.set_label("Active Context & Rules");

        let layout_changed = had_perms != has_perms
            || had_checkpoints != has_checkpoints
            || prev_ctx_count != new_ctx_count
            || prev_plugins != plugs
            || prev_mcp != mcps
            || prev_budget != budget_txt
            || prev_rates != rl
            || prev_ctx_sum != ctx_summary;

        if layout_changed {
            self.relayout();
        }
        self.tab_status.redraw();
        self.status_scroll.redraw();
    }
}
