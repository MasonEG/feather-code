//! Status tab: shows new `InspectorStatusData`.

use super::format::{
    esc, format_budget_status_line, format_checkpoint_row, format_duration_ms, format_rss_kb,
    next_permission_selection, permission_detail, permission_row,
};
use super::types::{BudgetInputValues, InspectorStatusData, PendingPermissionItem};
use super::widgets::{refill, sync_choice_items};
use super::{gauges, Figures, Inspector, CONNECTION_CLOSED};
use crate::{highlight, session::short_tokens};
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

fn figures(data: &InspectorStatusData) -> Figures {
    let share = |used: f64, cap: Option<f64>| cap.filter(|c| *c > 0.0).map(|c| used / c);
    // Whichever cap is close colours its own tile.
    let color = |over: Option<f64>, warned: bool| match over {
        Some(f) if f >= 1.0 => "bad",
        _ if warned => "exec",
        _ => "text",
    };
    let billed = data
        .billed_tokens
        .max(data.input_tokens.saturating_add(data.output_tokens));
    let cost_share = share(data.total_cost_usd, data.budget_max_cost);
    let token_share = share(billed as f64, data.budget_max_tokens.map(|n| n as f64));
    let cost_warned = data
        .budget_warn_cost
        .is_some_and(|w| data.total_cost_usd >= w);
    let tokens_warned = data.budget_warn_tokens.is_some_and(|w| billed >= w);
    let tile = |caption, value, color, filled| gauges::Tile {
        caption,
        value,
        color,
        filled,
    };
    let cost = if data.total_cost_usd > 0.0 {
        format!("${:.4}", data.total_cost_usd)
    } else {
        "—".into()
    };
    let latest =
        data.checkpoints
            .last()
            .map_or("—".to_string(), |c| match c.timestamp_label.trim() {
                "" => format!("Turn {}", c.turn_index),
                age => format!("Turn {} · {age}", c.turn_index),
            });
    let of_window =
        |n: u64| (data.context_window > 0).then(|| n as f64 / data.context_window as f64);
    let mut meters = vec![gauges::Meter {
        caption: "Context".into(),
        value: match data.context_label.as_str() {
            "" => "Not reported".into(),
            label => label.into(),
        },
        filled: of_window(data.context_used),
        mark: of_window(data.context_compact_at).filter(|m| *m > 0.0),
    }];
    meters.extend(gauges::limit_meters(&data.rate_limits_summary));
    Figures {
        usage: vec![
            tile("Cost", cost, color(cost_share, cost_warned), cost_share),
            tile(
                "Tokens",
                short_tokens(billed),
                color(token_share, tokens_warned),
                token_share,
            ),
        ],
        tokens: gauges::Tokens {
            input: data.input_tokens,
            output: data.output_tokens,
            cache_read: data.cache_read_tokens,
            cache_write: data.cache_write_tokens,
        },
        last_turn: format_duration_ms(data.last_duration_ms),
        checkpoints: vec![
            tile("Saved", data.checkpoints.len().to_string(), "text", None),
            tile("Latest", latest, "text", None),
        ],
        meters,
    }
}

