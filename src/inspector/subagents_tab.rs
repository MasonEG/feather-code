//! Subagents tab: callbacks, layout and the selected subagent's details.

use super::drafts::apply_input_draft;
use super::format::{esc, format_duration_ms, format_subagent_badges};
use super::subagents_chat::post;
use super::subagents_feed::{detail, detail_key, Feed};
use super::types::{InspectorCommand, SubagentListItem, SubagentsViewData};
use super::Inspector;
use crate::{empty_state::Content, icons};
use fltk::prelude::*;
use fltk::{
    app,
    button::Button,
    enums::{Event, Key},
    frame::Frame,
    input::Input,
};

impl Inspector {
    pub(super) fn wire_subagent_callbacks(&mut self) {
        self.wire_chat_callbacks();
        {
            let cmd_cb = self.on_cmd.clone();
            self.sub_empty.secondary.set_callback(move |_| {
                if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                    (cb)(InspectorCommand::OpenSchemas);
                }
            });
        }
        // 5. Subagents tab callbacks
        {
            let st = self.state.clone();
            self.btn_sub_run_log.set_callback(move |_| {
                let path = st.borrow().run_log.clone();
                if let Some(Err(e)) = path.map(|p| crate::sys::reveal(&p)) {
                    crate::prompt::alert(&e);
                }
            });
        }
        {
            let st = self.state.clone();
            let mut lbl_meta = self.lbl_sub_meta.clone();
            let mut feed = self.sub_feed.clone();
            let mut inp_msg = self.input_sub_msg.clone();
            let mut b_msg = self.btn_sub_msg.clone();
            let mut b_stop = self.btn_sub_stop.clone();
            let mut b_copy = self.btn_sub_copy.clone();
            let mut b_open = self.btn_sub_open.clone();
            let cmd_cb = self.on_cmd.clone();
            self.list_subagents.set_callback(move |br| {
                let line = br.value();
                // Picking a worker leaves the group chat. The next refresh shows its output.
                if st.borrow().chat.showing {
                    let mut s = st.borrow_mut();
                    let picked = s.subagents.get((line - 1).max(0) as usize).cloned();
                    if let Some(item) = picked.filter(|_| line > 0) {
                        s.selected_subagent_key = Some((item.is_native, item.id));
                        s.chat.close();
                        drop(s);
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::RefreshSubagents);
                        }
                    }
                    return;
                }
                let current = inp_msg.value();
                let mut s = st.borrow_mut();
                if line > 0 {
                    if let Some(item) = s.subagents.get((line - 1) as usize).cloned() {
                        s.selected_subagent_key = Some((item.is_native, item.id.clone()));
                        let key = (s.subagent_context.clone(), item.is_native, item.id.clone());
                        let draft = s.subagent_drafts.switch(Some(key), &current);
                        drop(s);
                        apply_input_draft(&mut inp_msg, draft);
                        update_subagent_widgets(
                            Some(&item),
                            true,
                            &mut lbl_meta,
                            &mut feed,
                            &mut inp_msg,
                            &mut b_msg,
                            &mut b_stop,
                            &mut b_copy,
                            &mut b_open,
                        );
                        return;
                    }
                }
                s.selected_subagent_key = None;
                let draft = s.subagent_drafts.switch(None, &current);
                drop(s);
                apply_input_draft(&mut inp_msg, draft);
                update_subagent_widgets(
                    None,
                    false,
                    &mut lbl_meta,
                    &mut feed,
                    &mut inp_msg,
                    &mut b_msg,
                    &mut b_stop,
                    &mut b_copy,
                    &mut b_open,
                );
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            let mut inp = self.input_sub_msg.clone();
            self.input_sub_msg.handle(move |w, ev| {
                if matches!(ev, Event::Focus | Event::Unfocus) {
                    w.redraw();
                }
                if ev == Event::KeyDown && matches!(app::event_key(), Key::Enter | Key::KPEnter) {
                    let text = w.value().trim().to_string();
                    if text.is_empty() {
                        return true;
                    }
                    if st.borrow().chat.showing {
                        post(&st, &cmd_cb, w);
                        return true;
                    }
                    let line = list.value();
                    if line <= 0 {
                        return true;
                    }
                    let item = st.borrow().subagents.get((line - 1) as usize).cloned();
                    if let Some(it) = item.filter(|i| !i.is_native) {
                        w.set_value("");
                        if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                            (cb)(InspectorCommand::MessageSubagent {
                                id: it.id,
                                is_native: it.is_native,
                                text,
                            });
                        }
                    }
                    return true;
                }
                false
            });
            let st2 = self.state.clone();
            let cmd_cb2 = self.on_cmd.clone();
            let list2 = self.list_subagents.clone();
            let st3 = self.state.clone();
            let cmd_cb3 = self.on_cmd.clone();
            self.btn_sub_msg.set_callback(move |_| {
                if st3.borrow().chat.showing {
                    post(&st3, &cmd_cb3, &inp);
                    return;
                }
                let line = list2.value();
                if line <= 0 {
                    return;
                }
                let item = st2.borrow().subagents.get((line - 1) as usize).cloned();
                let Some(it) = item.filter(|i| !i.is_native) else {
                    return;
                };
                let inline_text = inp.value().trim().to_string();
                let text = if !inline_text.is_empty() {
                    inp.set_value("");
                    inline_text
                } else {
                    let Some(entered) = crate::prompt::input("Message subagent", "") else {
                        return;
                    };
                    let t = entered.trim().to_string();
                    if t.is_empty() {
                        return;
                    }
                    t
                };
                if let Ok(mut cb) = cmd_cb2.try_borrow_mut() {
                    (cb)(InspectorCommand::MessageSubagent {
                        id: it.id,
                        is_native: it.is_native,
                        text,
                    });
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_stop.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize).cloned() {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::StopSubagent {
                            id: it.id,
                            is_native: it.is_native,
                        });
                    }
                }
            });
        }
        {
            let st = self.state.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_copy.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize) {
                    let text = if !it.output.is_empty() {
                        &it.output
                    } else {
                        &it.transcript
                    };
                    app::copy(text);
                }
            });
        }
        {
            let st = self.state.clone();
            let cmd_cb = self.on_cmd.clone();
            let list = self.list_subagents.clone();
            self.btn_sub_open.set_callback(move |_| {
                let line = list.value();
                if line <= 0 {
                    return;
                }
                if let Some(it) = st.borrow().subagents.get((line - 1) as usize).cloned() {
                    if let Ok(mut cb) = cmd_cb.try_borrow_mut() {
                        (cb)(InspectorCommand::OpenSubagentTab {
                            id: it.id,
                            is_native: it.is_native,
                        });
                    }
                }
            });
        }
    }

    pub(super) fn layout_subagents_tab(
        &mut self,
        cx: i32,
        body_y: i32,
        cw: i32,
        body_h: i32,
        t_size: i32,
    ) {
        self.subagents_group.resize(cx, body_y, cw, body_h);
        let row_h = (t_size + 11).max(24);
        let line_h = (t_size + 5).max(17);
        let info_font = (t_size - 2).max(10);
        let pad = 6;
        let inner_w = (cw - pad * 2).max(40);
        let mut sy = body_y;

        let slots_txt = self.lbl_sub_slots.label();
        let slots_h =
            super::widgets::measure_wrapped_height(&slots_txt, inner_w, info_font, line_h, 3);
        let usage_h = line_h + slots_h + pad * 2 + 4;
        self.card_sub_usage.resize(cx, sy, cw, usage_h);
        let log_w = crate::paint::measure_text(
            &self.btn_sub_run_log.label(),
            fltk::enums::Font::Helvetica,
            (t_size - 1).max(11),
        ) + 14;
        let log_w = log_w.min(inner_w / 2);
        self.lbl_sub_usage
            .resize(cx + pad, sy + pad - 1, inner_w - log_w - 4, line_h);
        self.btn_sub_run_log
            .resize(cx + pad + inner_w - log_w, sy + pad - 2, log_w, line_h + 2);
        self.lbl_sub_slots
            .resize(cx + pad, sy + pad + line_h + 1, inner_w, slots_h);
        sy += usage_h + 6;

        let list_h = ((body_h - usage_h - row_h * 2 - line_h - 32) * 35 / 100).clamp(70, 170);
        let list_y = sy;
        self.list_subagents.resize(cx, sy, cw, list_h);
        sy += list_h + 4;

        let chat = self.state.borrow().chat.shape();
        let meta_h = if chat.available { row_h - 2 } else { line_h };
        let mut meta_w = cw;
        if chat.available {
            self.btn_sub_chat.set_label(if chat.showing {
                "Show output"
            } else {
                "Group chat"
            });
            let chat_w = (crate::paint::measure_text(
                &self.btn_sub_chat.label(),
                fltk::enums::Font::Helvetica,
                (t_size - 1).max(11),
            ) + 14)
                .min(cw / 2);
            meta_w = cw - chat_w - 4;
            self.btn_sub_chat
                .resize(cx + cw - chat_w, sy, chat_w, meta_h);
            self.btn_sub_chat.show();
        } else {
            self.btn_sub_chat.hide();
        }
        self.lbl_sub_meta.resize(cx, sy, meta_w, meta_h);
        self.choice_sub_chat.resize(cx, sy, meta_w, meta_h);
        if chat.choose {
            self.choice_sub_chat.show();
            self.lbl_sub_meta.hide();
        } else {
            self.choice_sub_chat.hide();
            self.lbl_sub_meta.show();
        }
        sy += meta_h + 4;

        // The chat has no Stop, Copy and Open row.
        for b in [
            &mut self.btn_sub_stop,
            &mut self.btn_sub_copy,
            &mut self.btn_sub_open,
        ] {
            if chat.showing {
                b.hide();
            } else {
                b.show();
            }
        }
        let bottom_rows = if chat.showing { 1 } else { 2 };
        let bottom_controls_h = row_h * bottom_rows + 10;
        let disp_h = (body_y + body_h - sy - bottom_controls_h).max(50);
        self.sub_feed.display.resize(cx, sy, cw, disp_h);
        sy += disp_h + 6;

        let msg_btn_w = (t_size * 5 + 8).min(cw / 3).max(62);
        self.input_sub_msg
            .resize(cx, sy, (cw - msg_btn_w - 4).max(50), row_h);
        self.btn_sub_msg
            .resize(cx + cw - msg_btn_w, sy, msg_btn_w, row_h);
        sy += row_h + 4;

        let btn_font = (t_size - 1).max(11);
        let w_stop = crate::paint::measure_text(
            &self.btn_sub_stop.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 14;
        let w_copy = crate::paint::measure_text(
            &self.btn_sub_copy.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 14;
        let w_open = crate::paint::measure_text(
            &self.btn_sub_open.label(),
            fltk::enums::Font::Helvetica,
            btn_font,
        ) + 14;
        let total = (w_stop + w_copy + w_open).max(1);
        let avail = (cw - 8).max(90);
        let b0_w = (avail * w_stop / total).max(36);
        let b1_w = (avail * w_copy / total).max(36);
        let b2_w = (avail - b0_w - b1_w).max(36);
        self.btn_sub_stop.resize(cx, sy, b0_w, row_h);
        self.btn_sub_copy.resize(cx + b0_w + 4, sy, b1_w, row_h);
        self.btn_sub_open
            .resize(cx + b0_w + b1_w + 8, sy, b2_w, row_h);

        // A group chat can be read and written to before anyone else is there.
        let empty = !chat.available && self.state.borrow().subagents.is_empty();
        let mut always = [
            self.list_subagents.as_base_widget(),
            self.sub_feed.display.as_base_widget(),
            self.input_sub_msg.as_base_widget(),
            self.btn_sub_msg.as_base_widget(),
        ];
        if empty {
            for w in &mut always {
                w.hide();
            }
            self.lbl_sub_meta.hide();
            self.btn_sub_stop.hide();
            self.btn_sub_copy.hide();
            self.btn_sub_open.hide();
            self.sub_empty.set(Content {
                icon: icons::TASKS,
                title: "No subagents yet",
                body: "When the agent hands work to a subagent, you can follow it, message it and stop it here.".into(),
                primary: "",
                secondary: "Multi-agent schemas…",
            });
            self.sub_empty
                .place(cx, list_y, cw, body_y + body_h - list_y);
        } else {
            for w in &mut always {
                w.show();
            }
            self.sub_empty.hide();
        }
    }

    pub fn set_subagents(&mut self, data: &SubagentsViewData) {
        let usage = if data.usage_summary.trim().is_empty() {
            "Cap: — · Session: —".to_string()
        } else {
            data.usage_summary.trim().to_string()
        };
        self.lbl_sub_usage.set_label(&esc(&usage));
        self.state.borrow_mut().run_log = data.run_log.clone();
        if data.run_log.is_some() {
            self.btn_sub_run_log.show();
        } else {
            self.btn_sub_run_log.hide();
        }

        let slots_txt = if data.slot_usage.is_empty() {
            "No worker slots".to_string()
        } else {
            data.slot_usage
                .iter()
                .map(|(name, active, limit)| format!("{name}: {active}/{limit}"))
                .collect::<Vec<_>>()
                .join("  ·  ")
        };
        self.lbl_sub_slots.set_label(&esc(&slots_txt));

        let running_count = data.items.iter().filter(|i| i.status == "running").count();
        self.tab_subagents.set_label(&if running_count == 0 {
            "Subagents".to_string()
        } else {
            format!("Subagents ({running_count})")
        });

        let (old_shape, was_chat) = {
            let mut st = self.state.borrow_mut();
            let old = (st.chat.shape(), st.chat.showing);
            st.chat.update(data);
            old
        };
        let (shape, showing_chat) = {
            let st = self.state.borrow();
            (st.chat.shape(), st.chat.showing)
        };
        if shape != old_shape {
            // Before any text goes in, so that scrolling uses the new size.
            self.relayout();
        }

        let prev_key = self.state.borrow().selected_subagent_key.clone();
        let mut rows = Vec::with_capacity(data.items.len());
        for item in &data.items {
            let glyph = match item.status.as_str() {
                _ if item.needs_approval => "⚑",
                "running" => "●",
                "failed" => "✕",
                "stopped" => "■",
                _ => "✓",
            };
            let scope = if item.is_native {
                "Task"
            } else {
                item.slot_id.as_str()
            };
            let wt = if item.worktree_path.is_some() {
                " [wt]"
            } else {
                ""
            };
            rows.push(esc(&format!(
                "{glyph} [{scope}] {} · {} · {}t{wt}{}",
                item.label,
                if item.needs_approval {
                    "needs your approval"
                } else {
                    &item.status
                },
                item.tool_count,
                format_subagent_badges(item)
            )));
        }

        let (selected_idx, switched) = if data.items.is_empty() {
            (None, prev_key.is_some())
        } else if let Some((was_native, ref old_id)) = prev_key {
            if let Some(pos) = data
                .items
                .iter()
                .position(|i| i.is_native == was_native && &i.id == old_id)
            {
                (
                    Some(pos),
                    self.state.borrow().subagent_context != data.context,
                )
            } else {
                (Some(0), true)
            }
        } else {
            (Some(0), true)
        };

        let current = self.input_sub_msg.value();
        let first_or_last = self.state.borrow().subagents.is_empty() != data.items.is_empty();
        let draft = {
            let mut st = self.state.borrow_mut();
            st.subagents = data.items.clone();
            st.selected_subagent_key =
                selected_idx.map(|i| (data.items[i].is_native, data.items[i].id.clone()));
            st.subagent_context = data.context.clone();
            let key = st.chat.draft_key(&data.context).or_else(|| {
                st.selected_subagent_key
                    .clone()
                    .map(|(native, id)| (data.context.clone(), native, id))
            });
            st.subagent_drafts.switch(key, &current)
        };
        apply_input_draft(&mut self.input_sub_msg, draft);
        if first_or_last {
            self.relayout();
        }

        super::widgets::refill(&mut self.list_subagents, &rows, selected_idx, switched);
        if !showing_chat {
            self.restore_message_controls();
        }
        if showing_chat {
            self.render_chat();
        } else if let Some(idx) = selected_idx {
            let item = &data.items[idx];
            update_subagent_widgets(
                Some(item),
                switched || was_chat,
                &mut self.lbl_sub_meta,
                &mut self.sub_feed,
                &mut self.input_sub_msg,
                &mut self.btn_sub_msg,
                &mut self.btn_sub_stop,
                &mut self.btn_sub_copy,
                &mut self.btn_sub_open,
            );
        } else {
            update_subagent_widgets(
                None,
                false,
                &mut self.lbl_sub_meta,
                &mut self.sub_feed,
                &mut self.input_sub_msg,
                &mut self.btn_sub_msg,
                &mut self.btn_sub_stop,
                &mut self.btn_sub_copy,
                &mut self.btn_sub_open,
            );
        }

        self.tab_subagents.redraw();
        self.subagents_group.redraw();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn update_subagent_widgets(
    item: Option<&SubagentListItem>,
    jump_to_end: bool,
    lbl_meta: &mut Frame,
    feed: &mut Feed,
    inp_msg: &mut Input,
    btn_msg: &mut Button,
    btn_stop: &mut Button,
    btn_copy: &mut Button,
    btn_open: &mut Button,
) {
    if let Some(it) = item {
        let dur = format_duration_ms(it.duration_ms);
        let mut parts = Vec::new();
        if !it.backend.is_empty() {
            parts.push(it.backend.as_str());
        }
        if !it.model.is_empty() {
            parts.push(it.model.as_str());
        }
        parts.push(&dur);
        let meta = if let Some(wt) = &it.worktree_path {
            format!("{} · wt: {wt}", parts.join(" · "))
        } else {
            parts.join(" · ")
        };
        let mut meta = meta + &format_subagent_badges(it);
        if it.needs_approval {
            meta.push_str(" · needs your approval (Status tab)");
        }
        lbl_meta.set_label(&esc(&meta));
        lbl_meta.set_tooltip(&format!("cwd: {}", it.cwd));

        let cwd = it.worktree_path.as_deref().unwrap_or(&it.cwd);
        feed.show(detail_key(it), jump_to_end, cwd, false, || detail(it));

        if it.status == "running" {
            btn_stop.activate();
        } else {
            btn_stop.deactivate();
        }
        if !it.is_native && (it.status == "running" || it.resumable) {
            inp_msg.activate();
            btn_msg.activate();
        } else {
            inp_msg.deactivate();
            btn_msg.deactivate();
        }
        btn_copy.activate();
        btn_open.activate();
    } else {
        lbl_meta.set_label("No subagents yet.");
        lbl_meta.set_tooltip("");
        feed.clear();
        inp_msg.deactivate();
        btn_msg.deactivate();
        btn_stop.deactivate();
        btn_copy.deactivate();
        btn_open.deactivate();
    }
    lbl_meta.redraw();
    feed.display.redraw();
}
