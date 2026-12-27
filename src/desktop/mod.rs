//! The window's state: `Desktop`, its tabs, and everything the main loop asks of them.
mod action;
mod commands;
mod draft_box;
mod events;
mod inspector_actions;
mod inspector_sync;
mod interviews;
mod main_menu;
mod menus;
mod notify;
mod orchestration;
mod palette_commands;
mod persist;
mod rewind;
mod saved;
mod send;
mod sidebar;
mod suggest;
mod tab;
mod tabs;
mod view;
mod withdrawn;

use crate::{
    backends::{Attachment, Emit},
    checkpoint, composer, config_dir, connections, files, git_ops, handoff, history, inspector,
    inspector::{
        ChangesSnapshot, CheckpointListItem, InspectorCommand, InspectorStatusData, InspectorTab,
        PendingPermissionItem, SubagentListItem, SubagentsViewData,
    },
    interview_ui, mcp,
    navigation::{Gesture, Target},
    orchestrator,
    orchestrator::{
        InterviewRequest, InterviewResponse, Orchestrator, OrchestratorOptions, ParentContext,
    },
    orchestrator_schema, orchestrator_ui, palette, plugins, plugins_ui, preview, session,
    session::Session,
    store, sys, theme,
    theme::Theme,
    transcript,
    transcript::Transcript,
    trust, ui,
    ui::Ui,
    worktrees,
};
use fltk::{app, enums::Key, prelude::*};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) use action::Action;
pub(crate) use draft_box::DraftBox;
pub(crate) use notify::max_compare_group_seq;

use inspector_sync::InspectorScan;
use interviews::PendingInterview;
use notify::{
    format_compare_summary, next_attention_target, notifications_enabled,
    should_notify_attention_event, should_notify_turn_finished, AttentionCandidate,
};
use view::find_in;
use withdrawn::WITHDRAWN;

pub(crate) type Sender = app::Sender<Action>;

fn emitter(tx: Sender, id: usize) -> Emit {
    Arc::new(move |ev| {
        WITHDRAWN.sent(id, &ev);
        tx.send(Action::Event(id, ev))
    })
}

pub(crate) struct Tab {
    pub(crate) id: usize,
    pub(crate) session: Session,
    pub(crate) log: Option<Transcript>,
    pub(crate) unread: bool,
    pub(crate) replay: Option<mpsc::Receiver<Value>>,
    /// Lines that arrived while the saved history was still loading; they go after it.
    held: Vec<Value>,
    sent: composer::SentHistory,
    pub(crate) models: Vec<String>,
    commands: Vec<(String, String)>,
    pub(crate) changes_due: Option<Instant>,
    changes_gen: u64,
    changes_running: bool,
    changes_snapshot: Option<ChangesSnapshot>,
    pub(crate) rss_kb: Option<u64>,
    notified_subagents: HashSet<String>,
    last_notified_turn_seq: u64,
    compare_reported_seq: Option<u64>,
    /// How often the oldest open approval of a subagent has been announced again.
    approval_reminders: usize,
}

pub(crate) struct Desktop {
    pub(crate) ui: Ui,
    pub(crate) tx: Sender,
    pub(crate) cfg: Value,
    pub(crate) theme: Theme,
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active: usize,
    pub(crate) next: usize,
    pub(crate) closed: Vec<Value>,
    pub(crate) history: Vec<Value>,
    /// The saved chats have been looked for at least once.
    pub(crate) history_read: bool,
    pub(crate) peer: Option<usize>,
    pub(crate) side: bool,
    pub(crate) memory: String,
    pub(crate) query: String,
    pub(crate) declined_hook_projects: std::collections::HashSet<String>,
    pub(crate) global_active: Arc<AtomicUsize>,
    pub(crate) interview_queue: VecDeque<PendingInterview>,
    pub(crate) interview_active: bool,
    pub(crate) compare_seq: u64,
    pub(crate) store: store::Store,
    pub(crate) draft_box: DraftBox,
    pub(crate) inspector_scan: Option<std::rc::Rc<InspectorScan>>,
    pub(crate) suggest: suggest::Suggesting,
    /// The tab, folder and backend whose commands the message box knows.
    pub(crate) links_of: Option<(usize, String, String)>,
}

pub(crate) fn scan(tx: Sender) {
    std::thread::spawn(move || {
        let mut items = history::list(300);
        // Group by folder while keeping the most recently used projects first.
        let mut folders = std::collections::HashMap::new();
        for (index, item) in items.iter().enumerate() {
            folders
                .entry(item["cwd"].as_str().unwrap_or("").to_owned())
                .or_insert(index);
        }
        items.sort_by_key(|item| folders[item["cwd"].as_str().unwrap_or("")]);
        tx.send(Action::History(items));
    });
}

impl Desktop {
    pub(super) fn open(&mut self, session: Session) {
        self.next += 1;
        let id = self.next;
        self.tabs.push(Tab::new(id, session));
        let idx = self.tabs.len() - 1;
        self.ensure_orchestrator(idx);
    }
}