impl Inspector {
    pub fn set_status(&mut self, data: &InspectorStatusData) {
        let (had_perms, prev_budget, prev_meters) = {
            let s = self.state.borrow();
            (
                !s.pending_permissions.is_empty(),
                s.raw_budget_text.clone(),
                s.figures.meters.len(),
            )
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

        // Team choices
        {
            sync_choice_items(
                &mut self.choice_team,
                &self.state,
                |st| &mut st.team_state,
                &data.team_choices,
                &data.team_slug,
            );
        }

        self.btn_view_context
            .set_tooltip(if data.has_custom_system_prompt {
                "Show the system prompt, rules and everything else the model gets. This chat has a custom system prompt."
            } else {
                "Show the system prompt, rules and everything else the model gets"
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
        self.val_state
            .set_label(&esc(&format!("{state_glyph} {state_txt}")));
        if let Some(theme) = self.state.borrow().theme.clone() {
            let color_key = match state_txt {
                "Running" | "Waiting" => "good",
                "Not connected" | "Exited" => "bad",
                "Loading history" => "accent",
                _ => "text",
            };
            self.val_state.set_label_color(theme.color(color_key));
        }

        self.val_memory.set_label(&format_rss_kb(data.rss_kb));

        // The connection's card. Its rows and buttons stay the same; what an agent lacks says so.
        self.hdr_connection.set_label(&esc(&data.connection_label));
        let sid = match data.native_session_id.trim() {
            "" => "—",
            id => id,
        };
        self.val_session_id.set_label(&esc(sid));
        self.val_session_id.set_tooltip(sid);
        let pid = data.pid.map_or("—".to_string(), |p| format!("PID {p}"));
        self.val_process.set_label(&pid);
        self.val_mcp.set_label(&esc(&data.mcp_status.summary));
        if let Some(t) = self.state.borrow().theme.as_ref() {
            self.val_mcp
                .set_label_color(t.color(if data.mcp_status.failed {
                    "bad"
                } else {
                    "text"
                }));
        }
        self.val_mcp.set_tooltip(&data.mcp_status.details);
        self.connection_meters.set_tooltip(&data.context_tooltip);
        self.btn_compact.set_tooltip(if data.can_compact {
            "Have the agent replace the older part of the conversation with a summary"
        } else {
            "This agent cannot be asked to compact its context from here"
        });
        if data.can_compact && data.can_shorten {
            self.btn_compact.activate();
        } else {
            self.btn_compact.deactivate();
        }
        if data.can_shorten {
            self.btn_continue.activate();
        } else {
            self.btn_continue.deactivate();
        }

        // Cost & Token Guardrails
        {
            let mut st = self.state.borrow_mut();
            st.budget_current = BudgetInputValues {
                warn_cost_usd: data.budget_warn_cost,
                max_cost_usd: data.budget_max_cost,
                warn_tokens: data.budget_warn_tokens,
                max_tokens: data.budget_max_tokens,
            };
            st.figures = figures(data);
        }
        self.usage_tiles
            .set_tooltip(if data.budget_unpriced.is_empty() {
                "What this chat and its subagents have used"
            } else {
                "What this chat and its subagents have used. Not every agent here reports its cost."
            });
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
            for key in ["usage_details", "checkpoints"] {
                st.section_badges.insert(key.into(), "Details".into());
            }
            st.section_badges
                .insert(CONNECTION_CLOSED.into(), data.context_label.clone());
            st.updating = false;
        }

        let layout_changed = had_perms != has_perms
            || prev_budget != budget_txt
            || prev_meters != self.state.borrow().figures.meters.len();
        if layout_changed {
            self.relayout();
        }
        self.tab_status.redraw();
        self.status_scroll.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_keeps_its_shape_whatever_the_agent_reports() {
        let silent = figures(&InspectorStatusData::default());
        let full = figures(&InspectorStatusData {
            context_label: "42% full".into(),
            context_used: 42,
            context_window: 100,
            context_compact_at: 80,
            rate_limits_summary: "five_hour: 12%".into(),
            total_cost_usd: 3.0,
            budget_max_cost: Some(2.0),
            ..Default::default()
        });
        assert_eq!(silent.meters.len(), full.meters.len());
        assert_eq!(silent.usage.len(), full.usage.len());
        assert_eq!(silent.meters[0].value, "Not reported");
        assert_eq!(silent.meters[0].filled, None);
        assert_eq!(full.meters[0].filled, Some(0.42));
        assert_eq!(full.meters[0].mark, Some(0.8));
        assert_eq!(full.usage[0].color, "bad");
        assert_eq!(full.usage[1].color, "text");
    }
}
