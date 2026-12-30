//! Status tab: control callbacks, layout and syncing the composer dropdowns.

use super::dialogs::prompt_budget_dialog;
use super::types::{
    InspectorCommand, PERM_BEHAVIOR_ALLOW, PERM_BEHAVIOR_ALWAYS, PERM_BEHAVIOR_DENY,
};
use super::widgets::measure_wrapped_height;
use super::{
    gauges, Inspector, PendingPermissionItem, PermissionReview, SharedState, CONNECTION_CLOSED,
};
use crate::{paint, Theme};
use fltk::{button::Button, prelude::*};

/// FLTK indents a label by this much. Taking it back lines captions up with the bars and tiles.
const LABEL_INSET: i32 = 3;

macro_rules! show_if {
    ($shown:expr, $($widget:expr),+) => {
        if $shown {
            $($widget.show();)+
        } else {
            $($widget.hide();)+
        }
    };
}

impl PermissionReview {
    pub(crate) fn buttons(&mut self) -> [(&mut Button, &'static str); 3] {
        [
            (&mut self.deny, PERM_BEHAVIOR_DENY),
            (&mut self.always, PERM_BEHAVIOR_ALWAYS),
            (&mut self.allow, PERM_BEHAVIOR_ALLOW),
        ]
    }

    /// Only called on a new selection. The scope stays above the actions while the input scrolls.
    pub(crate) fn set_item(&mut self, item: Option<&PendingPermissionItem>) {
        let details = item.map_or("", |p| p.details.as_str());
        self.styles.set_text(item.map_or("", |p| p.styles.as_str()));
        self.detail.buffer().unwrap().set_text(details);
        self.detail.scroll(1, 0);
        let note = item.map_or_else(
            || "Select a request to review and answer it.".into(),
            PendingPermissionItem::scope_note,
        );
        self.scope.buffer().unwrap().set_text(&note);
        self.scope.scroll(1, 0);
        for (button, behavior) in self.buttons() {
            if item.is_some_and(|p| p.offers(behavior)) {
                button.activate();
                button.show();
            } else {
                button.deactivate();
                button.hide();
            }
        }
    }

    pub(crate) fn layout(&mut self, x: i32, y: i32, w: i32, detail_h: i32, scope_h: i32, row: i32) {
        self.detail.resize(x, y, w, detail_h);
        self.scope.resize(x, y + detail_h + 4, w, scope_h);
        let y = y + detail_h + scope_h + 8;
        // Keep targets fixed when a choice disappears. Give the longest label the most room.
        let deny = (w - 8) * 26 / 100;
        let always = (w - 8) * 32 / 100;
        self.deny.resize(x, y, deny, row);
        self.always.resize(x + deny + 4, y, always, row);
        let left = deny + always + 8;
        self.allow.resize(x + left, y, w - left, row);
    }
}

impl SharedState {
    fn permission_response(&self, behavior: &str) -> Option<InspectorCommand> {
        let p = self.selected_perm.as_ref()?;
        if self.updating || !p.offers(behavior) || !self.pending_permissions.contains(p) {
            return None;
        }
        Some(InspectorCommand::RespondPermission {
            tab_id: p.tab_id,
            subagent_id: p.subagent_id.clone(),
            request_id: p.request_id.clone(),
            behavior: behavior.into(),
        })
    }
}

impl Inspector {
    /// Ctrl+J explicitly opens a review, keeping keyboard focus off the grant buttons.
    pub fn focus_pending_permissions(&mut self) {
        self.status_scroll.scroll_to(0, 0);
        if self.list_perms.size() > 0 {
            if self.state.borrow().selected_perm.is_none() {
                self.list_perms.select(1);
                self.list_perms.do_callback();
            }
            self.list_perms.take_focus().ok();
        }
    }

