//! Applies the theme to every inspector widget.

use super::types::InspectorTab;
use super::widgets::{choice_text, draw_section_header};
use super::Inspector;
use crate::{paint, transcript, Theme};
use fltk::prelude::*;
use fltk::{
    app, draw,
    enums::{Align, Event, Font, FrameType},
};

impl Inspector {
    pub fn apply_theme(&mut self, t: &Theme) {
        self.state.borrow_mut().theme = Some(t.clone());

        self.root.set_frame(FrameType::FlatBox);
        self.root.set_color(t.color("panel"));

        paint::scroll(&mut self.status_scroll, t, false);
        self.subagents_group.set_frame(FrameType::NoBox);
        self.subagents_group.set_color(t.color("panel"));
        self.changes_group.set_frame(FrameType::NoBox);
        self.changes_group.set_color(t.color("panel"));

        // Left-edge resize handle divider
        {
            let theme = t.clone();
            self.resize_handle.set_frame(FrameType::NoBox);
            self.resize_handle.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                draw::draw_rect_fill(x, y, w, h, theme.color("panel"));
                let hovered = app::event_inside_widget(f);
                draw::draw_rect_fill(
                    x,
                    y,
                    if hovered { 2 } else { 1 },
                    h,
                    theme.color(if hovered { "accent" } else { "grid" }),
                );
            });
        }

        // Top tab buttons
        for (btn, tab_kind) in [
            (&mut self.tab_status, InspectorTab::Status),
            (&mut self.tab_subagents, InspectorTab::Subagents),
            (&mut self.tab_changes, InspectorTab::Changes),
        ] {
            let st = self.state.clone();
            let theme = t.clone();
            btn.set_frame(FrameType::NoBox);
            btn.super_draw(false);
            btn.handle(|w, ev| {
                if matches!(
                    ev,
                    Event::Enter | Event::Leave | Event::Focus | Event::Unfocus
                ) {
                    w.redraw();
                }
                false
            });
            btn.draw(move |b| {
                let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
                let active = st.borrow().active_tab == tab_kind;
                let hover = app::event_inside_widget(b);
                paint::tab(x, y, w, h, active, hover, &theme);
                draw::set_font(
                    if active {
                        Font::HelveticaBold
                    } else {
                        Font::Helvetica
                    },
                    (theme.size - 1).max(11),
                );
                paint::label(
                    &paint::label_of(b),
                    x + 2,
                    y,
                    w - 4,
                    h,
                    theme.color(if active { "text" } else { "dim" }),
                    Align::Center,
                );
            });
        }

        // Row labels
        for lbl in [
            &mut self.lbl_agent,
            &mut self.lbl_schema,
            &mut self.lbl_prompt,
            &mut self.lbl_checkpoints,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 1).max(11));
            lbl.set_label_color(t.color("dim"));
        }

        // The menu holds escaped labels; show the originals.
        macro_rules! synced_choice {
            ($widget:ident, $($field:ident).+) => {{
                let state = self.state.clone();
                paint::choice_with(&mut self.$widget, t, move |w| {
                    choice_text(w, &state.borrow().$($field).+.labels)
                });
            }};
        }
        synced_choice!(choice_agent, agent_state);
        synced_choice!(choice_schema, schema_state);
        synced_choice!(choice_checkpoints, checkpoint_state);
        synced_choice!(choice_wt, wt_state);
        synced_choice!(choice_sub_chat, chat.choice);

        // Inputs (Subagent message, Commit message)
        for inp in [&mut self.input_sub_msg, &mut self.input_commit_msg] {
            paint::restyle_input(inp, t);
        }
        paint::placeholder(&mut self.input_sub_msg, t, "Message");
        paint::placeholder(&mut self.input_commit_msg, t, "Commit message");

        // Cards
        for card in [&mut self.card_session, &mut self.card_sub_usage] {
            let theme = t.clone();
            card.set_frame(FrameType::NoBox);
            card.draw(move |f| {
                paint::surface(
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    theme.color("bg"),
                    theme.color("outline"),
                    theme.radius,
                );
            });
        }
        // Subtle horizontal dividers inside the unified Session card
        for sep in [
            &mut self.sep_config,
            &mut self.sep_usage,
            &mut self.sep_checkpoints,
        ] {
            let theme = t.clone();
            sep.set_frame(FrameType::NoBox);
            sep.draw(move |f| {
                let y = f.y() + f.h() / 2;
                draw::set_draw_color(theme.color("grid"));
                draw::draw_line(f.x(), y, f.x() + f.w() - 1, y);
            });
        }

        // Fancy Usage & Budget summary graphic: Context Capacity bar + Cost & Limits metric cards
        {
            let st = self.state.clone();
            let theme = t.clone();
            self.usage_visual.set_frame(FrameType::NoBox);
            self.usage_visual.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                draw::draw_rect_fill(x, y, w, h, theme.color("bg"));
                let v = st.borrow().usage_visual.clone();
                let cap_font = (theme.size - 2).max(10);
                let micro_font = (theme.size - 3).max(9);
                let val_font = (theme.size - 1).max(11);
                let row_h = (cap_font + 5).max(15);

                // 1. Context Capacity header + rounded progress bar
                draw::set_font(Font::HelveticaBold, cap_font);
                paint::label(
                    "Context",
                    x,
                    y,
                    w / 2,
                    row_h,
                    theme.color("dim"),
                    Align::Left,
                );
                let ctx_txt = if v.context_label.is_empty() {
                    "—".to_string()
                } else {
                    v.context_label.clone()
                };
                draw::set_font(Font::Helvetica, cap_font);
                paint::label(
                    &paint::truncate(&ctx_txt, (w - 58).max(40)),
                    x + 56,
                    y,
                    (w - 56).max(40),
                    row_h,
                    theme.color("text"),
                    Align::Right,
                );

                let bar_y = y + row_h + 3;
                let bar_h = 8;
                paint::surface(
                    x,
                    bar_y,
                    w,
                    bar_h,
                    theme.color("section"),
                    theme.color("outline"),
                    4,
                );
                if v.context_window > 0 && v.context_used > 0 {
                    let ratio = (v.context_used as f64 / v.context_window as f64).clamp(0.0, 1.0);
                    let fill_w = ((w as f64 * ratio).round() as i32).clamp(6, w);
                    let fill_key = if ratio >= 0.90 {
                        "bad"
                    } else if ratio >= 0.70 {
                        "warn"
                    } else {
                        "accent"
                    };
                    let fill = theme.color(fill_key);
                    paint::surface(x, bar_y, fill_w, bar_h, fill, fill, 4);
                }
                if v.context_window > 0 && v.context_compact_at > 0 {
                    let tick_ratio =
                        (v.context_compact_at as f64 / v.context_window as f64).clamp(0.05, 0.98);
                    let tx = x + (w as f64 * tick_ratio).round() as i32;
                    draw::set_draw_color(theme.color("dim"));
                    draw::draw_line(tx, bar_y - 1, tx, bar_y + bar_h);
                }

                // 2. Cost & Limits side-by-side metric tiles
                let tiles_y = bar_y + bar_h + 8;
                let tile_h = (h - (tiles_y - y)).max(38);
                let gap = 6;
                let tile_w = ((w - gap) / 2).max(48);

                // Left tile: Cost
                paint::surface(
                    x,
                    tiles_y,
                    tile_w,
                    tile_h,
                    theme.color("section"),
                    theme.color("outline"),
                    theme.radius,
                );
                draw::set_font(Font::HelveticaBold, micro_font);
                paint::label(
                    "COST",
                    x + 7,
                    tiles_y + 4,
                    tile_w - 14,
                    micro_font + 3,
                    theme.color("dim"),
                    Align::Left,
                );
                let cost_str = if v.total_cost_usd > 0.0 {
                    format!("${:.4}", v.total_cost_usd)
                } else {
                    "—".to_string()
                };
                let cost_color = if v.budget_exceeded {
                    "bad"
                } else if v.budget_warned {
                    "warn"
                } else {
                    "text"
                };
                draw::set_font(Font::HelveticaBold, val_font);
                paint::label(
                    &paint::truncate(&cost_str, tile_w - 14),
                    x + 7,
                    tiles_y + micro_font + 8,
                    tile_w - 14,
                    val_font + 4,
                    theme.color(cost_color),
                    Align::Left,
                );
                if let Some(max_c) = v.budget_max_cost.filter(|c| *c > 0.0) {
                    let ratio = (v.total_cost_usd / max_c).clamp(0.0, 1.0);
                    let bw = tile_w - 14;
                    let by = tiles_y + tile_h - 6;
                    paint::surface(x + 7, by, bw, 3, theme.color("bg"), theme.color("bg"), 2);
                    if ratio > 0.0 {
                        let fw = ((bw as f64 * ratio).round() as i32).clamp(3, bw);
                        let fc = theme.color(if v.budget_exceeded {
                            "bad"
                        } else if v.budget_warned {
                            "warn"
                        } else {
                            "good"
                        });
                        paint::surface(x + 7, by, fw, 3, fc, fc, 2);
                    }
                }

                // Right tile: Limits
                let rx = x + tile_w + gap;
                let rw = (w - tile_w - gap).max(48);
                paint::surface(
                    rx,
                    tiles_y,
                    rw,
                    tile_h,
                    theme.color("section"),
                    theme.color("outline"),
                    theme.radius,
                );
                draw::set_font(Font::HelveticaBold, micro_font);
                paint::label(
                    "LIMITS",
                    rx + 7,
                    tiles_y + 4,
                    rw - 14,
                    micro_font + 3,
                    theme.color("dim"),
                    Align::Left,
                );
                let lim_raw = v.rate_limits_summary.trim();
                let lim_disp = if lim_raw.is_empty() { "—" } else { lim_raw };
                let lim_pct = parse_first_percent(lim_raw);
                let lim_color = match lim_pct {
                    Some(p) if p >= 90 => "bad",
                    Some(p) if p >= 75 => "warn",
                    _ => "text",
                };
                draw::set_font(Font::HelveticaBold, val_font);
                paint::label(
                    &paint::truncate(lim_disp, rw - 14),
                    rx + 7,
                    tiles_y + micro_font + 8,
                    rw - 14,
                    val_font + 4,
                    theme.color(lim_color),
                    Align::Left,
                );
                if let Some(pct) = lim_pct {
                    let ratio = (pct as f64 / 100.0).clamp(0.0, 1.0);
                    let bw = rw - 14;
                    let by = tiles_y + tile_h - 6;
                    paint::surface(rx + 7, by, bw, 3, theme.color("bg"), theme.color("bg"), 2);
                    if ratio > 0.0 {
                        let fw = ((bw as f64 * ratio).round() as i32).clamp(3, bw);
                        let fc = theme.color(lim_color);
                        paint::surface(rx + 7, by, fw, 3, fc, fc, 2);
                    }
                }
            });
        }

        // Stacked token composition bar (inside collapsible Usage & Budget Details)
        {
            let st = self.state.clone();
            let theme = t.clone();
            self.usage_tokens_bar.set_frame(FrameType::NoBox);
            self.usage_tokens_bar.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                paint::surface(
                    x,
                    y,
                    w,
                    h,
                    theme.color("section"),
                    theme.color("outline"),
                    3,
                );
                let v = st.borrow().usage_visual.clone();
                let total = v
                    .input_tokens
                    .saturating_add(v.output_tokens)
                    .saturating_add(v.cache_read_tokens)
                    .saturating_add(v.cache_write_tokens);
                if total == 0 || w <= 4 {
                    return;
                }
                let segments = [
                    (v.input_tokens, theme.color("accent")),
                    (v.output_tokens, theme.color("good")),
                    (v.cache_read_tokens, theme.color("link")),
                    (v.cache_write_tokens, theme.color("warn")),
                ];
                let mut cur_x = x + 1;
                let usable_w = w - 2;
                let mut rem_w = usable_w;
                for (count, col) in segments {
                    if count == 0 || rem_w <= 0 {
                        continue;
                    }
                    let seg_w = ((usable_w as f64 * (count as f64 / total as f64)).round() as i32)
                        .max(2)
                        .min(rem_w);
                    draw::draw_rect_fill(cur_x, y + 1, seg_w, (h - 2).max(1), col);
                    cur_x += seg_w;
                    rem_w -= seg_w;
                }
            });
        }

        // Highlight pending permissions card with an accent border so blocking approvals stand out.
        {
            let theme = t.clone();
            self.card_perms.set_frame(FrameType::NoBox);
            self.card_perms.draw(move |f| {
                paint::surface(
                    f.x(),
                    f.y(),
                    f.w(),
                    f.h(),
                    theme.color("bg"),
                    theme.color("accent"),
                    theme.radius,
                );
            });
        }

        // Collapsible card & sub-section headers
        for (hdr, key) in [
            (&mut self.hdr_session, "session"),
            (&mut self.hdr_usage_details, "usage_details"),
        ] {
            let st = self.state.clone();
            let theme = t.clone();
            let sec = key.to_string();
            hdr.set_frame(FrameType::NoBox);
            hdr.handle(|w, ev| {
                if matches!(ev, Event::Enter | Event::Leave) {
                    w.redraw();
                }
                false
            });
            hdr.draw(move |b| {
                let s = st.borrow();
                let folded = !s.open_sections.contains(&sec);
                let badge = s.section_badges.get(&sec).map(String::as_str).unwrap_or("");
                draw_section_header(b, folded, badge, &theme);
            });
        }

        // Urgent non-collapsible header for Pending Permissions
        self.hdr_perms.set_frame(FrameType::NoBox);
        self.hdr_perms.set_label_font(Font::HelveticaBold);
        self.hdr_perms.set_label_size((t.size - 1).max(11));
        self.hdr_perms.set_label_color(t.color("accent"));

        // Info lines
        for lbl in [
            &mut self.lbl_state,
            &mut self.lbl_session_id,
            &mut self.lbl_pid_mem,
            &mut self.lbl_tokens,
            &mut self.lbl_cache_tokens,
            &mut self.lbl_cost_dur,
            &mut self.lbl_budget,
            &mut self.lbl_perms_empty,
            &mut self.lbl_sub_usage,
            &mut self.lbl_sub_slots,
            &mut self.lbl_sub_meta,
            &mut self.lbl_chg_summary,
            &mut self.lbl_chg_meta,
            &mut self.lbl_chg_branch,
        ] {
            lbl.set_frame(FrameType::NoBox);
            lbl.set_label_size((t.size - 2).max(10));
            lbl.set_label_color(t.color("text"));
        }
        self.lbl_perms_empty.set_label_color(t.color("dim"));
        self.lbl_sub_meta.set_label_color(t.color("dim"));
        self.lbl_chg_meta.set_label_color(t.color("dim"));
        self.lbl_chg_branch.set_label_color(t.color("dim"));
        self.lbl_sub_usage.set_label_font(Font::HelveticaBold);
        self.lbl_chg_summary.set_label_font(Font::HelveticaBold);

        // Buttons
        paint::button(&mut self.btn_perm_allow, t, true);
        paint::button(&mut self.btn_chg_commit, t, true);
        for b in [
            &mut self.btn_manage_schemas,
            &mut self.btn_system_prompt,
            &mut self.btn_budget,
            &mut self.btn_compact,
            &mut self.btn_clear_budget,
            &mut self.btn_perm_always,
            &mut self.btn_perm_deny,
            &mut self.btn_rewind_checkpoint,
            &mut self.btn_sub_msg,
            &mut self.btn_sub_stop,
            &mut self.btn_sub_copy,
            &mut self.btn_sub_open,
            &mut self.btn_sub_run_log,
            &mut self.btn_sub_chat,
            &mut self.btn_chg_refresh,
            &mut self.btn_wt_apply,
            &mut self.btn_wt_patch,
            &mut self.btn_wt_discard,
            &mut self.btn_chg_copy,
            &mut self.btn_chg_open,
            &mut self.btn_chg_revert,
            &mut self.btn_chg_stage,
            &mut self.btn_chg_stage_all,
            &mut self.btn_chg_unstage_all,
            &mut self.btn_chg_commits,
            &mut self.btn_chg_draft,
            &mut self.btn_chg_push,
        ] {
            paint::button(b, t, false);
        }

        self.sub_empty.apply_theme(t, "panel");
        self.chg_empty.apply_theme(t, "panel");

        // Browsers & TextDisplays
        paint::list(&mut self.list_perms, t);
        paint::list(&mut self.list_subagents, t);
        paint::list(&mut self.list_changes, t);
        paint::text_view(&mut self.perm_detail, t, true);
        paint::text_view(&mut self.sub_feed.display, t, false);
        paint::text_view(&mut self.chg_display, t, true);
        self.chg_display.set_highlight_data_ext(
            self.chg_styles.clone(),
            transcript::style_table_on(t, "field"),
        );
        self.sub_feed.display.set_highlight_data_ext(
            self.sub_feed.styles.clone(),
            transcript::panel_style_table(t),
        );
        self.perm_detail.set_highlight_data_ext(
            self.perm_styles.clone(),
            transcript::style_table_on(t, "field"),
        );

        self.root.redraw();
    }
}

/// Extracts the first integer percentage (e.g. `42` from `"5h 42% · 7d 15%"`) for progress bars.
fn parse_first_percent(text: &str) -> Option<u64> {
    let pct_idx = text.find('%')?;
    let before = &text[..pct_idx];
    let digits: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_first_percent_extracts_rate_limit_percentages() {
        assert_eq!(parse_first_percent("5h 42% · 7d 15%"), Some(42));
        assert_eq!(parse_first_percent("100%"), Some(100));
        assert_eq!(parse_first_percent("—"), None);
        assert_eq!(parse_first_percent("no pct here"), None);
    }
}
