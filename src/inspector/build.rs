//! Creates the inspector's widgets.

use super::subagents_feed::Feed;
use super::types::InspectorCommand;
use super::widgets::{
    make_card, make_card_header, make_info_line, make_row_label, make_section_header,
};
use super::{Inspector, SharedState};
use crate::empty_state::EmptyState;
use fltk::prelude::*;
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    enums::Event,
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::Choice,
    text::{TextBuffer, TextDisplay, WrapMode},
};
use std::{cell::RefCell, rc::Rc};

impl Inspector {
    pub fn new<F>(on_command: F) -> Self
    where
        F: FnMut(InspectorCommand) + 'static,
    {
        let on_cmd: super::CommandSink = Rc::new(RefCell::new(Box::new(on_command)));
        let state = Rc::new(RefCell::new(SharedState::default()));

        let mut root = Group::default();
        // FLTK offers a wheel turn that nothing under the mouse wanted to every other widget.
        root.super_handle_first(false);
        root.handle(|g, ev| ev == Event::MouseWheel && !app::event_inside_widget(g));
        root.begin();

        let mut resize_handle = Frame::default();
        resize_handle.set_tooltip("Drag to resize inspector");

        let mut tab_status = Button::default().with_label("Status");
        let mut tab_subagents = Button::default().with_label("Subagents");
        let mut tab_changes = Button::default().with_label("Changes");
        for b in [&mut tab_status, &mut tab_subagents, &mut tab_changes] {
            b.clear_visible_focus();
        }

        // --- Status Tab ---
        let mut status_scroll = Scroll::default();
        status_scroll.set_type(ScrollType::Vertical);
        status_scroll.begin();

        let card_perms = make_card();
        let hdr_perms = make_card_header("Pending Permissions");
        let mut lbl_perms_empty = make_info_line(false);
        lbl_perms_empty.set_label("No pending permission requests.");
        let list_perms = HoldBrowser::default();
        let mut perm_buf = TextBuffer::default();
        perm_buf.can_undo(false);
        let mut perm_styles = TextBuffer::default();
        perm_styles.can_undo(false);
        let mut perm_detail = TextDisplay::default();
        perm_detail.set_buffer(perm_buf.clone());
        perm_detail.wrap_mode(WrapMode::AtBounds, 0);
        perm_detail.show_cursor(false);
        let btn_perm_allow = Button::default().with_label("Allow");
        let btn_perm_always = Button::default().with_label("Always");
        let btn_perm_deny = Button::default().with_label("Deny");

        let card_controls = make_card();
        let hdr_controls = make_section_header("Session Config");
        let lbl_backend = make_row_label("Backend");
        let mut choice_backend = Choice::default();
        choice_backend.set_tooltip("Active session backend");

        let lbl_model = make_row_label("Model");
        let mut input_model = crate::model_picker::ModelField::default();
        input_model.set_tooltip("Model ID (blank or Default for backend default; ↓ to search)");

        let lbl_effort = make_row_label("Effort");
        let mut choice_effort = Choice::default();
        choice_effort.set_tooltip("Reasoning effort level");

        let lbl_mode = make_row_label("Mode");
        let mut choice_mode = Choice::default();
        choice_mode.set_tooltip("Permission / approval mode");

        let lbl_agent = make_row_label("Agent");
        let mut choice_agent = Choice::default();
        choice_agent.set_tooltip("Claude plugin/standalone agent");

        let lbl_schema = make_row_label("Schema");
        let mut choice_schema = Choice::default();
        choice_schema.set_tooltip("Multi-agent orchestration schema");
        let mut btn_manage_schemas = Button::default().with_label("Manage…");
        btn_manage_schemas.set_tooltip("Open Multi-Agent Schema Manager");

        let lbl_prompt = make_row_label("Prompt");
        let mut btn_system_prompt = Button::default().with_label("View / Edit…");
        btn_system_prompt
            .set_tooltip("View effective system prompt or edit custom session instructions");

        let card_session = make_card();
        let hdr_session = make_section_header("Live Session");
        let lbl_state = make_info_line(false);
        let lbl_session_id = make_info_line(false);
        let lbl_pid_mem = make_info_line(false);

        let card_usage = make_card();
        let hdr_usage = make_section_header("Usage & Budget");
        let lbl_tokens = make_info_line(false);
        let lbl_cache_tokens = make_info_line(false);
        let lbl_cost_dur = make_info_line(false);
        let lbl_context = make_info_line(false);
        let mut btn_compact = Button::default().with_label("Compact");
        btn_compact.deactivate();
        let lbl_budget = make_info_line(true);
        let mut btn_budget = Button::default().with_label("Budget…");
        btn_budget.set_tooltip("Configure session cost & token guardrails");
        let mut btn_clear_budget = Button::default().with_label("Clear Cap");
        btn_clear_budget.set_tooltip("Clear or raise active cost/token cap");
        btn_clear_budget.deactivate();
        let lbl_rate_limits = make_info_line(true);

        let card_ext = make_card();
        let hdr_ext = make_section_header("Plugins & MCP");
        let lbl_plugins = make_info_line(true);
        let lbl_mcp = make_info_line(true);

        let card_checkpoints = make_card();
        let hdr_checkpoints = make_section_header("Turn Checkpoints");
        let mut lbl_checkpoints_empty = make_info_line(false);
        lbl_checkpoints_empty.set_label("No turn checkpoints yet.");
        let list_checkpoints = HoldBrowser::default();
        let mut btn_rewind_checkpoint = Button::default().with_label("Rewind to Before Turn");
        btn_rewind_checkpoint.set_tooltip("Restore files and transcript to before selected turn");
        btn_rewind_checkpoint.deactivate();

        let card_context = make_card();
        let hdr_context = make_section_header("Active Context & Rules");
        let mut lbl_context_summary = make_info_line(true);
        lbl_context_summary.set_label("No context or rule files found.");
        let mut list_context = HoldBrowser::default();
        list_context.set_tooltip("Double-click to edit, or click View / Edit… for the full view");
        let mut btn_ctx_manage = Button::default().with_label("View / Edit…");
        btn_ctx_manage.set_tooltip(
            "Open full Active Context & Rules view to browse, reveal, or edit entries",
        );
        let mut btn_ctx_reveal = Button::default().with_label("Reveal");
        btn_ctx_reveal.set_tooltip("Reveal selected file in file manager");
        btn_ctx_reveal.deactivate();

        let mut status_bottom_spacer = Frame::default();
        status_bottom_spacer.set_frame(fltk::enums::FrameType::NoBox);

        status_scroll.end();

        // --- Subagents tab ---
        let mut subagents_group = Group::default();
        subagents_group.begin();

        let card_sub_usage = make_card();
        let lbl_sub_usage = make_info_line(false);
        let lbl_sub_slots = make_info_line(true);
        let mut btn_sub_run_log = Button::default().with_label("Show run record");
        btn_sub_run_log.set_tooltip("Show the file that records this run");
        btn_sub_run_log.hide();
        let list_subagents = HoldBrowser::default();
        let lbl_sub_meta = make_info_line(false);

        let mut sub_display = TextDisplay::default();
        let sub_feed = Feed::new(sub_display.clone());
        sub_display.wrap_mode(WrapMode::AtBounds, 0);
        sub_display.show_cursor(false);

        let mut input_sub_msg = Input::default();
        input_sub_msg.set_tooltip("Send follow-up message to selected orchestrated subagent");
        let mut btn_sub_msg = Button::default().with_label("Message");
        btn_sub_msg.set_tooltip("Send follow-up message (or prompt if input is empty)");
        let mut btn_sub_stop = Button::default().with_label("Stop");
        btn_sub_stop.set_tooltip("Stop selected running subagent");
        let mut btn_sub_copy = Button::default().with_label("Copy output");
        btn_sub_copy.set_tooltip("Copy selected subagent transcript/output");
        let mut btn_sub_open = Button::default().with_label("Open in tab");
        btn_sub_open.set_tooltip("Open selected subagent in a new tab");
        let mut btn_sub_chat = Button::default().with_label("Group chat");
        btn_sub_chat.hide();
        let mut choice_sub_chat = Choice::default();
        choice_sub_chat.set_tooltip("Which group chat to show");
        choice_sub_chat.hide();

        let sub_empty = EmptyState::new();
        subagents_group.end();
        subagents_group.hide();

        // --- Changes Tab ---
        let mut changes_group = Group::default();
        changes_group.begin();

        let lbl_chg_summary = make_info_line(false);
        let mut btn_chg_refresh = Button::default().with_label("Refresh");
        btn_chg_refresh.set_tooltip("Refresh git status and diffs");

        let mut choice_wt = Choice::default();
        choice_wt.set_tooltip("Select isolated subagent worktree");
        let mut btn_wt_apply = Button::default().with_label("Apply");
        btn_wt_apply.set_tooltip("Apply selected worktree changes to repository");
        let mut btn_wt_patch = Button::default().with_label("Save Patch…");
        btn_wt_patch.set_tooltip("Export worktree changes as a git patch file");
        let mut btn_wt_discard = Button::default().with_label("Discard");
        btn_wt_discard.set_tooltip("Discard and remove selected worktree");

        let list_changes = HoldBrowser::default();
        let lbl_chg_meta = make_info_line(false);

        let mut chg_buf = TextBuffer::default();
        chg_buf.can_undo(false);
        let mut chg_styles = TextBuffer::default();
        chg_styles.can_undo(false);
        let mut chg_display = TextDisplay::default();
        chg_display.set_buffer(chg_buf.clone());
        chg_display.wrap_mode(WrapMode::AtBounds, 0);
        chg_display.show_cursor(false);

        // The selected file.
        let mut btn_chg_copy = Button::default().with_label("Copy");
        btn_chg_copy.set_tooltip("Copy diff preview to clipboard");
        let mut btn_chg_open = Button::default().with_label("Open");
        btn_chg_open.set_tooltip("Open/reveal selected file");
        let mut btn_chg_revert = Button::default().with_label("Revert");
        btn_chg_revert.set_tooltip("Discard changes to selected file");

        let mut btn_chg_stage = Button::default().with_label("Stage");
        btn_chg_stage.set_tooltip("Stage or unstage selected file");
        btn_chg_stage.deactivate();
        let mut btn_chg_stage_all = Button::default().with_label("Stage all");
        btn_chg_stage_all.set_tooltip("Stage all repository changes");
        let mut btn_chg_unstage_all = Button::default().with_label("Unstage all");
        btn_chg_unstage_all.set_tooltip("Unstage all staged changes");
        let mut btn_chg_commits = Button::default().with_label("Commits…");
        btn_chg_commits.set_tooltip("Browse recent commits and diffs");

        let mut input_commit_msg = Input::default();
        input_commit_msg.set_tooltip("Commit message for staged changes");
        let mut btn_chg_draft = Button::default().with_label("Draft");
        btn_chg_draft.set_tooltip("Draft commit message from current diff");
        let mut btn_chg_commit = Button::default().with_label("Commit");
        btn_chg_commit.set_tooltip("Commit staged changes");
        let mut btn_chg_push = Button::default().with_label("Push");
        btn_chg_push.deactivate();
        let lbl_chg_branch = make_info_line(false);

        let chg_empty = EmptyState::new();
        changes_group.end();
        changes_group.hide();

        root.end();

        let mut insp = Self {
            root,
            resize_handle,
            tab_status,
            tab_subagents,
            tab_changes,
            status_scroll,
            card_controls,
            hdr_controls,
            lbl_backend,
            choice_backend,
            lbl_model,
            input_model,
            lbl_effort,
            choice_effort,
            lbl_mode,
            choice_mode,
            lbl_agent,
            choice_agent,
            lbl_schema,
            choice_schema,
            btn_manage_schemas,
            lbl_prompt,
            btn_system_prompt,
            card_session,
            hdr_session,
            lbl_state,
            lbl_session_id,
            lbl_pid_mem,
            card_usage,
            hdr_usage,
            lbl_tokens,
            lbl_cache_tokens,
            lbl_cost_dur,
            lbl_context,
            btn_compact,
            lbl_budget,
            btn_budget,
            btn_clear_budget,
            lbl_rate_limits,
            card_ext,
            hdr_ext,
            lbl_plugins,
            lbl_mcp,
            card_perms,
            hdr_perms,
            lbl_perms_empty,
            list_perms,
            perm_detail,
            perm_buf,
            perm_styles,
            btn_perm_allow,
            btn_perm_always,
            btn_perm_deny,
            card_checkpoints,
            hdr_checkpoints,
            lbl_checkpoints_empty,
            list_checkpoints,
            btn_rewind_checkpoint,
            card_context,
            hdr_context,
            lbl_context_summary,
            list_context,
            btn_ctx_manage,
            btn_ctx_reveal,
            status_bottom_spacer,
            subagents_group,
            sub_empty,
            card_sub_usage,
            lbl_sub_usage,
            lbl_sub_slots,
            btn_sub_run_log,
            list_subagents,
            lbl_sub_meta,
            sub_feed,
            input_sub_msg,
            btn_sub_msg,
            btn_sub_stop,
            btn_sub_copy,
            btn_sub_open,
            btn_sub_chat,
            choice_sub_chat,
            changes_group,
            chg_empty,
            lbl_chg_summary,
            btn_chg_refresh,
            choice_wt,
            btn_wt_apply,
            btn_wt_patch,
            btn_wt_discard,
            list_changes,
            lbl_chg_meta,
            chg_display,
            chg_buf,
            chg_styles,
            btn_chg_copy,
            btn_chg_open,
            btn_chg_revert,
            btn_chg_stage,
            btn_chg_stage_all,
            btn_chg_unstage_all,
            btn_chg_commits,
            input_commit_msg,
            btn_chg_draft,
            btn_chg_commit,
            btn_chg_push,
            lbl_chg_branch,
            state,
            on_cmd,
        };

        insp.wire_callbacks();
        insp
    }
}