    pub(super) fn wire_status_callbacks(&mut self) {
        // Collapsible section header toggles
        for (hdr, key) in [
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage, "usage_details"),
            (&mut self.hdr_checkpoints, "checkpoints"),
            (&mut self.hdr_connection, CONNECTION_CLOSED),
        ] {
            let cmd_cb = self.on_cmd.clone();
            hdr.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ToggleSection(key.to_string()));
                }
            });
        }

        // Session config controls (Agent, Team, Context Viewer)
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_agent.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.agent_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetAgent(val));
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.choice_team.set_callback(move |c| {
                let s = st.borrow();
                if s.updating {
                    return;
                }
                if let Some(val) = s.team_state.values.get(c.value() as usize).cloned() {
                    drop(s);
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SelectTeam(val));
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_manage_teams.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenTeams);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_view_context.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenSystemPrompt);
                }
            });
        }

        // Usage, Budget & Checkpoints callbacks
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.btn_budget.set_callback(move |_| {
                let (current, theme_opt) = {
                    let s = st.borrow();
                    (s.budget_current.clone(), s.theme.clone())
                };
                let Some(t) = theme_opt else {
                    return;
                };
                if let Some(vals) = prompt_budget_dialog(&current, &t) {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::SetBudget {
                            warn_cost_usd: vals.warn_cost_usd,
                            max_cost_usd: vals.max_cost_usd,
                            warn_tokens: vals.warn_tokens,
                            max_tokens: vals.max_tokens,
                        });
                    }
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_compact.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::Compact);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_continue.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ContinueInNewChat);
                }
            });
        }
        {
            let cmd_cb = self.on_cmd.clone();
            self.btn_clear_budget.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::ClearBudgetCap);
                }
            });
        }
        {
            let st = self.state.clone();
            let mut btn_rewind = self.btn_rewind_checkpoint.clone();
            self.choice_checkpoints.set_callback(move |c| {
                let mut s = st.borrow_mut();
                if s.updating {
                    return;
                }
                let turn = s
                    .checkpoint_state
                    .values
                    .get(c.value() as usize)
                    .and_then(|v| v.parse::<usize>().ok());
                s.selected_checkpoint_turn = turn;
                if turn.is_some() {
                    btn_rewind.activate();
                } else {
                    btn_rewind.deactivate();
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            self.btn_rewind_checkpoint.set_callback(move |_| {
                let turn = {
                    let s = st.borrow();
                    s.selected_checkpoint_turn
                        .or_else(|| s.checkpoints.last().map(|cp| cp.turn_index))
                };
                let Some(turn_index) = turn else {
                    return;
                };
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::RewindCheckpoint(turn_index));
                }
            });
        }

        // Pending permissions selection & buttons
        {
            let st = self.state.clone();
            let mut review = self.review.clone();
            // HoldBrowser cannot arrow onto a lone row after the previous one
            // disappeared. Wait for a deliberate keystroke to open that review.
            self.list_perms.handle(|br, ev| {
                use fltk::{
                    app,
                    enums::{Event, Key},
                };
                if ev == Event::KeyDown
                    && br.value() == 0
                    && br.size() > 0
                    && matches!(app::event_key(), Key::Up | Key::Down | Key::Enter)
                {
                    br.select(1);
                    br.do_callback();
                    return true;
                }
                false
            });
            self.list_perms.set_callback(move |br| {
                let mut s = st.borrow_mut();
                if s.updating {
                    return;
                }
                let item = s.pending_permissions.get((br.value() - 1) as usize);
                if s.selected_perm.as_ref() != item {
                    review.set_item(item);
                    s.selected_perm = item.cloned();
                }
            });
        }
        for (btn, behavior) in self.review.buttons() {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            btn.set_callback(move |_| {
                let response = st.borrow().permission_response(behavior);
                if let Some(command) = response {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(command);
                    }
                }
            });
        }
    }

    pub(super) fn layout_status_tab(
        &mut self,
        cx: i32,
        body_y: i32,
        cw: i32,
        body_h: i32,
        t_size: i32,
    ) {
        let prev_scroll = self.status_scroll.yposition();
        self.status_scroll.scroll_to(0, 0);
        // The cards are as wide as the tab buttons above them. The scrollbar lies in the margin.
        self.status_scroll
            .resize(cx, body_y, cw + self.margin_right(), body_h);
        let sw = cw;
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let info_font = (t_size - 2).max(10);
        let hdr_h = (line_h + 4).max(22);
        let card_pad = 8;
        let inner_w = (sw - card_pad * 2).max(40);
        let card_gap = 6;
        let mut sy = body_y;

        let (theme, has_perms, session_open, usage_open, checkpoints_open, connection_open) = {
            let s = self.state.borrow();
            (
                s.theme.clone().unwrap_or_else(Theme::current),
                !s.pending_permissions.is_empty(),
                s.is_open("session"),
                s.is_open("usage_details"),
                s.is_open("checkpoints"),
                s.is_open(CONNECTION_CLOSED),
            )
        };

        // 1. Urgent Pending Permissions — surfaced at the very top when active, hidden when empty.
        if has_perms {
            // Leave room for a horizontal list scrollbar even with only one long request.
            // Compress the scrollable areas first so Deny stays in view on short windows.
            let fixed = card_pad * 2 + hdr_h + row_h + 14;
            let free = body_h - fixed;
            let list_h = (line_h * 3 + 4)
                .min(free / 4)
                .max(line_h + paint::scrollbar_size(&theme) + 4);
            let scope_h = (line_h * 3 + 6)
                .min(free - list_h - line_h * 2 - 4)
                .max(line_h + 6);
            let detail_h = (free - list_h - scope_h).clamp(line_h * 2 + 4, line_h * 6 + 4);
            let perms_h = fixed + list_h + detail_h + scope_h;
            self.card_perms.resize(cx, sy, sw, perms_h);
            self.card_perms.show();
            self.hdr_perms
                .resize(cx + card_pad, sy + card_pad - 2, inner_w, hdr_h);
            self.hdr_perms.show();
            self.list_perms
                .resize(cx + card_pad, sy + card_pad + hdr_h + 2, inner_w, list_h);
            self.list_perms.show();
            let det_y = sy + card_pad + hdr_h + list_h + 6;
            self.review
                .layout(cx + card_pad, det_y, inner_w, detail_h, scope_h, row_h);
            self.review.detail.show();
            self.review.scope.show();
            sy += perms_h + card_gap;
        } else {
            self.card_perms.hide();
            self.hdr_perms.hide();
            self.list_perms.hide();
            self.review.detail.hide();
            self.review.scope.hide();
            for (button, _) in self.review.buttons() {
                button.hide();
            }
        }

        // Both cards have the same columns: captions, then values and controls.
        let ix = cx + card_pad;
        let caption_w = ["Session ID", "Memory", "Team"]
            .into_iter()
            .map(|text| paint::label_width(text, paint::control_size(&theme)))
            .max()
            .unwrap_or(0)
            .min(inner_w / 2);
        let value_x = ix + caption_w;
        let value_w = inner_w - caption_w;
        let half_w = (inner_w - 4) / 2;
        let gap = 6;

        // 2. The Session card: the same for every agent.
        self.show_session(session_open, usage_open, checkpoints_open);
        self.hdr_session
            .resize(ix, sy + card_pad - 2, inner_w, hdr_h);
        let mut ry = sy + card_pad + hdr_h - 4;
        if session_open {
            ry += gap;
            for (caption, value) in [
                (&mut self.lbl_state, &mut self.val_state),
                (&mut self.lbl_memory, &mut self.val_memory),
            ] {
                caption.resize(ix - LABEL_INSET, ry, caption_w, line_h);
                value.resize(value_x, ry, value_w, line_h);
                ry += line_h;
            }
            ry += 4;

            self.lbl_agent
                .resize(ix - LABEL_INSET, ry, caption_w, row_h);
            self.choice_agent.resize(value_x, ry, value_w, row_h);
            ry += row_h + 4;
            let manage_w = (t_size * 7 / 2 + 8).min(value_w / 2);
            self.lbl_team.resize(ix - LABEL_INSET, ry, caption_w, row_h);
            self.choice_team
                .resize(value_x, ry, value_w - manage_w - 4, row_h);
            self.btn_manage_teams
                .resize(ix + inner_w - manage_w, ry, manage_w, row_h);
            ry += row_h + 4;
            self.btn_view_context.resize(ix, ry, inner_w, row_h);
            ry += row_h + gap;

            // Usage and Checkpoints: a heading, two tiles, and controls that fold away.
            let tiles_h = gauges::tiles_height(&theme);
            self.sep_usage.resize(ix, ry, inner_w, 1);
            ry += gap;
            self.hdr_usage.resize(ix, ry, inner_w, hdr_h);
            ry += hdr_h + 4;
            self.usage_tiles.resize(ix, ry, inner_w, tiles_h);
            ry += tiles_h + gap;
            if usage_open {
                let tokens_h = gauges::tokens_height(&theme);
                self.usage_tokens.resize(ix, ry + 2, inner_w, tokens_h);
                ry += tokens_h + 6;
                let budget = self.state.borrow().raw_budget_text.clone();
                let budget_h = measure_wrapped_height(&budget, inner_w, info_font, line_h, 4);
                self.lbl_budget
                    .resize(ix - LABEL_INSET, ry, inner_w + LABEL_INSET, budget_h);
                ry += budget_h + 4;
                self.btn_budget.resize(ix, ry, half_w, row_h);
                self.btn_clear_budget
                    .resize(ix + half_w + 4, ry, inner_w - half_w - 4, row_h);
                ry += row_h + gap;
            }

            self.sep_checkpoints.resize(ix, ry, inner_w, 1);
            ry += gap;
            self.hdr_checkpoints.resize(ix, ry, inner_w, hdr_h);
            ry += hdr_h + 4;
            self.checkpoint_tiles.resize(ix, ry, inner_w, tiles_h);
            ry += tiles_h;
            if checkpoints_open {
                ry += gap;
                let rewind_w = (t_size * 5 + 8).min(inner_w / 2);
                self.choice_checkpoints
                    .resize(ix, ry, inner_w - rewind_w - 4, row_h);
                self.btn_rewind_checkpoint
                    .resize(ix + inner_w - rewind_w, ry, rewind_w, row_h);
                ry += row_h;
            }
        }
        let card_h = ry + card_pad - sy;
        self.card_session.resize(cx, sy, sw, card_h);
        sy += card_h + card_gap;

        // 3. The connection's card: whatever depends on the agent that answers.
        self.show_connection(connection_open);
        self.hdr_connection
            .resize(ix, sy + card_pad - 2, inner_w, hdr_h);
        let mut ry = sy + card_pad + hdr_h - 4;
        if connection_open {
            ry += gap;
            for (caption, value) in [
                (&mut self.lbl_session_id, &mut self.val_session_id),
                (&mut self.lbl_process, &mut self.val_process),
                (&mut self.lbl_mcp, &mut self.val_mcp),
            ] {
                caption.resize(ix - LABEL_INSET, ry, caption_w, line_h);
                value.resize(value_x, ry, value_w, line_h);
                ry += line_h;
            }
            ry += 4;
            let count = self.state.borrow().figures.meters.len();
            let meters_h = gauges::meters_height(count.max(1), &theme);
            self.connection_meters.resize(ix, ry, inner_w, meters_h);
            ry += meters_h + 8;
            let compact_w = inner_w * 3 / 8;
            self.btn_compact.resize(ix, ry, compact_w, row_h);
            self.btn_continue
                .resize(ix + compact_w + 4, ry, inner_w - compact_w - 4, row_h);
            ry += row_h;
        }
        let card_h = ry + card_pad - sy;
        self.card_connection.resize(cx, sy, sw, card_h);
        sy += card_h + card_gap;

        // Small bottom spacer so the last card isn't flush with the viewport edge.
        self.status_bottom_spacer.resize(cx, sy, 4, 6);
        let content_h = (sy + 6) - body_y;
        let max_scroll = (content_h - body_h).max(0);
        self.status_scroll
            .scroll_to(0, prev_scroll.clamp(0, max_scroll));
    }

    fn show_session(&mut self, open: bool, usage: bool, checkpoints: bool) {
        show_if!(
            open,
            self.lbl_state,
            self.val_state,
            self.lbl_memory,
            self.val_memory,
            self.lbl_agent,
            self.choice_agent,
            self.lbl_team,
            self.choice_team,
            self.btn_manage_teams,
            self.btn_view_context,
            self.sep_usage,
            self.hdr_usage,
            self.usage_tiles,
            self.sep_checkpoints,
            self.hdr_checkpoints,
            self.checkpoint_tiles
        );
        show_if!(
            open && usage,
            self.usage_tokens,
            self.lbl_budget,
            self.btn_budget,
            self.btn_clear_budget
        );
        show_if!(
            open && checkpoints,
            self.choice_checkpoints,
            self.btn_rewind_checkpoint
        );
    }

    fn show_connection(&mut self, open: bool) {
        show_if!(
            open,
            self.lbl_session_id,
            self.val_session_id,
            self.lbl_process,
            self.lbl_mcp,
            self.val_process,
            self.val_mcp,
            self.connection_meters,
            self.btn_compact,
            self.btn_continue
        );
    }

    /// Synchronize only the dropdown selections and lock states (e.g. when composer options change).
    pub fn sync_controls_only(&mut self, agent: &str, team_slug: &str, live_locked: bool) {
        self.state.borrow_mut().updating = true;

        {
            let st = self.state.borrow();
            if let Some(i) = st.agent_state.values.iter().position(|v| v == agent) {
                self.choice_agent.set_value(i as i32);
            }
            if let Some(i) = st.team_state.values.iter().position(|v| v == team_slug) {
                self.choice_team.set_value(i as i32);
            }
        }

        if live_locked {
            self.choice_agent.deactivate();
        } else {
            self.choice_agent.activate();
        }

        self.state.borrow_mut().updating = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_response_requires_a_current_review_and_supported_action() {
        let item = PendingPermissionItem {
            tab_id: 7,
            subagent_id: Some("sub-2".into()),
            request_id: "req-1".into(),
            options: vec!["allow".into()],
            ..Default::default()
        };
        let mut state = SharedState {
            pending_permissions: vec![item.clone()],
            ..Default::default()
        };
        assert_eq!(state.permission_response("deny"), None);
        state.selected_perm = Some(item);
        assert_eq!(state.permission_response("always"), None);
        for behavior in ["deny", "allow"] {
            assert_eq!(
                state.permission_response(behavior),
                Some(InspectorCommand::RespondPermission {
                    tab_id: 7,
                    subagent_id: Some("sub-2".into()),
                    request_id: "req-1".into(),
                    behavior: behavior.into(),
                })
            );
        }
        state.updating = true;
        assert_eq!(state.permission_response("allow"), None);
        state.updating = false;
        state.pending_permissions[0].subagent_id = None;
        assert_eq!(state.permission_response("allow"), None);
        state.pending_permissions.clear();
        assert_eq!(state.permission_response("deny"), None);
    }
}
