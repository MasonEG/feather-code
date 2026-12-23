//! The group chat view of the Subagents tab. It borrows the tab's detail display, message input and button.

use super::drafts::SubagentDraftKey;
use super::format::{esc, format_chat_posts};
use super::types::{InspectorCommand, SubagentsViewData};
use super::widgets::sync_choice_items;
use super::{ChoiceState, CommandSink, Inspector, SharedState};
use crate::orchestrator::ChatView;
use fltk::{input::Input, prelude::*};
use std::{cell::RefCell, rc::Rc};

const MESSAGE_TIP: &str = "Send follow-up message to selected orchestrated subagent";
const MESSAGE_BTN_TIP: &str = "Send follow-up message (or prompt if input is empty)";

#[derive(Default)]
pub(super) struct ChatPanel {
    /// The user asked for the chat. It shows only while a chat is on.
    open: bool,
    /// The detail area holds the chat.
    pub(super) showing: bool,
    chats: Vec<ChatView>,
    selected: Option<(String, String)>,
    /// The chat whose posts are in the display.
    shown: Option<(String, String)>,
    pub(super) choice: ChoiceState,
    utc_offset_min: Option<i32>,
}

/// What the tab's layout depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ChatShape {
    pub(super) available: bool,
    pub(super) showing: bool,
    pub(super) choose: bool,
}

impl ChatPanel {
    fn current(&self) -> Option<&ChatView> {
        self.chats
            .iter()
            .find(|c| {
                self.selected
                    .as_ref()
                    .is_some_and(|(channel, group)| c.channel == *channel && c.group == *group)
            })
            .or_else(|| self.chats.first())
    }

    fn current_id(&self) -> Option<(String, String)> {
        self.current().map(|c| (c.channel.clone(), c.group.clone()))
    }

    pub(super) fn update(&mut self, data: &SubagentsViewData) {
        self.chats = data.chats.clone();
        self.utc_offset_min = data.utc_offset_min;
        self.showing = self.open && !self.chats.is_empty();
        if !self.showing {
            self.shown = None;
        }
    }

    pub(super) fn shape(&self) -> ChatShape {
        ChatShape {
            available: !self.chats.is_empty(),
            showing: self.showing,
            choose: self.showing && self.chats.len() > 1,
        }
    }

    /// The owner of the message input's text while the chat shows.
    pub(super) fn draft_key(&self, context: &str) -> Option<SubagentDraftKey> {
        let (channel, group) = self.current_id().filter(|_| self.showing)?;
        Some(chat_draft_key(context, &channel, &group))
    }

    pub(super) fn close(&mut self) {
        self.open = false;
    }
}

/// Subagent ids never hold a colon, so this cannot meet one of theirs.
fn chat_draft_key(context: &str, channel: &str, group: &str) -> SubagentDraftKey {
    (
        context.to_string(),
        false,
        format!("chat:{channel}:{group}"),
    )
}

fn send(sink: &CommandSink, cmd: InspectorCommand) {
    if let Ok(mut cb) = sink.try_borrow_mut() {
        (cb)(cmd);
    }
}

/// Asks to post the input's text. It stays until the post is known to have worked (`chat_posted`).
pub(super) fn post(state: &Rc<RefCell<SharedState>>, sink: &CommandSink, input: &Input) {
    let text = input.value().trim().to_string();
    let chat = state.borrow().chat.current_id();
    if let Some((channel, group)) = chat.filter(|_| !text.is_empty()) {
        send(
            sink,
            InspectorCommand::PostToChat {
                channel,
                group,
                text,
            },
        );
    }
}

impl Inspector {
    pub(super) fn wire_chat_callbacks(&mut self) {
        let st = self.state.clone();
        let cmd = self.on_cmd.clone();
        self.btn_sub_chat.set_callback(move |_| {
            {
                let mut s = st.borrow_mut();
                s.chat.open = !s.chat.showing;
            }
            send(&cmd, InspectorCommand::RefreshSubagents);
        });
        let st = self.state.clone();
        let cmd = self.on_cmd.clone();
        self.choice_sub_chat.set_callback(move |c| {
            {
                let mut s = st.borrow_mut();
                let picked = s
                    .chat
                    .chats
                    .get(c.value().max(0) as usize)
                    .map(|c| (c.channel.clone(), c.group.clone()));
                s.chat.selected = picked;
            }
            send(&cmd, InspectorCommand::RefreshSubagents);
        });
    }

    /// Clears the input after a post worked, unless it was edited since.
    pub fn chat_posted(&mut self, context: &str, channel: &str, group: &str, text: &str) {
        let current = self.input_sub_msg.value();
        let key = chat_draft_key(context, channel, group);
        let clear = self
            .state
            .borrow_mut()
            .subagent_drafts
            .used(&key, text, &current);
        if clear {
            self.input_sub_msg.set_value("");
            self.input_sub_msg.redraw();
        }
    }

    /// Puts the selected chat into the detail area, following new posts unless the user scrolled up.
    pub(super) fn render_chat(&mut self) {
        let (items, selected, title, text, switched) = {
            let mut s = self.state.borrow_mut();
            let panel = &mut s.chat;
            let id = panel.current_id();
            panel.selected = id.clone();
            let switched = panel.shown != id;
            panel.shown = id;
            let items: Vec<(String, String)> = panel
                .chats
                .iter()
                .map(|c| (format!("{}:{}", c.channel, c.group), c.title.clone()))
                .collect();
            let Some(chat) = panel.current() else {
                return;
            };
            (
                items,
                format!("{}:{}", chat.channel, chat.group),
                chat.title.clone(),
                format_chat_posts(&chat.posts, panel.utc_offset_min),
                switched,
            )
        };
        sync_choice_items(
            &mut self.choice_sub_chat,
            &self.state,
            |s| &mut s.chat.choice,
            &items,
            &selected,
        );
        self.choice_sub_chat.redraw();
        self.lbl_sub_meta.set_label(&esc(&title));
        self.lbl_sub_meta.set_tooltip("");

        let old = self.sub_buf.text();
        if switched || old != text {
            let at_bottom = self.sub_buf.length() == 0
                || !self.sub_display.visible_r()
                || self.sub_display.position_to_xy(self.sub_buf.length()) != (0, 0);
            // Appending keeps the scroll position of a reader further up.
            match text.strip_prefix(old.as_str()) {
                Some(new) if !switched => self.sub_buf.append(new),
                _ => self.sub_buf.set_text(&text),
            }
            if switched || at_bottom {
                self.sub_display.set_insert_position(self.sub_buf.length());
                self.sub_display.show_insert_position();
            }
        }

        self.input_sub_msg
            .set_tooltip(&esc("@sub-3 or @main notifies that agent"));
        self.input_sub_msg.activate();
        self.btn_sub_msg.set_label("Post");
        self.btn_sub_msg
            .set_tooltip("Post to this chat as yourself");
        self.btn_sub_msg.activate();
        self.sub_display.redraw();
    }

    /// Gives the input and its button back to the selected subagent.
    pub(super) fn restore_message_controls(&mut self) {
        self.input_sub_msg.set_tooltip(MESSAGE_TIP);
        self.btn_sub_msg.set_label("Message");
        self.btn_sub_msg.set_tooltip(MESSAGE_BTN_TIP);
    }
}
