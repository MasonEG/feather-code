//! Native Linux frontend.
mod actions;
mod agents;
mod backends;
mod checkpoint;
mod composer;
mod connections;
mod files;
mod git_ops;
mod history;
mod hooks;
mod inspector;
mod interview_ui;
mod markdown;
mod mcp;
mod modal;
mod navigation;
mod orch_mcp;
mod orchestrator;
mod orchestrator_schema;
mod orchestrator_ui;
mod paint;
mod palette;
mod plugin_bridge;
mod plugins;
mod plugins_ui;
mod preview;
mod session;
mod signals;
mod store;
mod sys;
mod theme;
mod thumbs;
mod transcript;
mod trust;
mod ui;
mod worktrees;

use backends::{Attachment, Emit};
use fltk::{app, dialog, enums::Key, prelude::*};
use inspector::{
    ChangesSnapshot, CheckpointListItem, InspectorCommand, InspectorStatusData, InspectorTab,
    PendingPermissionItem, SubagentListItem, SubagentsViewData,
};
use navigation::{Gesture, Target};
use orchestrator::{
    InterviewRequest, InterviewResponse, Orchestrator, OrchestratorOptions, ParentContext,
};
use serde_json::{json, Value};
use session::Session;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Condvar, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use theme::Theme;
use transcript::Transcript;
use ui::Ui;

fn config_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("feather-config-default-{}", std::process::id()));
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(Into::into)
        .unwrap_or_else(|| backends::home().join(".config"))
        .join("feather-code")
}

#[derive(Clone)]
enum Action {
    New,
    Close,
    Next,
    Previous,
    Reopen,
    Rename,
    Restart,
    Quit,
    Settings,
    Connections,
    TestConnection,
    ProbeDone(bool, connections::ProbeResult),
    Plugins,
    McpSettings,
    Palette,
    BackgroundWork,
    PasteImage,
    RemoveAttachment(usize),
    RemoveLastAttachment,
    PreviewAttachment(usize),
    Sidebar,
    ToggleInspector,
    OpenSchemas,
    SelectSchema(String),
    InspectorCmd(InspectorCommand),
    ChangesLoaded(usize, u64, ChangesSnapshot),
    Refresh,
    Filter,
    FilterKey(Key),
    History(Vec<Value>),
    Navigate(Gesture),
    DropFiles(i32, i32, String),
    TabMenu,
    Split,
    MovePane,
    Tab(usize),
    TabNumber(usize),
    /// Up (true) or Down pressed in the message box with the caret at this position.
    Recall(bool, i32),
    TranscriptClick(usize, i32),
    Send,
    Stop,
    Attach,
    ChatMenu,
    ToggleEditMode,
    ComposeChanged,
    ComposeResize(i32, bool),
    ComposeReset,
    Clear,
    ChooseFolder,
    Backend,
    Model,
    ModelEffort(String, String),
    Effort,
    Mode,
    Find,
    /// Next match when true, else the previous one.
    FindAgain(bool),
    Save,
    Copy,
    Event(usize, Value),
    Resize,
    FocusFilter,
    ToggleTheme,
    PickTheme,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    InterviewRequest {
        tab_id: usize,
        caller_label: String,
        request: InterviewRequest,
        reply_slot: Arc<(Mutex<Option<InterviewResponse>>, Condvar)>,
        shutdown_flag: Arc<AtomicBool>,
        deadline: Option<Instant>,
    },
    RewindToTurn(usize),
    AtFileComplete,
    WindowFocus(bool),
    JumpAttention,
    Compare,
    ToggleBroadcast,
    SendBroadcastSplit,
    OpenBudget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttentionCandidate {
    pub tab_id: usize,
    pub pending_orch_perms: usize,
    pub pending_main_perms: usize,
    pub unread: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AttentionTarget {
    pub tab_index: usize,
    pub tab_id: usize,
    pub has_pending_perm: bool,
}

/// Round-robin attention selector starting at `active + 1`:
/// Priority 1: tabs with pending permissions (`pending_orch_perms > 0 || pending_main_perms > 0`).
/// Priority 2: tabs with `unread == true`.
pub fn next_attention_target(
    tabs: &[AttentionCandidate],
    active: usize,
) -> Option<AttentionTarget> {
    if tabs.is_empty() {
        return None;
    }
    let n = tabs.len();
    let start = (active + 1) % n;
    for offset in 0..n {
        let idx = (start + offset) % n;
        let c = &tabs[idx];
        if c.pending_orch_perms > 0 || c.pending_main_perms > 0 {
            return Some(AttentionTarget {
                tab_index: idx,
                tab_id: c.tab_id,
                has_pending_perm: true,
            });
        }
    }
    for offset in 0..n {
        let idx = (start + offset) % n;
        let c = &tabs[idx];
        if c.unread {
            return Some(AttentionTarget {
                tab_index: idx,
                tab_id: c.tab_id,
                has_pending_perm: false,
            });
        }
    }
    None
}

pub fn notifications_enabled(cfg: &Value) -> bool {
    cfg["notifications_enabled"].as_bool() != Some(false)
}

pub fn notify_min_secs(cfg: &Value) -> u64 {
    cfg["notify_min_secs"].as_u64().unwrap_or(10)
}

pub fn should_notify_attention_event(cfg: &Value, is_foreground_active: bool) -> bool {
    notifications_enabled(cfg) && !is_foreground_active
}

pub fn should_notify_turn_finished(
    cfg: &Value,
    is_foreground_active: bool,
    turn_duration: Option<Duration>,
    result_duration_ms: u64,
    had_subagents: bool,
) -> bool {
    if !notifications_enabled(cfg) || is_foreground_active {
        return false;
    }
    if had_subagents {
        return true;
    }
    let min_ms = notify_min_secs(cfg).saturating_mul(1000);
    let dur_ms = turn_duration
        .map(|d| d.as_millis() as u64)
        .unwrap_or(result_duration_ms);
    dur_ms >= min_ms
}

pub fn format_compare_summary(summaries: &[&session::TurnSummary]) -> String {
    let parts: Vec<String> = summaries
        .iter()
        .map(|sum| {
            let secs = sum.duration_ms as f64 / 1000.0;
            let name = if sum.model.trim().is_empty() {
                sum.backend.clone()
            } else {
                format!("{}:{}", sum.backend, sum.model.trim())
            };
            let cost = if sum.cost_usd > 0.0 {
                format!(" (${:.4})", sum.cost_usd)
            } else {
                String::new()
            };
            let err = if sum.is_error { " [error]" } else { "" };
            format!("{name} {secs:.1}s{cost}{err}")
        })
        .collect();
    format!("Compare: {}", parts.join(" · "))
}

pub fn max_compare_group_seq<'a>(groups: impl Iterator<Item = &'a str>) -> u64 {
    groups
        .filter_map(|g| g.strip_prefix("cmp-")?.parse::<u64>().ok())
        .max()
        .unwrap_or(0)
}

fn format_checkpoint_age(ts_secs: u64) -> String {
    if ts_secs == 0 {
        return String::new();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(ts_secs);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else {
        format!("{}h ago", diff / 3600)
    }
}

struct PendingInterview {
    tab_id: usize,
    caller_label: String,
    request: InterviewRequest,
    reply_slot: Arc<(Mutex<Option<InterviewResponse>>, Condvar)>,
    shutdown_flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

type Sender = app::Sender<Action>;

fn emitter(tx: Sender, id: usize) -> Emit {
    Arc::new(move |ev| tx.send(Action::Event(id, ev)))
}

struct Tab {
    id: usize,
    session: Session,
    log: Option<Transcript>,
    unread: bool,
    replay: Option<mpsc::Receiver<Value>>,
    /// Lines that arrived while the saved history was still loading; they go after it.
    held: Vec<Value>,
    sent: composer::SentHistory,
    models: Vec<String>,
    commands: Vec<(String, String)>,
    changes_due: Option<Instant>,
    changes_gen: u64,
    changes_running: bool,
    changes_snapshot: Option<ChangesSnapshot>,
    rss_kb: Option<u64>,
    notified_subagents: HashSet<String>,
    last_notified_turn_seq: u64,
    compare_reported_seq: Option<u64>,
}

/// Longest permission request shown in the inspector.
const MAX_PERMISSION_TEXT: usize = 16 * 1024;

/// What a permission request is for: the reason first, then always the tool and its input.
fn permission_summary(tool: &str, reason: &str, input: &Value) -> String {
    let input = match input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()),
    };
    let mut text = reason.trim().to_owned();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(tool);
    if !input.is_empty() {
        text.push_str(":\n");
        text.push_str(&input);
    }
    if text.len() > MAX_PERMISSION_TEXT {
        let mut cut = MAX_PERMISSION_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let rest = text.len() - cut;
        text.truncate(cut);
        text.push_str(&format!("\n… {rest} more bytes not shown"));
    }
    text
}

fn discard_worktree_prompt(id: &str, wt: Option<&orchestrator::WorktreeRecord>) -> String {
    let (name, path) = match wt {
        Some(w) if w.label.trim().is_empty() => (id, w.worktree_path.as_str()),
        Some(w) => (w.label.trim(), w.worktree_path.as_str()),
        None => (id, ""),
    };
    format!("Discard worktree \"{name}\" and all its uncommitted or detached changes?\n{path}")
        .trim_end()
        .to_owned()
}

/// What the inspector shows from files on disk, kept so the 3-second refresh does not rescan them.
struct InspectorScan {
    cwd: String,
    backend: String,
    cfg: Value,
    at: Instant,
    plugins_summary: String,
    mcp_names: Vec<String>,
    agents: Vec<String>,
    schemas: Vec<(String, String)>,
    context: Vec<git_ops::ContextEntry>,
}

impl InspectorScan {
    /// Changes made in the app clear the scan; this bounds how long outside edits go unseen.
    const MAX_AGE: Duration = Duration::from_secs(20);

    fn is_current(&self, cwd: &str, backend: &str, cfg: &Value, now: Instant) -> bool {
        self.cwd == cwd
            && self.backend == backend
            && now.saturating_duration_since(self.at) < Self::MAX_AGE
            && self.cfg == *cfg
    }

    fn read(cwd: &str, backend: &str, cfg: &Value) -> Self {
        let reg = plugins::PluginRegistry::discover(cwd, cfg);
        let enabled: Vec<String> = reg
            .enabled_plugins()
            .iter()
            .map(|p| p.id.clone())
            .collect();
        Self {
            cwd: cwd.into(),
            backend: backend.into(),
            cfg: cfg.clone(),
            at: Instant::now(),
            plugins_summary: if enabled.is_empty() {
                "None".to_string()
            } else {
                format!("{} ({})", enabled.len(), enabled.join(", "))
            },
            mcp_names: mcp::merged_servers_for_session(&reg, cfg)
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| v["enabled"].as_bool() == Some(true))
                .map(|(k, _)| k.clone())
                .collect(),
            agents: reg
                .all_agents(cwd)
                .into_iter()
                .map(|a| a.qualified_name)
                .collect(),
            schemas: orchestrator_schema::discover_schemas_with_cfg(cwd, &config_dir(), cfg)
                .into_iter()
                .map(|ls| (ls.slug, ls.schema.name))
                .collect(),
            context: git_ops::discover_active_context(cwd, backend, &reg),
        }
    }
}

/// Gives the message box's text back to the tab it was typed for, wherever that tab is now.
/// Does nothing when that tab has been closed.
fn store_draft(tabs: &mut [Tab], owner: Option<usize>, text: String) {
    if let Some(tab) = tabs.iter_mut().find(|t| Some(t.id) == owner) {
        tab.session.draft = text;
    }
}

impl Tab {
    fn new(id: usize, session: Session) -> Self {
        let sent = session.checkpoints.iter().map(|c| c.prompt_text.clone());
        Self {
            id,
            sent: composer::SentHistory::new(sent),
            session,
            log: None,
            unread: false,
            replay: None,
            held: vec![],
            models: vec![],
            commands: vec![],
            changes_due: None,
            changes_gen: 0,
            changes_running: false,
            changes_snapshot: None,
            rss_kb: None,
            notified_subagents: HashSet::new(),
            last_notified_turn_seq: 0,
            compare_reported_seq: None,
        }
    }

    /// Adds to the transcript, after any saved history that is still loading.
    fn show(&mut self, ev: &Value) {
        if self.replay.is_some() {
            self.held.push(ev.clone());
        } else if let Some(log) = &mut self.log {
            log.push(ev);
        }
    }

    /// Loads the rest of the saved history now instead of in the background.
    fn finish_replay(&mut self) {
        let (Some(rx), Some(log)) = (self.replay.take(), &mut self.log) else {
            return;
        };
        for ev in rx.iter().chain(self.held.drain(..)) {
            log.push(&ev);
        }
    }

    fn title(&self) -> String {
        let s = &self.session;
        if !s.title.is_empty() {
            return s
                .title
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(52)
                .collect();
        }
        Path::new(&s.cwd)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

struct Desktop {
    ui: Ui,
    tx: Sender,
    cfg: Value,
    theme: Theme,
    tabs: Vec<Tab>,
    active: usize,
    next: usize,
    closed: Vec<Value>,
    history: Vec<Value>,
    peer: Option<usize>,
    side: bool,
    memory: String,
    query: String,
    declined_hook_projects: std::collections::HashSet<String>,
    global_active: Arc<AtomicUsize>,
    interview_queue: VecDeque<PendingInterview>,
    interview_active: bool,
    compare_seq: u64,
    store: store::Store,
    /// The tab whose draft is in the message box.
    composer_tab: Option<usize>,
    inspector_scan: Option<std::rc::Rc<InspectorScan>>,
}

fn scan(tx: Sender) {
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
    fn open(&mut self, session: Session) {
        self.next += 1;
        let id = self.next;
        self.tabs.push(Tab::new(id, session));
        let idx = self.tabs.len() - 1;
        self.ensure_orchestrator(idx);
    }

    pub(crate) fn cancel_interviews_for_tab(&mut self, tab_id: usize) {
        let mut i = 0;
        while i < self.interview_queue.len() {
            if self.interview_queue[i].tab_id == tab_id {
                if let Some(item) = self.interview_queue.remove(i) {
                    let (lock, cvar) = &*item.reply_slot;
                    if let Ok(mut guard) = lock.lock() {
                        *guard = Some(InterviewResponse {
                            cancelled: true,
                            ..Default::default()
                        });
                    }
                    cvar.notify_all();
                }
            } else {
                i += 1;
            }
        }
    }

    fn drain_interviews(&mut self) {
        if self.interview_active {
            return;
        }
        self.interview_active = true;
        while let Some(item) = self.interview_queue.pop_front() {
            if item.shutdown_flag.load(Ordering::Acquire) {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            }
            if item.deadline.is_some_and(|d| Instant::now() >= d) {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        timed_out: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            }
            let Some(tab_idx) = self.tabs.iter().position(|t| t.id == item.tab_id) else {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(InterviewResponse {
                        cancelled: true,
                        ..Default::default()
                    });
                }
                cvar.notify_all();
                continue;
            };

            let tab_title = self.tabs[tab_idx].title();
            let fg_active = self.ui.window_focused && tab_idx == self.active;
            if should_notify_attention_event(&self.cfg, fg_active) {
                let _ = sys::desktop_notify(
                    &format!("Interview requested: {tab_title}"),
                    &format!("{} is waiting for your input", item.caller_label),
                );
            }
            if tab_idx != self.active {
                self.select(tab_idx);
            }
            let resp = interview_ui::show_with_deadline(
                &tab_title,
                &item.caller_label,
                &item.request,
                &self.theme,
                Some(&item.shutdown_flag),
                item.deadline,
            );
            {
                let (lock, cvar) = &*item.reply_slot;
                if let Ok(mut guard) = lock.lock() {
                    *guard = Some(resp);
                }
                cvar.notify_all();
            }
        }
        self.interview_active = false;
    }

    fn parent_ctx_for(&self, s: &Session) -> ParentContext {
        ParentContext {
            backend: s.backend.clone(),
            model: s.model.clone(),
            effort: s.effort.clone(),
            mode: s.mode.clone(),
            cwd: s.cwd.clone(),
            trusted_project: plugins::is_project_trusted(&self.cfg, &s.cwd),
            cfg: self.cfg.clone(),
            config_dir: config_dir(),
        }
    }

    fn ensure_orchestrator(&mut self, tab_idx: usize) {
        let Some(tab) = self.tabs.get(tab_idx) else {
            return;
        };
        let parent_ctx = self.parent_ctx_for(&tab.session);
        let cfg_dir = config_dir();
        let (schema_slug, loaded_schema) = match orchestrator_schema::load_schema_with_cfg(
            &tab.session.schema,
            &tab.session.cwd,
            &cfg_dir,
            &self.cfg,
        ) {
            Some(loaded) => (loaded.slug, loaded.schema),
            None => (
                orchestrator_schema::DEFAULT_SCHEMA_SLUG.to_string(),
                orchestrator_schema::default_same_model(),
            ),
        };
        // Keep the choice of a schema that only waits for the user's trust; the default stands in until then.
        let session = &self.tabs[tab_idx].session;
        let waiting = orchestrator_schema::is_untrusted_schema(&session.schema, &session.cwd, &self.cfg);
        let tab = &mut self.tabs[tab_idx];
        if !waiting {
            tab.session.schema = schema_slug.clone();
        }
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_parent_context(parent_ctx);
            orch.update_schema(schema_slug, loaded_schema);
            orch.set_budget_exceeded(tab.session.is_budget_exceeded());
        } else {
            let tab_id = tab.id;
            let tx = self.tx;
            let shutdown_slot: Arc<OnceLock<(Arc<(Mutex<bool>, Condvar)>, Arc<AtomicBool>)>> =
                Arc::new(OnceLock::new());
            let shutdown_slot_cb = Arc::clone(&shutdown_slot);
            let interview_handler: orchestrator::InterviewHandler =
                Arc::new(move |caller_label, req| {
                    let is_shutting_down = || -> bool {
                        shutdown_slot_cb.get().is_some_and(|(sig, flag)| {
                            flag.load(Ordering::Acquire)
                                || sig.0.lock().map(|g| *g).unwrap_or(false)
                        })
                    };
                    if is_shutting_down() {
                        return Ok(InterviewResponse {
                            cancelled: true,
                            ..Default::default()
                        });
                    }
                    let timeout_ms = req
                        .timeout_ms
                        .unwrap_or(orchestrator::DEFAULT_INTERVIEW_TIMEOUT_MS);
                    let deadline = if timeout_ms == 0 {
                        None
                    } else {
                        Some(Instant::now() + Duration::from_millis(timeout_ms))
                    };
                    let shutdown_flag = shutdown_slot_cb
                        .get()
                        .map(|(_, f)| Arc::clone(f))
                        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                    let reply_slot: Arc<(Mutex<Option<InterviewResponse>>, Condvar)> =
                        Arc::new((Mutex::new(None), Condvar::new()));
                    tx.send(Action::InterviewRequest {
                        tab_id,
                        caller_label: caller_label.to_string(),
                        request: req.clone(),
                        reply_slot: Arc::clone(&reply_slot),
                        shutdown_flag: Arc::clone(&shutdown_flag),
                        deadline,
                    });
                    app::awake();

                    let (lock, cvar) = &*reply_slot;
                    let mut guard = lock.lock().unwrap();
                    loop {
                        if let Some(resp) = guard.take() {
                            return Ok(resp);
                        }
                        if is_shutting_down() || shutdown_flag.load(Ordering::Acquire) {
                            return Ok(InterviewResponse {
                                cancelled: true,
                                ..Default::default()
                            });
                        }
                        let wait_dur = match deadline {
                            Some(dl) => {
                                let now = Instant::now();
                                if now >= dl {
                                    return Ok(InterviewResponse {
                                        timed_out: true,
                                        ..Default::default()
                                    });
                                }
                                (dl - now).min(Duration::from_millis(50))
                            }
                            None => Duration::from_millis(50),
                        };
                        let (next_guard, _) = cvar.wait_timeout(guard, wait_dur).unwrap();
                        guard = next_guard;
                    }
                });

            match Orchestrator::start_with_options(OrchestratorOptions {
                tab_id: tab.id,
                schema_slug,
                schema: loaded_schema,
                parent_ctx,
                parent_emit: emitter(self.tx, tab.id),
                global_active: Some(Arc::clone(&self.global_active)),
                spawner: None,
                sock_path_override: None,
                worktree_base_override: None,
                interview_handler: Some(interview_handler),
            }) {
                Ok(orch) => {
                    let _ = shutdown_slot.set((orch.shutdown_signal(), orch.shutdown_flag()));
                    orch.set_budget_exceeded(tab.session.is_budget_exceeded());
                    tab.session.orchestrator = Some(Arc::new(orch));
                }
                Err(err) => {
                    eprintln!("warning: failed to start orchestrator for tab {}: {err}", tab.id);
                }
            }
        }
    }

    fn select_schema(&mut self, slug: &str) {
        let cfg_dir = config_dir();
        let tab_cwd = self.tabs[self.active].session.cwd.clone();
        let (resolved_slug, loaded_schema) = match orchestrator_schema::load_schema_with_cfg(
            slug,
            &tab_cwd,
            &cfg_dir,
            &self.cfg,
        ) {
            Some(loaded) => (loaded.slug, loaded.schema),
            None => (
                orchestrator_schema::DEFAULT_SCHEMA_SLUG.to_string(),
                orchestrator_schema::default_same_model(),
            ),
        };
        let tab = &mut self.tabs[self.active];
        tab.session.schema = resolved_slug.clone();
        self.ui.last_schema_slug = resolved_slug.clone();
        if let Some(orch) = &tab.session.orchestrator {
            orch.update_schema(resolved_slug, loaded_schema);
            let tab_id = tab.id;
            let _ = tab.session.evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
        } else {
            self.ensure_orchestrator(self.active);
        }
        self.sync_inspector();
    }

    fn open_schemas_dialog(&mut self) {
        let tab = &self.tabs[self.active];
        let cwd = tab.session.cwd.clone();
        let active_slug = tab.session.schema.clone();
        let was_empty = trust::is_empty(&cwd);
        let chosen = orchestrator_ui::dialog_with_cfg(&self.cfg, &cwd, &active_slug, &config_dir());
        // Schemas the user just saved to the project need no question.
        if trust::absorb_own_edits(&mut self.cfg, &cwd, was_empty) {
            if let Err(e) = self.persist() {
                self.push_tab_error(self.active, &e);
            }
        }
        if let Some(chosen) = chosen {
            if orchestrator_schema::is_untrusted_schema(&chosen, &cwd, &self.cfg) {
                self.ask_project_trust(&cwd, true);
            }
            self.select_schema(&chosen);
        } else {
            self.select_schema(&active_slug);
        }
        self.inspector_scan = None;
        self.refresh();
    }

    fn schedule_changes_refresh(&mut self, tab_idx: usize, immediate: bool) {
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let target = if immediate {
                Instant::now()
            } else {
                Instant::now() + Duration::from_millis(250)
            };
            tab.changes_due = Some(target);
        }
    }

    fn drain_changes_due(&mut self) {
        let now = Instant::now();
        for tab in &mut self.tabs {
            let Some(due) = tab.changes_due else {
                continue;
            };
            // One collector per tab: a later request waits for the running one.
            if now < due || tab.changes_running {
                continue;
            }
            tab.changes_running = true;
            tab.changes_due = None;
            tab.changes_gen = tab.changes_gen.wrapping_add(1);
            let tab_id = tab.id;
            let gen = tab.changes_gen;
            let cwd = tab.session.cwd.clone();
            let attribution = tab.session.attribution.clone();
            let worktrees: Vec<(String, String, PathBuf, Option<String>)> = tab
                .session
                .orchestrator
                .as_ref()
                .map(|o| {
                    o.worktree_records()
                        .into_iter()
                        .map(|r| {
                            let label = if r.label.trim().is_empty() {
                                r.subagent_id.clone()
                            } else {
                                r.label
                            };
                            (
                                r.subagent_id,
                                label,
                                PathBuf::from(r.worktree_path),
                                r.base_oid,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let tx = self.tx;
            std::thread::spawn(move || {
                let snap =
                    inspector::collect_changes_snapshot_with_base(&cwd, &worktrees, &attribution);
                tx.send(Action::ChangesLoaded(tab_id, gen, snap));
            });
        }
    }

    fn sync_inspector(&mut self) {
        self.sync_inspector_status();
        self.sync_inspector_subagents();
        if let Some(snap) = &self.tabs[self.active].changes_snapshot {
            self.ui.inspector.set_changes(snap);
        } else {
            self.ui.inspector.set_changes(&ChangesSnapshot {
                cwd: self.tabs[self.active].session.cwd.clone(),
                refreshed_label: "Pending…".to_string(),
                ..Default::default()
            });
        }
    }

    /// Asks before stopping agents that are still working in the tabs `which` picks.
    fn confirm_stop(&self, which: impl Fn(&Tab) -> bool, quitting: bool) -> bool {
        let running: Vec<String> = self
            .tabs
            .iter()
            .filter(|t| which(t))
            .filter(|t| {
                t.session.running
                    || t.session.running_bg() > 0
                    || t.session
                        .orchestrator
                        .as_ref()
                        .is_some_and(|o| o.session_active_count() > 0)
            })
            .map(Tab::title)
            .collect();
        let Some(text) = composer::stop_prompt(&running, quitting) else {
            return true;
        };
        let verb = if quitting { "Quit" } else { "Close" };
        dialog::choice2_default(&theme::safe_dialog_text(&text), "Cancel", verb, "") == Some(1)
    }

    fn keep_draft(&mut self) {
        store_draft(&mut self.tabs, self.composer_tab, self.ui.message.value());
    }

    fn find_again(&mut self, forward: bool) -> Result<(), String> {
        if self.query.is_empty() {
            return self.handle(Action::Find);
        }
        if let Some(log) = &mut self.tabs[self.active].log {
            find_in(log, &self.query, forward);
        }
        Ok(())
    }

    fn scan_for_inspector(&mut self) -> std::rc::Rc<InspectorScan> {
        let s = &self.tabs[self.active].session;
        if let Some(scan) = &self.inspector_scan {
            if scan.is_current(&s.cwd, &s.backend, &self.cfg, Instant::now()) {
                return scan.clone();
            }
        }
        let scan = std::rc::Rc::new(InspectorScan::read(&s.cwd, &s.backend, &self.cfg));
        self.inspector_scan = Some(scan.clone());
        scan
    }

    fn sync_inspector_status(&mut self) {
        self.ui.last_schema_slug = self.tabs[self.active].session.schema.clone();
        // Opening the inspector refreshes it.
        if !self.ui.inspector_open {
            return;
        }
        let scan = self.scan_for_inspector();
        let tab = &self.tabs[self.active];
        let s = &tab.session;
        let plugins_summary = scan.plugins_summary.clone();
        let mut mcp_names = scan.mcp_names.clone();
        if s.orchestrator.is_some() && !mcp_names.iter().any(|n| n == "feather-orchestrator") {
            mcp_names.push("feather-orchestrator".to_string());
        }
        let mcp_summary = if mcp_names.is_empty() {
            "None".to_string()
        } else {
            format!("{} ({})", mcp_names.len(), mcp_names.join(", "))
        };

        let effort = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_effort["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.effort)
                .to_string()
        } else {
            s.effort.clone()
        };
        let mode = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_modes["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.mode)
                .to_string()
        } else {
            s.mode.clone()
        };

        let state_label = if tab.replay.is_some() {
            "Loading history"
        } else if s.running {
            "Running"
        } else if s.exited && s.live.is_none() {
            "Exited"
        } else if s.live.is_none() && connections::quick_warning(&s.backend, &self.cfg).is_some() {
            "Not connected"
        } else {
            "Ready"
        }
        .to_string();

        let pid = s.live.as_ref().and_then(|b| b.pids().into_iter().next());
        let schema_choices = scan.schemas.clone();

        let mut pending_permissions: Vec<PendingPermissionItem> = s
            .pending_main_perms
            .iter()
            .map(|p| {
                let summary = permission_summary(&p.tool, &p.reason, &p.input);
                PendingPermissionItem {
                    request_id: p.request_id.clone(),
                    subagent_id: None,
                    source_label: "Main".to_string(),
                    tool_name: p.tool.clone(),
                    summary,
                }
            })
            .collect();
        if let Some(o) = &s.orchestrator {
            pending_permissions.extend(o.pending_permissions().into_iter().map(|p| {
                let summary = permission_summary(&p.tool, &p.reason, &p.input);
                PendingPermissionItem {
                    request_id: p.request_id,
                    subagent_id: Some(p.subagent_id),
                    source_label: p.subagent_label,
                    tool_name: p.tool,
                    summary,
                }
            }));
        }

        let eff_budget = s.effective_budget(&self.cfg);
        let checkpoints: Vec<CheckpointListItem> = s
            .checkpoints
            .iter()
            .map(|cp| CheckpointListItem {
                turn_index: cp.turn_index,
                label: cp.label.clone(),
                timestamp_label: format_checkpoint_age(cp.timestamp_secs),
                has_storage: cp.storage.is_usable(),
            })
            .collect();
        let context_entries = scan.context.clone();

        let data = InspectorStatusData {
            backend: s.backend.clone(),
            model: s.model.clone(),
            effort,
            mode,
            plugin_agent: s.agent.clone(),
            schema_slug: s.schema.clone(),
            live_locked: s.live.is_some(),
            backend_choices: ui::backend_choices_for(&s.backend, &self.cfg),
            model_choices: ui::model_list_for(tab, &self.cfg),
            effort_choices: ui::effort_choices_for(s, &s.model),
            mode_choices: ui::mode_choices_for(s),
            agent_choices: scan.agents.clone(),
            schema_choices,
            state_label,
            native_session_id: s.resume.clone(),
            pid,
            rss_kb: if pid.is_some() { tab.rss_kb } else { None },
            input_tokens: s.input_tokens.saturating_add(s.subagent_input_tokens),
            output_tokens: s.output_tokens.saturating_add(s.subagent_output_tokens),
            billed_tokens: s.total_billed_tokens(),
            cache_read_tokens: s.cache_read_tokens,
            cache_write_tokens: s.cache_write_tokens,
            total_cost_usd: s.total_cost_usd(),
            last_duration_ms: s.last_duration_ms,
            rate_limits_summary: s.rate_limits_summary.clone(),
            budget_warn_cost: eff_budget.warn_cost_usd,
            budget_max_cost: eff_budget.max_cost_usd,
            budget_warn_tokens: eff_budget.warn_tokens,
            budget_max_tokens: eff_budget.max_tokens,
            budget_warned: s.budget.warned,
            budget_exceeded: s.is_budget_exceeded(),
            budget_unpriced: s.unpriced_backends(),
            plugins_summary,
            mcp_summary,
            pending_permissions,
            checkpoints,
            context_entries,
        };
        self.ui.inspector.set_status(&data);
    }

    fn sync_inspector_subagents(&mut self) {
        if !self.ui.inspector_open {
            return;
        }
        let s = &self.tabs[self.active].session;
        let mut items: Vec<SubagentListItem> = Vec::new();
        let (usage_summary, slot_usage) = if let Some(orch) = &s.orchestrator {
            let (_slug, schema) = orch.schema_snapshot();
            let global = orch.global_active_count();
            let session_active = orch.session_active_count();
            let cap_str = if schema.concurrent_cap_enabled {
                format!("{global}/{}", schema.concurrent_cap)
            } else {
                format!("{global} (cap disabled)")
            };
            let usage = format!(
                "Cap: {cap_str} · Session: {session_active}/{}",
                schema.session_limit.max(1)
            );
            let slots: Vec<(String, usize, usize)> = orch
                .active_slot_counts()
                .into_iter()
                .map(|su| (su.slot_id, su.active, su.limit))
                .collect();
            for snap in orch.subagent_snapshots() {
                let transcript = if snap.live_lines.is_empty() {
                    snap.output.clone()
                } else {
                    snap.live_lines.join("\n")
                };
                items.push(SubagentListItem {
                    id: snap.id,
                    slot_id: snap.slot_id,
                    label: snap.label,
                    status: snap.status,
                    backend: snap.backend,
                    model: snap.model,
                    tool_count: snap.tool_count,
                    is_native: false,
                    cwd: snap.cwd,
                    worktree_path: snap.worktree_path,
                    transcript,
                    output: snap.output,
                    error: snap.error,
                    duration_ms: snap.duration_ms,
                    files_touched: snap.files_touched,
                });
            }
            (usage, slots)
        } else {
            ("Cap: — · Session: —".to_string(), Vec::new())
        };

        for trace in s.native_subagent_list() {
            items.push(SubagentListItem {
                id: trace.tool_use_id.clone(),
                slot_id: trace.subagent_type.clone(),
                label: trace.label.clone(),
                status: trace.status.clone(),
                backend: s.backend.clone(),
                model: if trace.model.is_empty() {
                    s.model.clone()
                } else {
                    trace.model.clone()
                },
                tool_count: trace.tool_count,
                is_native: true,
                cwd: s.cwd.clone(),
                worktree_path: None,
                transcript: trace.transcript.clone(),
                output: trace.output.clone(),
                error: trace.error.clone(),
                duration_ms: trace.duration_ms,
                files_touched: trace.files_touched.clone(),
            });
        }

        let data = SubagentsViewData {
            context: self.tabs[self.active].id.to_string(),
            usage_summary,
            slot_usage,
            items,
        };
        self.ui.inspector.set_subagents(&data);
    }

    fn ensure_tab_log(&mut self, i: usize) {
        let Some(tab) = self.tabs.get_mut(i) else {
            return;
        };
        if tab.log.is_some() {
            return;
        }
        self.ui.window.begin();
        let mut log = Transcript::new(0, 0, 400, 300);
        self.ui.window.end();
        log.apply_theme(&self.theme);
        if i != self.active && self.peer != Some(tab.id) {
            log.display.hide();
        }
        let id = tab.id;
        let tx = self.tx;
        let mut files = ui::file_drop(tx);
        log.display.handle(move |view, e| {
            if files(e) {
                return true;
            }
            if e == fltk::enums::Event::Released
                && app::event_button() == 1
                && app::event_is_click()
            {
                let (x, y) = app::event_coords();
                let pos = view.xy_to_position(x, y, fltk::text::PositionType::Character);
                tx.send(Action::TranscriptClick(id, pos));
            }
            if e == fltk::enums::Event::Push {
                tx.send(Action::Tab(id));
            }
            false
        });
        tab.log = Some(log);
        self.start_replay(i);
    }

    fn push_tab_error(&mut self, idx: usize, err: &str) {
        if idx >= self.tabs.len() {
            return;
        }
        self.ensure_tab_log(idx);
        self.tabs[idx].show(&json!({"kind":"error","text":err}));
    }

    fn select(&mut self, i: usize) {
        self.keep_draft();
        if let Some(log) = self.tabs[self.active].log.as_mut() {
            log.display.hide();
        }
        let previous = self.tabs[self.active].id;
        let next = self.tabs[i].id;
        if self.peer == Some(next) {
            self.peer = Some(previous);
        } else if self.ui.right == Some(previous) {
            self.ui.right = Some(next);
        }
        self.active = i;
        self.tabs[i].unread = false;
        self.ensure_tab_log(i);
        self.tabs[i].log.as_mut().unwrap().display.show();
        self.ui.set_edit_mode(false);
        self.ui.load(&self.tabs[i], &self.cfg);
        self.composer_tab = Some(self.tabs[i].id);
        self.ui.message.take_focus().ok();
        self.schedule_changes_refresh(i, false);
        self.refresh();
    }

    /// Loads a tab's saved conversation into its new, empty transcript.
    fn start_replay(&mut self, i: usize) {
        let tab = &mut self.tabs[i];
        let s = &tab.session;
        if !s.history_path.is_empty() || !s.resume.is_empty() {
            let backend = s.backend.clone();
            let path = s.history_path.clone();
            let resume = s.resume.clone();
            // Backpressure prevents a large replay from filling the global UI queue.
            let (sender, receiver) = mpsc::sync_channel(32);
            tab.replay = Some(receiver);
            std::thread::spawn(move || {
                let path = if path.is_empty() {
                    history::find_for_backend(&backend, &resume)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    path
                };
                if path.is_empty() {
                    let _ = sender.send(json!({
                        "kind": "note",
                        "text": format!("Next message resumes {backend} thread {resume}")
                    }));
                    app::awake();
                    return;
                }
                let result = history::replay_for_backend(&backend, &path, &|ev| {
                    if sender.send(ev).is_ok() {
                        app::awake();
                    }
                });
                if let Err(e) = result {
                    let _ = sender.send(json!({"kind":"error","text":e}));
                }
                app::awake();
            });
        }
    }

    fn replay_pending(&mut self) {
        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            let (Some(rx), Some(log)) = (&tab.replay, &mut tab.log) else {
                continue;
            };
            for n in 0..64 {
                match rx.try_recv() {
                    Ok(ev) => log.push(&ev),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        tab.replay = None;
                        for ev in tab.held.drain(..) {
                            log.push(&ev);
                        }
                        log.scroll_to_end();
                        if tab.session.backend != "claude"
                            && tab.session.resume.is_empty()
                            && session::is_claude_transcript_path(&tab.session.history_path)
                        {
                            log.push(&json!({"kind":"note","text":"This Claude transcript is for reference. Your next message starts a new conversation."}));
                        }
                        if idx == self.active {
                            self.ui.status(tab, &self.memory, &self.cfg);
                        }
                        break;
                    }
                }
                if n == 63 {
                    app::awake();
                }
            }
        }
    }

    fn update_attention_counts(&mut self) {
        let mut perms = 0usize;
        let mut unread = 0usize;
        for (idx, t) in self.tabs.iter().enumerate() {
            let tab_perms = t.session.pending_main_perms.len()
                + t.session
                    .orchestrator
                    .as_ref()
                    .map_or(0, |o| o.pending_permissions().len());
            perms += tab_perms;
            if t.unread && idx != self.active {
                unread += 1;
            }
        }
        self.ui.attention_perms = perms;
        self.ui.attention_unread = unread;
    }

    fn refresh(&mut self) {
        self.update_attention_counts();
        self.ui.layout(
            &mut self.tabs,
            self.active,
            self.peer,
            self.side,
            &self.theme,
        );
        self.filter(false);
        self.ui.status(&self.tabs[self.active], &self.memory, &self.cfg);
        self.sync_inspector();
    }

    fn save_state(&mut self) -> Result<(), String> {
        self.tabs[self.active].session.draft = self.ui.message.value();
        let tabs: Vec<_> = self.tabs.iter().map(|t| t.session.snapshot()).collect();
        let peer = self
            .peer
            .and_then(|id| self.tabs.iter().position(|t| t.id == id));
        let state = json!({"v":1,"peer":peer,"rightActive":self.ui.right==Some(self.tabs[self.active].id),"panes":[{"active":self.active,"tabs":tabs}],"closed":self.closed,"sidebar":self.side,"inspector":self.ui.inspector_open});
        self.store.save_state(&state)
    }

    fn capture(&mut self) -> Result<(), String> {
        let tab = &mut self.tabs[self.active];
        let s = &mut tab.session;
        s.draft = self.ui.message.value();
        if s.live.is_none() {
            s.cwd = self.ui.cwd.value();
            s.agent = self
                .ui
                .agent
                .value()
                .filter(|v| v != "Default agent")
                .unwrap_or_default();
        }
        let model = self.ui.model.value().unwrap_or_default();
        let model = if model == "Default" { "" } else { model.trim() };
        if s.model != model {
            s.set_model(model)?;
            s.set_effort("")?;
            self.ui.update_efforts(s);
        }
        if let Some(mode) = self.ui.mode_value().map(str::to_owned) {
            if s.mode != mode {
                s.set_mode(&mode)?;
            }
        }
        Ok(())
    }

    fn maybe_emit_compare_summary(&mut self, tab_idx: usize) {
        let Some(group) = self
            .tabs
            .get(tab_idx)
            .and_then(|t| t.session.compare_group.clone())
        else {
            return;
        };
        let members: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group.as_str()))
            .map(|(idx, _)| idx)
            .collect();
        if members.len() < 2 {
            return;
        }
        if !members.iter().all(|&m| {
            !self.tabs[m].session.running && self.tabs[m].session.last_turn_summary.is_some()
        }) {
            return;
        }
        let round_seq = members
            .iter()
            .filter_map(|&m| {
                self.tabs[m]
                    .session
                    .last_turn_summary
                    .as_ref()
                    .map(|s| s.completed_seq)
            })
            .max()
            .unwrap_or(0);
        if round_seq == 0
            || members
                .iter()
                .all(|&m| self.tabs[m].compare_reported_seq == Some(round_seq))
        {
            return;
        }
        let summaries: Vec<&session::TurnSummary> = members
            .iter()
            .filter_map(|&m| self.tabs[m].session.last_turn_summary.as_ref())
            .collect();
        let note_text = format_compare_summary(&summaries);
        for &m in &members {
            self.tabs[m].compare_reported_seq = Some(round_seq);
            self.ensure_tab_log(m);
            self.tabs[m].show(&json!({"kind": "note", "text": &note_text}));
        }
    }

    /// Asks before files are restored, naming those that change.
    fn confirm_restore(&self, tab_idx: usize, title: &str, storage: &checkpoint::CheckpointStorage) -> Result<bool, String> {
        self.check_shared_files(tab_idx, storage)?;
        let mut text = format!("{title}\n\n{}", checkpoint::preview_restore(storage)?.text());
        if self.tabs[tab_idx].session.busy() {
            text.push_str("\n\nThe agent is still working and will be stopped. It may change more files until then.");
        }
        Ok(dialog::choice2_default(&theme::safe_dialog_text(&text), "Cancel", "Rewind", "") == Some(1))
    }

    /// Fails while another chat works on the files of `storage`.
    fn check_shared_files(&self, tab_idx: usize, storage: &checkpoint::CheckpointStorage) -> Result<(), String> {
        match self.tabs.iter().enumerate().find(|(i, t)| {
            *i != tab_idx && t.session.busy() && storage.shares_files(&t.session.cwd)
        }) {
            Some((_, t)) => Err(format!(
                "Another chat is working in the same folder: {}. Stop it or let it finish, then rewind.",
                t.title()
            )),
            None => Ok(()),
        }
    }

    /// Stops the tab's agents and restores files. Returns what happened to them, for the transcript.
    fn restore_files(&mut self, tab_idx: usize, storage: &checkpoint::CheckpointStorage) -> Result<String, String> {
        self.check_shared_files(tab_idx, storage)?;
        let result = self.tabs[tab_idx].session.stop_and_wait().and_then(|left| {
            let session = &mut self.tabs[tab_idx].session;
            match checkpoint::restore(storage) {
                Ok(report) => {
                    session.rewind_undo = report.undo.clone().or(session.rewind_undo.take());
                    let mut note = report.text();
                    if left > 0 {
                        note.push_str(&format!("\nStill running, started by the agent: {left} background processes."));
                    }
                    Ok(note)
                }
                Err(e) => {
                    session.rewind_undo = e.undo.or(session.rewind_undo.take());
                    Err(e.message)
                }
            }
        });
        if result.is_err() {
            // The agent was stopped, and queued messages went back into the draft.
            if tab_idx == self.active {
                self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
            }
            self.schedule_changes_refresh(tab_idx, true);
            self.refresh();
        }
        result
    }

    /// Puts back the files from before the last rewind of a tab. The conversation stays as it is.
    fn undo_rewind(&mut self, tab_idx: usize) -> Result<(), String> {
        let Some(storage) = self.tabs[tab_idx].session.rewind_undo.clone() else {
            return Err("There is no rewind to undo.".into());
        };
        let title = "Put back the files from before the last rewind?\n\nThe conversation stays as it is.";
        if !self.confirm_restore(tab_idx, title, &storage)? {
            return Ok(());
        }
        if tab_idx == self.active {
            self.tabs[tab_idx].session.draft = self.ui.message.value();
        }
        let files_note = self.restore_files(tab_idx, &storage)?;
        if tab_idx == self.active {
            self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
        }
        self.ensure_tab_log(tab_idx);
        self.tabs[tab_idx].show(&json!({"kind": "note", "text": format!("Undid the last rewind of files. {files_note}")}));
        self.schedule_changes_refresh(tab_idx, true);
        self.drain_changes_due();
        self.refresh();
        Ok(())
    }

    fn rewind_tab_to_turn(
        &mut self,
        tab_idx: usize,
        turn_index: usize,
    ) -> Result<(), String> {
        let Some(cp) = self
            .tabs
            .get(tab_idx)
            .and_then(|t| t.session.find_checkpoint(turn_index).cloned())
        else {
            return Err(format!("Checkpoint for Turn {turn_index} not found."));
        };
        let title = format!("Rewind to before Turn {}?\n\n{}", cp.turn_index, cp.label);
        if !self.confirm_restore(tab_idx, &title, &cp.storage)? {
            return Ok(());
        }
        if tab_idx == self.active {
            self.tabs[tab_idx].session.draft = self.ui.message.value();
        }
        let files_note = self.restore_files(tab_idx, &cp.storage)?;
        self.ensure_tab_log(tab_idx);
        let summary = if let Some(log) = &mut self.tabs[tab_idx].log {
            log.truncate_blocks(cp.transcript_blocks);
            if cp.turn_index > 1 {
                log.export_blocks_summary(4000)
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        self.tabs[tab_idx]
            .session
            .rewind_to_checkpoint(cp.turn_index, summary);
        if tab_idx == self.active {
            self.ui.message.set_value(&self.tabs[tab_idx].session.draft);
            self.ui.message.take_focus().ok();
        }
        self.tabs[tab_idx].show(&json!({
            "kind": "note",
            "text": format!("Rewound to before Turn {}. {files_note}", cp.turn_index),
        }));
        self.schedule_changes_refresh(tab_idx, true);
        self.drain_changes_due();
        self.refresh();
        Ok(())
    }

    /// Asks about project content that is not trusted yet; `again` also asks if the user declined it before.
    fn ask_project_trust(&mut self, cwd: &str, again: bool) {
        if again {
            self.declined_hook_projects.remove(cwd);
        }
        if plugins_ui::ask_project_trust(cwd, &mut self.cfg, &mut self.declined_hook_projects) {
            self.inspector_scan = None;
            if let Err(e) = self.persist() {
                self.push_tab_error(self.active, &e);
            }
        }
    }

    fn dispatch_prompt_to_targets(&mut self, target_indices: &[usize]) -> Result<(), String> {
        if target_indices.is_empty() {
            return Ok(());
        }
        let active_idx = self.active;
        let draft = self.tabs[active_idx].session.draft.clone();
        let attachments = self.tabs[active_idx].session.attachments.clone();
        if draft.trim().is_empty() && attachments.is_empty() {
            return Ok(());
        }

        if target_indices.len() == 1 && target_indices[0] == active_idx {
            if self.tabs[active_idx].replay.is_some() {
                return Err("Transcript is still loading".into());
            }
            let cwd = self.tabs[active_idx].session.cwd.clone();
            self.ask_project_trust(&cwd, false);
            self.ensure_orchestrator(active_idx);
            self.ensure_tab_log(active_idx);
            let tab = &mut self.tabs[active_idx];
            let s = &mut tab.session;
            let result = s.send(&self.cfg, emitter(self.tx, tab.id));
            if result.is_ok() {
                s.draft = tab.sent.sent(&draft);
            }
            self.ui.set_edit_mode(false);
            self.ui.message.set_value(&s.draft);
            self.ui.message.take_focus().ok();
            self.ui.lock_options(s.live.is_some());
            if let Err(e) = result {
                self.push_tab_error(active_idx, &e);
            }
            return Ok(());
        }

        // Clear stale summaries on all targets (and any compare_group members) before broadcasting.
        for &idx in target_indices {
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.session.last_turn_summary = None;
                tab.compare_reported_seq = None;
            }
        }
        let mut checked_cwds = HashSet::new();
        let mut any_sent = false;
        for &idx in target_indices {
            if idx >= self.tabs.len() {
                continue;
            }
            if self.tabs[idx].replay.is_some() {
                self.push_tab_error(idx, "Transcript is still loading");
                continue;
            }
            let cwd = self.tabs[idx].session.cwd.clone();
            if checked_cwds.insert(cwd.clone()) {
                self.ask_project_trust(&cwd, false);
            }
            self.ensure_orchestrator(idx);
            self.ensure_tab_log(idx);
            // The saved conversation has to be in place before the new message goes below it.
            self.tabs[idx].finish_replay();
            let tab_id = self.tabs[idx].id;
            let res = composer::send_copy(
                &mut self.tabs[idx].session,
                &draft,
                &attachments,
                &self.cfg,
                emitter(self.tx, tab_id),
            );
            match res {
                Ok(()) => {
                    any_sent = true;
                    if idx != active_idx {
                        self.tabs[idx].sent.push(&draft);
                    }
                }
                Err(e) => self.push_tab_error(idx, &e),
            }
        }
        if any_sent {
            let tab = &mut self.tabs[active_idx];
            tab.session.draft = tab.sent.sent(&draft);
            tab.session.attachments.clear();
            self.ui.set_edit_mode(false);
        }
        self.ui.message.set_value(&self.tabs[active_idx].session.draft);
        self.ui.message.take_focus().ok();
        self.ui.lock_options(self.tabs[active_idx].session.live.is_some());
        Ok(())
    }

    fn open_compare_dialog(&mut self) {
        let mut entries = vec![
            palette::Entry {
                title: "Claude + Codex".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:claude+codex".into(),
            },
            palette::Entry {
                title: "Claude Opus + Claude Sonnet".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:opus+sonnet".into(),
            },
            palette::Entry {
                title: "Claude + Gemini".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:claude+gemini".into(),
            },
            palette::Entry {
                title: "Claude + Antigravity".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:claude+antigravity".into(),
            },
            palette::Entry {
                title: "Codex + Gemini".into(),
                group: "compare".into(),
                shortcut: "Side-by-side".into(),
                tag: "cmp:codex+gemini".into(),
            },
        ];
        if self.peer.is_some() {
            entries.push(palette::Entry {
                title: "Link current split panes".into(),
                group: "compare".into(),
                shortcut: "Use open split".into(),
                tag: "cmp:link-split".into(),
            });
        }
        let Some(tag) = palette::pick("Compare in parallel", &entries, &self.theme) else {
            return;
        };
        self.compare_seq += 1;
        let group_id = format!("cmp-{}", self.compare_seq);
        if tag == "cmp:link-split" {
            if let Some(peer_id) = self.peer {
                if let Some(peer_idx) = self.tabs.iter().position(|t| t.id == peer_id) {
                    let active_idx = self.active;
                    self.tabs[active_idx].session.compare_group = Some(group_id.clone());
                    self.tabs[active_idx].session.broadcast = true;
                    self.tabs[peer_idx].session.compare_group = Some(group_id);
                    self.tabs[peer_idx].session.broadcast = true;
                    self.ensure_tab_log(active_idx);
                    self.ensure_tab_log(peer_idx);
                    self.refresh();
                }
            }
            return;
        }
        let (b1, m1, b2, m2) = match tag.as_str() {
            "cmp:claude+codex" => ("claude", "", "codex", ""),
            "cmp:opus+sonnet" => ("claude", "opus", "claude", "sonnet"),
            "cmp:claude+gemini" => ("claude", "", "gemini", ""),
            "cmp:claude+antigravity" => ("claude", "", "antigravity", ""),
            "cmp:codex+gemini" => ("codex", "", "gemini", ""),
            _ => return,
        };
        let cwd = self.tabs[self.active].session.cwd.clone();
        let make_session = |backend: &str, model: &str| {
            let mut s = Session::new(&self.cfg);
            s.switch_backend(backend, &self.cfg);
            s.cwd = cwd.clone();
            if !model.is_empty() {
                s.model = model.to_string();
            }
            s.compare_group = Some(group_id.clone());
            s.broadcast = true;
            s.title = if model.is_empty() {
                format!("Compare · {backend}")
            } else {
                format!("Compare · {backend}:{model}")
            };
            s
        };
        let s1 = make_session(b1, m1);
        let s2 = make_session(b2, m2);
        self.open(s1);
        let idx1 = self.tabs.len() - 1;
        self.open(s2);
        let idx2 = self.tabs.len() - 1;
        self.ensure_tab_log(idx1);
        self.ensure_tab_log(idx2);
        let id2 = self.tabs[idx2].id;
        self.select(idx1);
        self.peer = Some(id2);
        self.ui.right = Some(id2);
        self.refresh();
    }

    fn event(&mut self, id: usize, ev: Value) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let kind = ev["kind"].as_str().unwrap_or("");
        if !self.tabs[i].session.accepts(&ev) {
            return;
        }
        if !matches!(
            kind,
            "orch_subagent" | "orch_event" | "orch_permission" | "orch_permission_resolved"
        ) {
            if kind == "user" {
                if let Some(turn_idx) = ev.get("turn_index").and_then(Value::as_u64) {
                    let blocks = self.tabs[i].log.as_ref().map_or(0, |l| l.block_count());
                    self.tabs[i]
                        .session
                        .finalize_checkpoint_blocks(turn_idx as usize, blocks);
                }
            }
            self.tabs[i].show(&ev);
        }
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        // Only terminal events can restore queued turns. Include any typing since the last send.
        let terminal = matches!(kind, "state" | "result");
        if terminal && i == self.active {
            s.draft = self.ui.message.value();
        }
        let queued = s.queue.len();
        s.event(&ev, &self.cfg, emitter(self.tx, id));
        if kind == "commands" {
            tab.models = ev["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().or(m["value"].as_str()).map(String::from))
                .collect();
            tab.commands = ev["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    let name = c["name"].as_str().or_else(|| c.as_str())?;
                    let desc = c["description"].as_str().unwrap_or("");
                    Some((name.to_owned(), desc.to_owned()))
                })
                .collect();
            let should_persist = if !tab.models.is_empty() {
                connections::store_models(&mut self.cfg, &tab.session.backend, &tab.models);
                true
            } else {
                false
            };
            if i == self.active {
                self.ui.update_models(tab, &self.cfg);
                self.ui.update_efforts(&tab.session);
                self.sync_inspector_status();
            }
            if should_persist {
                let _ = self.persist();
            }
            return;
        }
        if kind == "limits" {
            if i == self.active {
                self.sync_inspector_status();
            }
            return;
        }
        if kind == "orch_subagent" {
            let sub_id = ev["subagent"]["id"].as_str().unwrap_or("").to_string();
            let sub_label = ev["subagent"]["label"].as_str().unwrap_or(&sub_id).to_string();
            let sub_status = ev["subagent"]["status"].as_str().unwrap_or("");
            if matches!(sub_status, "completed" | "failed" | "stopped" | "exited") {
                self.schedule_changes_refresh(i, false);
            }
            if matches!(sub_status, "completed" | "failed")
                && !sub_id.is_empty()
                && self.tabs[i].notified_subagents.insert(sub_id)
            {
                let fg_active = self.ui.window_focused && i == self.active;
                if should_notify_attention_event(&self.cfg, fg_active) {
                    let title = self.tabs[i].title();
                    let _ = sys::desktop_notify(
                        &format!("Subagent {sub_status}: {title}"),
                        &sub_label,
                    );
                }
            }
            if i == self.active {
                self.sync_inspector_subagents();
                self.sync_inspector_status();
            }
            return;
        }
        if kind == "orch_event" {
            let sub_kind = ev["event"]["kind"].as_str().unwrap_or("");
            if sub_kind == "tool_result" {
                self.schedule_changes_refresh(i, false);
            }
            if i == self.active {
                let is_sub_tab = self.ui.inspector_open
                    && self.ui.inspector.active_tab() == InspectorTab::Subagents;
                if is_sub_tab || sub_kind != "delta" {
                    self.sync_inspector_subagents();
                }
                if sub_kind == "result" {
                    self.sync_inspector_status();
                }
            }
            return;
        }
        if matches!(kind, "orch_permission" | "orch_permission_resolved") {
            if kind == "orch_permission" {
                let fg_active = self.ui.window_focused && i == self.active;
                if should_notify_attention_event(&self.cfg, fg_active) {
                    let title = self.tabs[i].title();
                    let tool = ev["permission"]["tool"].as_str().unwrap_or("tool");
                    let who = ev["permission"]["subagent_label"]
                        .as_str()
                        .unwrap_or("Subagent");
                    let _ = sys::desktop_notify(
                        &format!("Subagent permission: {title}"),
                        &format!("{who} wants to run {tool}"),
                    );
                }
            }
            self.refresh();
            return;
        }
        if matches!(kind, "tool_result" | "result") {
            self.schedule_changes_refresh(i, false);
        }
        if kind == "tool_result"
            && i == self.active
            && (ev
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty())
                || !self.tabs[i].session.native_subagents.is_empty())
        {
            self.sync_inspector_subagents();
        }
        if matches!(kind, "delta" | "block" | "tool") {
            let has_parent = ev
                .get("parent")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty());
            let is_agent_tool =
                kind == "tool" && matches!(ev["name"].as_str(), Some("Agent" | "Task"));
            if i == self.active && (has_parent || is_agent_tool) {
                let is_sub_tab = self.ui.inspector_open
                    && self.ui.inspector.active_tab() == InspectorTab::Subagents;
                if is_sub_tab || kind != "delta" {
                    self.sync_inspector_subagents();
                }
            }
        }
        if kind == "task" && ev["op"].as_str() == Some("end") {
            self.schedule_changes_refresh(i, false);
        }
        let title = self.tabs[i].title();
        if kind == "permission" {
            let tool = ev["tool"].as_str().unwrap_or("tool");
            let reason = ev["reason"].as_str().unwrap_or("");
            if i != self.active {
                self.tabs[i].session.queue_main_permission(&ev);
                self.tabs[i].unread = true;
                if should_notify_attention_event(&self.cfg, false) {
                    let body = if reason.trim().is_empty() {
                        format!("{tool} requires approval")
                    } else {
                        format!("{tool}: {reason}")
                    };
                    let _ = sys::desktop_notify(&format!("Permission needed: {title}"), &body);
                }
                self.refresh();
                return;
            }
            if !self.ui.window_focused && notifications_enabled(&self.cfg) {
                let body = if reason.trim().is_empty() {
                    format!("{tool} requires approval")
                } else {
                    format!("{tool}: {reason}")
                };
                let _ = sys::desktop_notify(&format!("Permission needed: {title}"), &body);
            }
            let decision = theme::permission_dialog(
                &title,
                tool,
                reason,
                &ev["input"],
                &self.theme,
            );
            if let Some(b) = &self.tabs[i].session.live {
                if let Err(e) = b.respond(ev["request_id"].as_str().unwrap_or(""), decision) {
                    dialog::alert_default(&theme::safe_dialog_text(&e))
                }
            }
        }
        if i == self.active
            && matches!(self.tabs[i].session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "effort" | "state")
        {
            self.ui.update_efforts(&self.tabs[i].session);
        }
        if i == self.active
            && matches!(self.tabs[i].session.backend.as_str(), "acp" | "antigravity")
            && matches!(kind, "modes" | "mode_changed" | "init" | "state")
        {
            self.ui.update_modes(&self.tabs[i].session);
        }
        if kind == "result"
            || (kind == "state"
                && ev["state"].as_str() == Some("idle")
                && ev.get("program").is_none())
        {
            if let Some(summary) = self.tabs[i].session.last_turn_summary.clone() {
                if summary.completed_seq != self.tabs[i].last_notified_turn_seq {
                    self.tabs[i].last_notified_turn_seq = summary.completed_seq;
                    let had_subagents = !self.tabs[i].session.native_subagents.is_empty()
                        || self.tabs[i]
                            .session
                            .orchestrator
                            .as_ref()
                            .is_some_and(|o| !o.subagent_snapshots().is_empty());
                    let fg_active = self.ui.window_focused && i == self.active;
                    if should_notify_turn_finished(
                        &self.cfg,
                        fg_active,
                        self.tabs[i].session.last_turn_duration,
                        summary.duration_ms,
                        had_subagents,
                    ) {
                        let secs = summary.duration_ms as f64 / 1000.0;
                        let _ = sys::desktop_notify(
                            &format!("Finished: {title}"),
                            &format!("{} completed in {secs:.1}s", summary.backend),
                        );
                    }
                }
            }
            self.maybe_emit_compare_summary(i);
        }
        if matches!(
            kind,
            "state"
                | "result"
                | "init"
                | "user"
                | "error"
                | "effort"
                | "modes"
                | "mode_changed"
                | "task"
                | "tasks"
                | "permission_cancelled"
        ) {
            if kind == "state" && ev["state"] == "exited" {
                self.tabs[i].rss_kb = None;
            }
            if i != self.active && matches!(kind, "result" | "error") {
                self.tabs[i].unread = true;
            }
            if i == self.active {
                if terminal
                    && (queued > self.tabs[i].session.queue.len() || ev["unsent"] == true)
                {
                    self.ui.message.set_value(&self.tabs[i].session.draft);
                }
                self.ui.lock_options(self.tabs[i].session.live.is_some());
            }
            self.refresh();
        }
    }

    fn handle(&mut self, a: Action) -> Result<(), String> {
        match a {
            Action::TranscriptClick(id, pos) => {
                let mut load_lane: Option<(String, String)> = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if let Some(log) = &mut tab.log {
                        if let transcript::ClickAction::LoadSubagent(tool_use_id) =
                            log.click(pos, &tab.session.cwd)?
                        {
                            let path = if !tab.session.history_path.is_empty() {
                                tab.session.history_path.clone()
                            } else if !tab.session.resume.is_empty() {
                                history::find_for_backend(&tab.session.backend, &tab.session.resume)
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            if !path.is_empty() {
                                load_lane = Some((path, tool_use_id));
                            }
                        }
                    }
                }
                if let Some((path, tool_use_id)) = load_lane {
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let _ = history::replay_subagents(&path, Some(&tool_use_id), &|mut ev| {
                            ev["replay"] = json!(true);
                            tx.send(Action::Event(id, ev));
                        });
                    });
                }
                return Ok(());
            }
            Action::InterviewRequest {
                tab_id,
                caller_label,
                request,
                reply_slot,
                shutdown_flag,
                deadline,
            } => {
                self.interview_queue.push_back(PendingInterview {
                    tab_id,
                    caller_label,
                    request,
                    reply_slot,
                    shutdown_flag,
                    deadline,
                });
                self.drain_interviews();
                return Ok(());
            }
            Action::WindowFocus(focused) => {
                self.ui.window_focused = focused;
                return Ok(());
            }
            Action::AtFileComplete => {
                let text = self.ui.message.value();
                let pos = (self.ui.message.position().max(0) as usize).min(text.len());
                let cwd = self.tabs[self.active].session.cwd.clone();
                let token = files::extract_at_token(&text, pos);
                let initial_query = token.as_ref().map(|(_, _, q)| q.as_str()).unwrap_or("");
                if let Some(chosen) = files::pick_file(&cwd, initial_query, &self.theme) {
                    let mention = format!("{} ", files::format_at_mention(&chosen));
                    let (replace_start, replace_end) =
                        token.map(|(s, e, _)| (s, e)).unwrap_or((pos, pos));
                    let mut new_text = String::with_capacity(text.len() + mention.len());
                    new_text.push_str(&text[..replace_start]);
                    new_text.push_str(&mention);
                    new_text.push_str(&text[replace_end..]);
                    let new_cursor = (replace_start + mention.len()) as i32;
                    self.ui.message.set_value(&new_text);
                    let _ = self.ui.message.set_position(new_cursor);
                    self.tabs[self.active].session.draft = new_text;
                    if self.ui.compose_height_changed(&self.theme) {
                        self.ui.layout(
                            &mut self.tabs,
                            self.active,
                            self.peer,
                            self.side,
                            &self.theme,
                        );
                    }
                }
                self.ui.message.take_focus().ok();
                return Ok(());
            }
            Action::TabNumber(n) => {
                if let Some(id) = n.checked_sub(1).and_then(|i| self.tabs.get(i)).map(|t| t.id) {
                    return self.handle(Action::Tab(id));
                }
                return Ok(());
            }
            Action::FindAgain(forward) => return self.find_again(forward),
            Action::Recall(older, pos) => {
                if self.ui.message.position() != pos || self.ui.message.mark() != pos {
                    return Ok(());
                }
                let current = self.ui.message.value();
                let tab = &mut self.tabs[self.active];
                if let Some(text) = tab.sent.step(older, &current) {
                    // Stay on the first row going up, so the next Up goes on to an older message.
                    let caret = if older {
                        text.find('\n').unwrap_or(text.len())
                    } else {
                        text.len()
                    };
                    self.ui.message.set_value(&text);
                    let _ = self.ui.message.set_position(caret as i32);
                    tab.session.draft = text;
                    return self.handle(Action::ComposeChanged);
                }
                return Ok(());
            }
            Action::JumpAttention => {
                let candidates: Vec<AttentionCandidate> = self
                    .tabs
                    .iter()
                    .map(|t| AttentionCandidate {
                        tab_id: t.id,
                        pending_orch_perms: t
                            .session
                            .orchestrator
                            .as_ref()
                            .map_or(0, |o| o.pending_permissions().len()),
                        pending_main_perms: t.session.pending_main_perms.len(),
                        unread: t.unread,
                    })
                    .collect();
                if let Some(target) = next_attention_target(&candidates, self.active) {
                    self.select(target.tab_index);
                    if target.has_pending_perm {
                        self.ui.inspector_open = true;
                        self.ui.inspector.set_active_tab(InspectorTab::Status);
                    }
                    self.refresh();
                }
                return Ok(());
            }
            Action::Event(id, ev) => {
                self.event(id, ev);
                return Ok(());
            }
            Action::Resize => {
                self.refresh();
                return Ok(());
            }
            Action::ComposeChanged => {
                if self.ui.compose_height_changed(&self.theme) {
                    self.ui.layout(
                        &mut self.tabs,
                        self.active,
                        self.peer,
                        self.side,
                        &self.theme,
                    );
                }
                return Ok(());
            }
            Action::ComposeResize(my, done) => {
                if self.ui.resize_compose(my, done, &self.theme) || done {
                    self.ui.layout(
                        &mut self.tabs,
                        self.active,
                        self.peer,
                        self.side,
                        &self.theme,
                    );
                }
                return Ok(());
            }
            Action::ComposeReset => {
                self.ui.reset_compose_height();
                self.ui.layout(
                    &mut self.tabs,
                    self.active,
                    self.peer,
                    self.side,
                    &self.theme,
                );
                return Ok(());
            }
            Action::ToggleEditMode => {
                self.ui.toggle_edit_mode();
                self.ui.layout(
                    &mut self.tabs,
                    self.active,
                    self.peer,
                    self.side,
                    &self.theme,
                );
                return Ok(());
            }
            Action::FilterKey(Key::Escape) => {
                self.ui.filter.set_value("");
                self.ui.update_filter_placeholder();
                self.filter(true);
                self.ui.message.take_focus().ok();
                return Ok(());
            }
            Action::FilterKey(key @ (Key::Up | Key::Down)) => {
                self.ui.nav.filter_target(key);
                return Ok(());
            }
            Action::Filter => {
                self.ui.update_filter_placeholder();
                self.filter(true);
                return Ok(());
            }
            Action::History(items) => {
                self.history = items;
                self.filter(true);
                return Ok(());
            }
            Action::ChangesLoaded(tab_id, gen, snap) => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.tabs[idx].changes_running = false;
                    if self.tabs[idx].changes_gen == gen {
                        self.tabs[idx].changes_snapshot = Some(snap.clone());
                        if idx == self.active {
                            self.ui.inspector.set_changes(&snap);
                        }
                    }
                }
                return Ok(());
            }
            Action::ToggleInspector => {
                self.ui.inspector_open = !self.ui.inspector_open;
                self.refresh();
                return Ok(());
            }
            Action::OpenSchemas => {
                self.open_schemas_dialog();
                return Ok(());
            }
            Action::SelectSchema(slug) => {
                self.select_schema(&slug);
                self.refresh();
                return Ok(());
            }
            Action::InspectorCmd(cmd) => {
                match cmd {
                    InspectorCommand::SetBackend(val) => {
                        self.ui.set_backend_value(&val);
                        return self.handle(Action::Backend);
                    }
                    InspectorCommand::SetModel(val) => {
                        self.ui.model.set_value(if val.is_empty() {
                            "Default"
                        } else {
                            &val
                        });
                        return self.handle(Action::Model);
                    }
                    InspectorCommand::SetEffort(val) => {
                        self.ui.set_effort_value(&val);
                        return self.handle(Action::Effort);
                    }
                    InspectorCommand::SetMode(val) => {
                        self.ui.set_mode_value(&val);
                        return self.handle(Action::Mode);
                    }
                    InspectorCommand::SetAgent(val) => {
                        self.ui.agent.set_value(if val.is_empty() {
                            "Default agent"
                        } else {
                            &val
                        });
                        let s = &mut self.tabs[self.active].session;
                        if s.live.is_none() {
                            s.agent = val;
                        }
                        self.refresh();
                    }
                    InspectorCommand::SelectSchema(slug) => {
                        return self.handle(Action::SelectSchema(slug));
                    }
                    InspectorCommand::OpenSchemas => {
                        self.open_schemas_dialog();
                    }
                    InspectorCommand::RespondPermission {
                        subagent_id,
                        request_id,
                        behavior,
                    } => {
                        if let Some(sub_id) = subagent_id {
                            if let Some(orch) =
                                self.tabs[self.active].session.orchestrator.clone()
                            {
                                orch.respond_permission(&sub_id, &request_id, &behavior)?;
                            }
                        } else {
                            self.tabs[self.active]
                                .session
                                .resolve_main_permission(&request_id, &behavior)?;
                        }
                        self.refresh();
                    }
                    InspectorCommand::StopSubagent { id, is_native } => {
                        if is_native {
                            let target_id = self.tabs[self.active]
                                .session
                                .find_native_subagent(&id)
                                .map(|t| {
                                    if t.task_id.is_empty() {
                                        t.id.clone()
                                    } else {
                                        t.task_id.clone()
                                    }
                                })
                                .unwrap_or_else(|| id.clone());
                            self.tabs[self.active]
                                .session
                                .task_action("stop", &target_id)?;
                            if let Some(trace) =
                                self.tabs[self.active].session.native_subagents.get_mut(&id)
                            {
                                trace.status = "stopped".to_string();
                            }
                            self.sync_inspector_subagents();
                        } else if let Some(orch) =
                            self.tabs[self.active].session.orchestrator.clone()
                        {
                            orch.stop_subagent(&id)?;
                            self.sync_inspector_subagents();
                            self.schedule_changes_refresh(self.active, true);
                            self.drain_changes_due();
                        }
                    }
                    InspectorCommand::MessageSubagent {
                        id,
                        is_native,
                        text,
                    } => {
                        if !is_native {
                            if let Some(orch) =
                                self.tabs[self.active].session.orchestrator.clone()
                            {
                                orch.message_subagent(&id, &text)?;
                                self.sync_inspector_subagents();
                            }
                        }
                    }
                    InspectorCommand::OpenSubagentTab { id, is_native } => {
                        let s = &self.tabs[self.active].session;
                        let info = if is_native {
                            s.find_native_subagent(&id).map(|t| {
                                (
                                    if t.label.trim().is_empty() {
                                        t.id.clone()
                                    } else {
                                        t.label.clone()
                                    },
                                    s.cwd.clone(),
                                    s.backend.clone(),
                                    if t.model.is_empty() {
                                        s.model.clone()
                                    } else {
                                        t.model.clone()
                                    },
                                    s.effort.clone(),
                                    t.transcript.clone(),
                                    t.output.clone(),
                                    t.error.clone(),
                                )
                            })
                        } else {
                            s.orchestrator.as_ref().and_then(|o| {
                                o.subagent_snapshots()
                                    .into_iter()
                                    .find(|sn| sn.id == id)
                                    .map(|sn| {
                                        let label = if sn.label.trim().is_empty() {
                                            sn.id.clone()
                                        } else {
                                            sn.label.clone()
                                        };
                                        let cwd = sn.worktree_path.unwrap_or(sn.cwd);
                                        let transcript = sn.live_lines.join("\n");
                                        (
                                            label,
                                            cwd,
                                            sn.backend,
                                            sn.model,
                                            sn.effort,
                                            transcript,
                                            sn.output,
                                            sn.error,
                                        )
                                    })
                            })
                        };
                        if let Some((
                            label,
                            target_cwd,
                            backend,
                            model,
                            effort,
                            transcript_text,
                            output_text,
                            error_opt,
                        )) = info
                        {
                            let mut new_sess = Session::new(&self.cfg);
                            if !backend.is_empty() {
                                new_sess.switch_backend(&backend, &self.cfg);
                            }
                            new_sess.cwd = target_cwd;
                            if !model.is_empty() {
                                new_sess.model = model;
                            }
                            if !effort.is_empty() {
                                new_sess.effort = effort;
                            }
                            new_sess.schema = s.schema.clone();
                            new_sess.title = label.clone();
                            self.open(new_sess);
                            let new_idx = self.tabs.len() - 1;
                            self.select(new_idx);
                            if let Some(log) = self.tabs[new_idx].log.as_mut() {
                                log.push(&json!({
                                    "kind": "note",
                                    "text": format!("Opened from subagent: {label}"),
                                }));
                                let body = if !transcript_text.trim().is_empty() {
                                    transcript_text
                                } else {
                                    output_text
                                };
                                if !body.trim().is_empty() {
                                    log.push(&json!({
                                        "kind": "block",
                                        "key": format!("subagent:{id}"),
                                        "block": "text",
                                        "text": body,
                                    }));
                                }
                                if let Some(err) = error_opt.filter(|e| !e.trim().is_empty()) {
                                    log.push(&json!({"kind": "error", "text": err}));
                                }
                                log.flush();
                                log.scroll_to_end();
                            }
                        }
                    }
                    InspectorCommand::RefreshChanges => {
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::OpenChangedFile { abs_path } => {
                        sys::reveal(&abs_path)?;
                    }
                    InspectorCommand::RevertChangedFile {
                        root,
                        rel_path,
                        status_code,
                        is_untracked,
                    } => {
                        inspector::revert_changed_file(
                            &root,
                            &rel_path,
                            &status_code,
                            is_untracked,
                        )?;
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::ApplyWorktree(id) => {
                        let wt = self.tabs[self.active]
                            .session
                            .orchestrator
                            .as_ref()
                            .and_then(|o| {
                                o.worktree_records()
                                    .into_iter()
                                    .find(|w| w.subagent_id == id)
                            })
                            .ok_or_else(|| format!("Worktree '{id}' not found"))?;
                        let applied = git_ops::apply_worktree_changes(
                            Path::new(&wt.repo_root),
                            Path::new(&wt.worktree_path),
                            wt.base_oid.as_deref(),
                        )?;
                        let lbl = if wt.label.trim().is_empty() {
                            wt.subagent_id.as_str()
                        } else {
                            wt.label.as_str()
                        };
                        self.ensure_tab_log(self.active);
                        if let Some(log) = &mut self.tabs[self.active].log {
                            log.push(&json!({
                                "kind": "note",
                                "text": format!("Applied {applied} file(s) from worktree {lbl}"),
                            }));
                        }
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::CreateWorktreePatch(id) => {
                        let wt = self.tabs[self.active]
                            .session
                            .orchestrator
                            .as_ref()
                            .and_then(|o| {
                                o.worktree_records()
                                    .into_iter()
                                    .find(|w| w.subagent_id == id)
                            })
                            .ok_or_else(|| format!("Worktree '{id}' not found"))?;
                        let patch_res = git_ops::generate_worktree_patch(
                            Path::new(&wt.worktree_path),
                            wt.base_oid.as_deref(),
                        )?;
                        if patch_res.patch.is_empty() {
                            return Err("Worktree has no changes to export as a patch.".into());
                        }
                        let mut chooser =
                            dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseSaveFile);
                        chooser.set_title("Save worktree patch (.patch)");
                        let _ = chooser.set_directory(&PathBuf::from(&wt.repo_root));
                        chooser.set_preset_file(&format!("{id}.patch"));
                        chooser.show();
                        let save_path = chooser.filename();
                        if !save_path.as_os_str().is_empty() {
                            let final_path = if save_path.extension().is_none() {
                                save_path.with_extension("patch")
                            } else {
                                save_path
                            };
                            sys::write_atomic(&final_path, &patch_res.patch)?;
                            self.ensure_tab_log(self.active);
                            if let Some(log) = &mut self.tabs[self.active].log {
                                log.push(&json!({
                                    "kind": "note",
                                    "text": format!("Saved worktree patch to {}", final_path.display()),
                                }));
                            }
                        }
                    }
                    InspectorCommand::DiscardWorktree(id) => {
                        let records = self.tabs[self.active]
                            .session
                            .orchestrator
                            .as_ref()
                            .map(|o| o.worktree_records())
                            .unwrap_or_default();
                        let wt = records.iter().find(|w| w.subagent_id == id);
                        if dialog::choice2_default(
                            &theme::safe_dialog_text(&discard_worktree_prompt(&id, wt)),
                            "Cancel",
                            "Discard",
                            "",
                        ) == Some(1)
                        {
                            if let Some(orch) = self.tabs[self.active].session.orchestrator.clone()
                            {
                                orch.discard_worktree(&id)?;
                            }
                            self.sync_inspector_subagents();
                            self.schedule_changes_refresh(self.active, true);
                            self.drain_changes_due();
                        }
                    }
                    InspectorCommand::StageFile(rel_path) => {
                        let root = self.tabs[self.active]
                            .changes_snapshot
                            .as_ref()
                            .and_then(|snap| {
                                snap.entries
                                    .iter()
                                    .find(|e| e.rel_path == rel_path && e.worktree_label.is_none())
                                    .map(|e| e.root.clone())
                            })
                            .unwrap_or_else(|| PathBuf::from(&self.tabs[self.active].session.cwd));
                        git_ops::stage_file(&root, &rel_path)?;
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::UnstageFile(rel_path) => {
                        let root = self.tabs[self.active]
                            .changes_snapshot
                            .as_ref()
                            .and_then(|snap| {
                                snap.entries
                                    .iter()
                                    .find(|e| e.rel_path == rel_path && e.worktree_label.is_none())
                                    .map(|e| e.root.clone())
                            })
                            .unwrap_or_else(|| PathBuf::from(&self.tabs[self.active].session.cwd));
                        git_ops::unstage_file(&root, &rel_path)?;
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::StageAll => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        git_ops::stage_all(Path::new(&cwd))?;
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::UnstageAll => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        git_ops::unstage_all(Path::new(&cwd))?;
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::OpenCommits => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        inspector::show_recent_commits_dialog(Path::new(&cwd), &self.theme);
                    }
                    InspectorCommand::DraftCommitMessage => {
                        if let Some(snap) = &self.tabs[self.active].changes_snapshot {
                            let repo_entries: Vec<inspector::ChangeEntry> = snap
                                .entries
                                .iter()
                                .filter(|e| e.worktree_label.is_none())
                                .cloned()
                                .collect();
                            let staged: Vec<inspector::ChangeEntry> = repo_entries
                                .iter()
                                .filter(|e| inspector::is_entry_staged(&e.status_code))
                                .cloned()
                                .collect();
                            let target_entries = if staged.is_empty() {
                                repo_entries
                            } else {
                                staged
                            };
                            let diff_text: String = target_entries
                                .iter()
                                .map(|e| e.diff_text.as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            let draft = git_ops::draft_commit_message(&target_entries, &diff_text);
                            if !draft.is_empty() {
                                self.ui.inspector.set_commit_message(&draft);
                            }
                        }
                    }
                    InspectorCommand::CommitChanges(msg) => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        let summary = git_ops::git_commit(Path::new(&cwd), &msg)?;
                        self.ui.inspector.set_commit_message("");
                        self.ensure_tab_log(self.active);
                        if let Some(log) = &mut self.tabs[self.active].log {
                            log.push(&json!({
                                "kind": "note",
                                "text": format!("Committed: {summary}"),
                            }));
                        }
                        self.schedule_changes_refresh(self.active, true);
                        self.drain_changes_due();
                    }
                    InspectorCommand::RewindCheckpoint(turn_index) => {
                        self.rewind_tab_to_turn(self.active, turn_index)?;
                    }
                    InspectorCommand::SetBudget {
                        warn_cost_usd,
                        max_cost_usd,
                        warn_tokens,
                        max_tokens,
                    } => {
                        let tab_id = self.tabs[self.active].id;
                        self.tabs[self.active].session.set_budget(
                            warn_cost_usd,
                            max_cost_usd,
                            warn_tokens,
                            max_tokens,
                        );
                        let _ = self.tabs[self.active]
                            .session
                            .evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
                        self.sync_inspector_status();
                    }
                    InspectorCommand::ClearBudgetCap => {
                        self.tabs[self.active].session.clear_budget_cap();
                        self.sync_inspector_status();
                    }
                    InspectorCommand::EditContextFile(path) => {
                        if inspector::edit_context_file_dialog(&path, &self.theme)? {
                            self.inspector_scan = None;
                            self.sync_inspector_status();
                        }
                    }
                    InspectorCommand::RevealContextFile(path) => {
                        sys::reveal(&path)?;
                    }
                    InspectorCommand::WidthPreview(new_w) => {
                        self.ui.inspector_width = new_w.clamp(
                            inspector::MIN_INSPECTOR_WIDTH,
                            inspector::MAX_INSPECTOR_WIDTH,
                        );
                        self.ui.layout(
                            &mut self.tabs,
                            self.active,
                            self.peer,
                            self.side,
                            &self.theme,
                        );
                        self.ui.window.redraw();
                    }
                    InspectorCommand::WidthCommitted(new_w) => {
                        let clamped = new_w.clamp(
                            inspector::MIN_INSPECTOR_WIDTH,
                            inspector::MAX_INSPECTOR_WIDTH,
                        );
                        self.ui.inspector_width = clamped;
                        self.cfg["inspector_width"] = json!(clamped);
                        self.persist()?;
                        self.refresh();
                    }
                    InspectorCommand::TabChanged(tab) => {
                        if tab == InspectorTab::Changes
                            && self.tabs[self.active].changes_snapshot.is_none()
                        {
                            self.schedule_changes_refresh(self.active, true);
                            self.drain_changes_due();
                        } else {
                            self.sync_inspector();
                        }
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        if let Action::Tab(id) = a {
            if self.tabs[self.active].id == id {
                return Ok(());
            }
        }
        if let Action::ModelEffort(model, effort) = a {
            self.ui.model.set_value(if model.is_empty() {
                "Default"
            } else {
                &model
            });
            let s = &mut self.tabs[self.active].session;
            let model_res = s.set_model(&model);
            let effort_res = if model_res.is_ok() {
                s.set_effort(&effort)
            } else {
                Ok(())
            };
            self.ui.update_efforts(s);
            model_res?;
            effort_res?;
            self.refresh();
            return Ok(());
        }
        if matches!(a, Action::Effort) {
            if let Some(value) = self.ui.effort_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_effort(&value);
                self.ui.update_efforts(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        if matches!(a, Action::Mode) {
            if let Some(value) = self.ui.mode_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_mode(&value);
                self.ui.update_modes(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        self.capture()?;
        let i = self.active;
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        match a {
            Action::New => {
                self.open(Session::new(&self.cfg));
                self.select(self.tabs.len() - 1);
            }
            Action::Reopen => {
                if let Some(v) = self.closed.pop() {
                    self.open(Session::restore(&v, &self.cfg));
                    self.select(self.tabs.len() - 1);
                }
            }
            Action::Close => self.close_tabs(&[self.tabs[i].id]),
            Action::Next => self.select((i + 1) % self.tabs.len()),
            Action::Previous => self.select((i + self.tabs.len() - 1) % self.tabs.len()),
            Action::Tab(id) => {
                if let Some(j) = self.tabs.iter().position(|t| t.id == id) {
                    self.select(j)
                }
            }
            Action::Navigate(g) => self.navigate(g)?,
            Action::DropFiles(x, y, data) => {
                self.navigate(Gesture::Files(self.ui.nav.target(x, y), data))?
            }
            Action::FilterKey(key) => {
                if let Some(target) = self.ui.nav.filter_target(key) {
                    self.navigate(Gesture::Click(target))?;
                }
            }
            Action::TabMenu => {
                let selected = if self.ui.filter.has_focus() {
                    self.ui.nav.filter_target(Key::Enter)
                } else {
                    None
                };
                self.navigate(Gesture::Menu(
                    selected.unwrap_or(Target::Tab(self.tabs[i].id)),
                ))?
            }
            Action::Split => self.toggle_split(),
            Action::MovePane => self.move_pane(),
            Action::Rename => self.rename(&Target::Tab(self.tabs[i].id))?,
            Action::Backend => {
                let Some(name) = self.ui.backend_value().map(str::to_owned) else {
                    return Ok(());
                };
                let name = name.as_str();
                s.switch_backend(name, &self.cfg);
                self.ui.load(tab, &self.cfg);
                self.ensure_orchestrator(i);
                if connections::cached_models(&self.cfg, name).is_empty()
                    && connections::quick_warning(name, &self.cfg).is_none()
                {
                    let cfg = self.cfg.clone();
                    let backend = name.to_owned();
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let res = connections::probe(&backend, &cfg);
                        tx.send(Action::ProbeDone(false, res));
                    });
                }
            }
            Action::Effort | Action::Mode => {}
            Action::Send => {
                let cmp_group = if s.broadcast {
                    s.compare_group.clone()
                } else {
                    None
                };
                let targets = if let Some(group) = cmp_group.as_deref() {
                    self.tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group))
                        .map(|(idx, _)| idx)
                        .collect()
                } else {
                    vec![i]
                };
                self.dispatch_prompt_to_targets(&targets)?;
            }
            Action::SendBroadcastSplit => {
                let cmp_group = s.compare_group.clone();
                let targets = if let Some(group) = cmp_group.as_deref() {
                    self.tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group))
                        .map(|(idx, _)| idx)
                        .collect()
                } else if let Some(peer_id) = self.peer {
                    if let Some(peer_idx) = self.tabs.iter().position(|t| t.id == peer_id) {
                        if peer_idx != i {
                            vec![i, peer_idx]
                        } else {
                            vec![i]
                        }
                    } else {
                        vec![i]
                    }
                } else {
                    vec![i]
                };
                self.dispatch_prompt_to_targets(&targets)?;
            }
            Action::Compare => {
                self.open_compare_dialog();
            }
            Action::ToggleBroadcast => {
                if s.compare_group.is_some() {
                    s.broadcast = !s.broadcast;
                }
            }
            Action::RewindToTurn(turn_index) => {
                self.rewind_tab_to_turn(i, turn_index)?;
            }
            Action::OpenBudget => {
                let eff = s.effective_budget(&self.cfg);
                let cur = inspector::BudgetInputValues {
                    warn_cost_usd: eff.warn_cost_usd,
                    max_cost_usd: eff.max_cost_usd,
                    warn_tokens: eff.warn_tokens,
                    max_tokens: eff.max_tokens,
                };
                if let Some(vals) = inspector::prompt_budget_dialog(&cur, &self.theme) {
                    let tab_id = self.tabs[i].id;
                    self.tabs[i].session.set_budget(
                        vals.warn_cost_usd,
                        vals.max_cost_usd,
                        vals.warn_tokens,
                        vals.max_tokens,
                    );
                    let _ = self.tabs[i]
                        .session
                        .evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
                }
            }
            Action::Stop if self.ui.nav.cancel_drag() => {}
            Action::Stop if !s.running && self.ui.in_edit_mode() => {
                self.ui.set_edit_mode(false);
            }
            Action::Stop => {
                if let Some(orch) = &s.orchestrator {
                    orch.stop_running("Stopped by you");
                }
                let result = s.interrupt();
                // Queued messages are back in the draft even when the interrupt failed.
                self.ui.message.set_value(&s.draft);
                result?;
            }
            Action::ChatMenu => {
                self.chat_menu()?;
                return Ok(());
            }
            Action::Restart => {
                s.stop();
                if let Some(orch) = &s.orchestrator {
                    orch.stop_all();
                }
                self.ui.load(tab, &self.cfg);
            }
            Action::Refresh => {
                self.inspector_scan = None;
                scan(self.tx)
            }
            Action::ChooseFolder => {
                if let Some(dir) = dialog::dir_chooser("Working folder", &s.cwd, false) {
                    s.cwd = dir;
                    s.attribution.clear();
                    self.ui.cwd.set_value(&s.cwd);
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                    self.ensure_orchestrator(self.active);
                    self.schedule_changes_refresh(self.active, true);
                }
            }
            Action::Attach => {
                let mut chooser =
                    dialog::NativeFileChooser::new(dialog::FileDialogType::BrowseMultiFile);
                chooser.set_title("Attach files");
                chooser.show();
                for path in chooser.filenames() {
                    if path.is_file() {
                        s.attachments.push(Attachment {
                            path: path.to_string_lossy().into(),
                            name: path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into(),
                            mime: sys::mime_of(&path).into(),
                        });
                    }
                }
            }
            Action::Clear => s.attachments.clear(),
            Action::RemoveAttachment(idx) => {
                if idx < s.attachments.len() {
                    s.attachments.remove(idx);
                }
            }
            Action::RemoveLastAttachment => {
                s.attachments.pop();
            }
            Action::PreviewAttachment(idx) => {
                if let Some(att) = s.attachments.get(idx) {
                    let p = Path::new(&att.path);
                    if matches!(
                        att.mime.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                    ) {
                        let gallery: Vec<String> = s
                            .attachments
                            .iter()
                            .filter(|a| {
                                matches!(
                                    a.mime.as_str(),
                                    "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                                )
                            })
                            .map(|a| a.path.clone())
                            .collect();
                        preview::show_gallery(p, &gallery)?;
                    } else {
                        sys::reveal(p)?;
                    }
                }
            }
            Action::PasteImage => {
                if let Some((bytes, ext, mime)) = sys::clipboard_image() {
                    let path = sys::save_pasted_image(&bytes, ext)?;
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    s.attachments.push(Attachment {
                        path: path.to_string_lossy().into_owned(),
                        name,
                        mime: mime.into(),
                    });
                } else {
                    return Err("No image found on the clipboard".into());
                }
            }
            Action::BackgroundWork => {
                if s.backend == "claude" && s.running {
                    s.task_action("background", "")?;
                } else {
                    return Err("Only a running Claude tab can send work to the background".into());
                }
            }
            Action::Connections => {
                self.inspector_scan = None;
                if connections::dialog(&mut self.cfg) {
                    self.persist()?;
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                    self.ensure_orchestrator(self.active);
                }
            }
            Action::TestConnection => {
                let backend = s.backend.clone();
                let cfg = self.cfg.clone();
                let tx = self.tx;
                std::thread::spawn(move || {
                    let res = connections::probe(&backend, &cfg);
                    tx.send(Action::ProbeDone(true, res));
                });
            }
            Action::ProbeDone(notify_user, res) => {
                if res.ok && !res.models.is_empty() {
                    connections::store_models(&mut self.cfg, &res.backend, &res.models);
                    let _ = self.persist();
                    if self.tabs[self.active].session.backend == res.backend {
                        self.ui.update_models(&self.tabs[self.active], &self.cfg);
                    }
                }
                if notify_user {
                    if res.ok {
                        let msg = if res.models.is_empty() {
                            res.status
                        } else {
                            format!("{}\n\nLoaded models: {}", res.status, res.models.join(", "))
                        };
                        dialog::message_default(&theme::safe_dialog_text(&msg));
                    } else {
                        let detail = res.warning.unwrap_or_default();
                        dialog::alert_default(&theme::safe_dialog_text(&format!(
                            "{}: {}\n{}",
                            res.backend, res.status, detail
                        )));
                    }
                }
            }
            Action::Plugins => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                self.inspector_scan = None;
                if plugins_ui::dialog(&mut self.cfg, &cwd) {
                    self.persist()?;
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                    self.ensure_orchestrator(self.active);
                    for i in 0..self.tabs.len() {
                        self.tabs[i].session.refresh_plugins(&self.cfg);
                        if self.tabs[i].session.orchestrator.is_some() {
                            self.ensure_orchestrator(i);
                        }
                    }
                }
            }
            Action::McpSettings => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                if theme::mcp_settings(&mut self.cfg, &cwd) {
                    self.persist()?;
                    self.ensure_orchestrator(self.active);
                }
            }
            Action::Palette => {
                self.open_palette()?;
            }
            Action::Find => {
                if let Some(q) = dialog::input_default("Find in transcript", &self.query) {
                    self.query = q;
                    find_in(tab.log.as_mut().unwrap(), &self.query, true);
                }
            }
            Action::Save => {
                let path = sys::save_text("feather-code.md", &tab.log.as_ref().unwrap().text())?;
                dialog::message_default(&theme::safe_dialog_text(&format!(
                    "Saved {}",
                    path.display()
                )));
            }
            Action::Copy => app::copy(&tab.log.as_ref().unwrap().text()),
            Action::Sidebar => self.side = !self.side,
            Action::FocusFilter => {
                self.side = true;
                self.refresh();
                self.ui.filter.take_focus().ok();
            }
            Action::Settings | Action::ToggleTheme | Action::ZoomIn | Action::ZoomOut | Action::ZoomReset => {
                match a {
                    Action::Settings => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        if !theme::settings(&mut self.cfg, &cwd) {
                            return Ok(());
                        }
                    }
                    Action::ToggleTheme => {
                        let dark = match self.cfg["appearance"].as_str() {
                            Some("dark") => true,
                            Some("light") => false,
                            _ => theme::system_dark(),
                        };
                        self.cfg["appearance"] = json!(if dark { "light" } else { "dark" });
                    }
                    Action::ZoomIn => {
                        let cur = theme::font_size_from_config(&self.cfg);
                        self.cfg["font_size"] = json!(theme::clamp_font_size(cur + 1));
                    }
                    Action::ZoomOut => {
                        let cur = theme::font_size_from_config(&self.cfg);
                        self.cfg["font_size"] = json!(theme::clamp_font_size(cur - 1));
                    }
                    Action::ZoomReset => {
                        self.cfg["font_size"] = json!(theme::default_font_size());
                    }
                    _ => unreachable!(),
                }
                self.persist()?;
                self.ensure_orchestrator(self.active);
                self.restyle(Theme::from_config(&self.cfg));
                return Ok(());
            }
            Action::PickTheme => return self.pick_theme(),
            _ => {}
        }
        self.refresh();
        Ok(())
    }

    fn restyle(&mut self, theme: Theme) {
        self.theme = theme;
        self.theme.apply();
        self.ui.style(&self.theme);
        self.ui
            .update_backends(&self.tabs[self.active].session.backend, &self.cfg);
        self.ui.update_models(&self.tabs[self.active], &self.cfg);
        for t in &mut self.tabs {
            if let Some(log) = &mut t.log {
                log.apply_theme(&self.theme);
            }
        }
        self.refresh();
        self.ui.window.redraw();
    }

    /// Searchable theme list. Highlighting a row previews it; Esc restores what was there.
    fn pick_theme(&mut self) -> Result<(), String> {
        let gallery = theme::Gallery::load();
        let listing = gallery.list(theme::is_dark(&self.cfg));
        let entries: Vec<palette::Entry> = listing
            .iter()
            .map(|l| palette::Entry {
                title: l.name.clone(),
                group: if l.dark { "Dark" } else { "Light" }.into(),
                shortcut: String::new(),
                tag: l.id.clone(),
            })
            .collect();
        let current = gallery.current(&self.cfg);
        let options = palette::Options {
            current: Some(&current),
            swatches: listing.iter().map(|l| l.swatches).collect(),
        };
        let cfg = self.cfg.clone();
        // Ask the system once, not on every row the cursor passes.
        let mut pinned = cfg.clone();
        pinned["appearance"] = json!(if theme::is_dark(&cfg) { "dark" } else { "light" });
        let original = self.theme.clone();
        let picked = palette::pick_with(
            "Choose theme",
            &entries,
            &original,
            options,
            &mut |id| {
                let theme = Theme::from_config(&gallery.choose(&pinned, id));
                self.restyle(theme.clone());
                Some(theme)
            },
        );
        match picked {
            Some(id) => {
                self.cfg = gallery.choose(&cfg, &id);
                self.restyle(Theme::from_config(&self.cfg));
                self.persist()
            }
            None => {
                self.restyle(original);
                Ok(())
            }
        }
    }

    fn open_palette(&mut self) -> Result<(), String> {
        let mut entries = Vec::new();
        let tab = &self.tabs[self.active];
        let mut seen_slash = std::collections::HashSet::new();
        for (name, desc) in &tab.commands {
            let cmd = if name.starts_with('/') {
                name.clone()
            } else {
                format!("/{name}")
            };
            seen_slash.insert(cmd.clone());
            entries.push(palette::Entry {
                title: cmd.clone(),
                group: "slash".into(),
                shortcut: desc.chars().take(50).collect(),
                tag: format!("slash:{cmd}"),
            });
        }
        let reg = plugins::PluginRegistry::discover(&tab.session.cwd, &self.cfg);
        for cmd in reg.commands() {
            let slash = format!("/{}", cmd.qualified_name);
            if seen_slash.insert(slash.clone()) {
                entries.push(palette::Entry {
                    title: slash.clone(),
                    group: "plugin".into(),
                    shortcut: cmd.description.chars().take(50).collect(),
                    tag: format!("slash:{slash}"),
                });
            }
        }
        for skill in reg.user_invocable_skills() {
            let slash = format!("/{}", skill.qualified_name);
            if seen_slash.insert(slash.clone()) {
                entries.push(palette::Entry {
                    title: slash.clone(),
                    group: "skill".into(),
                    shortcut: skill.description.chars().take(50).collect(),
                    tag: format!("slash:{slash}"),
                });
            }
        }
        for (title, group, shortcut, tag) in [
            ("New tab", "session", "Ctrl+T", "cmd:new"),
            ("New Claude Code tab", "session", "", "cmd:new-claude"),
            ("New Codex tab", "session", "", "cmd:new-codex"),
            ("New Antigravity (agy) tab", "session", "", "cmd:new-antigravity"),
            ("New Gemini CLI tab", "session", "", "cmd:new-gemini"),
            ("New OpenClaw (ACP) tab", "session", "", "cmd:new-acp"),
            ("Close tab", "session", "Ctrl+W", "cmd:close"),
            ("Reopen closed tab", "session", "Ctrl+Shift+T", "cmd:reopen"),
            ("Next tab", "session", "Ctrl+Tab", "cmd:next"),
            ("Previous tab", "session", "Ctrl+Shift+Tab", "cmd:prev"),
            ("Rename tab", "session", "", "cmd:rename"),
            ("Attach files…", "session", "Ctrl+Shift+A", "cmd:attach"),
            ("Paste image from clipboard", "session", "Ctrl+V", "cmd:paste-img"),
            ("Clear attachments", "session", "", "cmd:clear-atts"),
            ("Copy transcript", "session", "", "cmd:copy"),
            ("Save transcript", "session", "Ctrl+S", "cmd:save"),
            ("Find in transcript", "view", "Ctrl+Shift+F", "cmd:find"),
            ("Find next", "view", "F3", "cmd:find-next"),
            ("Find previous", "view", "Shift+F3", "cmd:find-prev"),
            ("Jump to tab needing attention", "view", "Ctrl+J", "cmd:jump-attention"),
            ("Compare in parallel…", "session", "", "cmd:compare"),
            ("Toggle split view", "view", "Ctrl+\\", "cmd:split"),
            ("Move tab to other pane", "view", "Ctrl+Shift+M", "cmd:move-pane"),
            ("Toggle sidebar", "view", "Ctrl+B", "cmd:sidebar"),
            ("Toggle right inspector", "view", "Ctrl+Shift+B", "cmd:toggle_inspector"),
            ("Filter sessions", "view", "Ctrl+F", "cmd:filter"),
            ("Refresh saved sessions", "view", "", "cmd:refresh"),
            ("Switch light and dark", "view", "Ctrl+Shift+L", "cmd:theme"),
            ("Choose theme…", "view", "Ctrl+Shift+K", "cmd:pick-theme"),
            ("Zoom in (larger UI)", "view", "Ctrl+=", "cmd:zoom-in"),
            ("Zoom out (smaller UI)", "view", "Ctrl+-", "cmd:zoom-out"),
            ("Reset zoom (default size)", "view", "Ctrl+0", "cmd:zoom-reset"),
            ("Interrupt agent", "agent", "Esc", "cmd:stop"),
            ("Send running work to background", "agent", "", "cmd:bg"),
            ("Restart agent", "agent", "", "cmd:restart"),
            ("Multi-agent schemas…", "agent", "", "cmd:schemas"),
            ("Kept worktrees…", "agent", "", "cmd:worktrees"),
            ("Budget & guardrails…", "agent", "", "cmd:budget"),
            ("Connections…", "agent", "", "cmd:connections"),
            ("Test current connection", "agent", "", "cmd:test-conn"),
            ("Plugins…", "agent", "", "cmd:plugins"),
            ("MCP servers…", "agent", "", "cmd:mcp"),
            ("Settings and themes…", "agent", "Ctrl+,", "cmd:settings"),
        ] {
            entries.push(palette::Entry {
                title: title.into(),
                group: group.into(),
                shortcut: shortcut.into(),
                tag: tag.into(),
            });
        }
        for cp in &tab.session.checkpoints {
            entries.push(palette::Entry {
                title: format!("Rewind: {}", cp.label),
                group: "checkpoint".into(),
                shortcut: format!("Turn {}", cp.turn_index),
                tag: format!("rewind:{}", cp.turn_index),
            });
        }
        if tab.session.rewind_undo.is_some() {
            entries.push(palette::Entry {
                title: "Undo last rewind (files)".into(),
                group: "checkpoint".into(),
                shortcut: String::new(),
                tag: "undo-rewind".into(),
            });
        }
        for t in &self.tabs {
            entries.push(palette::Entry {
                title: t.title(),
                group: "tab".into(),
                shortcut: t.session.cwd.clone(),
                tag: format!("tab:{}", t.id),
            });
            for bg in &t.session.bg_tasks {
                if bg.status == "running" {
                    entries.push(palette::Entry {
                        title: format!("Stop task: {}", bg.label),
                        group: "task".into(),
                        shortcut: t.title(),
                        tag: format!("stop-bg:{}:{}", t.id, bg.id),
                    });
                }
            }
        }
        let Some(tag) = palette::pick("Command palette", &entries, &self.theme) else {
            return Ok(());
        };
        if let Some(cmd) = tag.strip_prefix("slash:") {
            let known = |s: &str| entries.iter().any(|e| e.tag.strip_prefix("slash:") == Some(s));
            let text = composer::with_slash_command(cmd, &self.ui.message.value(), &known);
            self.ui.message.set_value(&text);
            self.tabs[self.active].session.draft = text;
            self.ui.message.take_focus().ok();
            return Ok(());
        }
        if tag == "undo-rewind" {
            return self.undo_rewind(self.active);
        }
        if let Some(turn_str) = tag.strip_prefix("rewind:") {
            if let Ok(turn_idx) = turn_str.parse::<usize>() {
                return self.handle(Action::RewindToTurn(turn_idx));
            }
        }
        if let Some(id_str) = tag.strip_prefix("tab:") {
            if let Ok(id) = id_str.parse::<usize>() {
                return self.handle(Action::Tab(id));
            }
        }
        if let Some(rest) = tag.strip_prefix("stop-bg:") {
            if let Some((tab_str, task_id)) = rest.split_once(':') {
                if let Ok(tab_id) = tab_str.parse::<usize>() {
                    if let Some(t) = self.tabs.iter().find(|t| t.id == tab_id) {
                        return t.session.task_action("stop", task_id);
                    }
                }
            }
        }
        match tag.as_str() {
            "cmd:new" => self.handle(Action::New),
            "cmd:new-claude" | "cmd:new-codex" | "cmd:new-antigravity" | "cmd:new-gemini" | "cmd:new-acp" => {
                let mut s = Session::new(&self.cfg);
                let b = tag.strip_prefix("cmd:new-").unwrap_or("claude");
                s.switch_backend(b, &self.cfg);
                self.open(s);
                self.select(self.tabs.len() - 1);
                Ok(())
            }
            "cmd:close" => self.handle(Action::Close),
            "cmd:reopen" => self.handle(Action::Reopen),
            "cmd:next" => self.handle(Action::Next),
            "cmd:prev" => self.handle(Action::Previous),
            "cmd:rename" => self.handle(Action::Rename),
            "cmd:attach" => self.handle(Action::Attach),
            "cmd:paste-img" => self.handle(Action::PasteImage),
            "cmd:clear-atts" => self.handle(Action::Clear),
            "cmd:copy" => self.handle(Action::Copy),
            "cmd:save" => self.handle(Action::Save),
            "cmd:find" => self.handle(Action::Find),
            "cmd:find-next" => self.handle(Action::FindAgain(true)),
            "cmd:find-prev" => self.handle(Action::FindAgain(false)),
            "cmd:jump-attention" => self.handle(Action::JumpAttention),
            "cmd:compare" => self.handle(Action::Compare),
            "cmd:split" => self.handle(Action::Split),
            "cmd:move-pane" => self.handle(Action::MovePane),
            "cmd:sidebar" => self.handle(Action::Sidebar),
            "cmd:toggle_inspector" => self.handle(Action::ToggleInspector),
            "cmd:filter" => self.handle(Action::FocusFilter),
            "cmd:refresh" => self.handle(Action::Refresh),
            "cmd:theme" => self.handle(Action::ToggleTheme),
            "cmd:pick-theme" => self.handle(Action::PickTheme),
            "cmd:zoom-in" => self.handle(Action::ZoomIn),
            "cmd:zoom-out" => self.handle(Action::ZoomOut),
            "cmd:zoom-reset" => self.handle(Action::ZoomReset),
            "cmd:stop" => self.handle(Action::Stop),
            "cmd:worktrees" => worktrees::manage(&self.theme),
            "cmd:bg" => self.handle(Action::BackgroundWork),
            "cmd:restart" => self.handle(Action::Restart),
            "cmd:schemas" => self.handle(Action::OpenSchemas),
            "cmd:budget" => self.handle(Action::OpenBudget),
            "cmd:connections" => self.handle(Action::Connections),
            "cmd:test-conn" => self.handle(Action::TestConnection),
            "cmd:plugins" => self.handle(Action::Plugins),
            "cmd:mcp" => self.handle(Action::McpSettings),
            "cmd:settings" => self.handle(Action::Settings),
            _ => Ok(()),
        }
    }
}

fn find_in(log: &mut Transcript, query: &str, forward: bool) {
    if forward {
        log.find_next(query);
    } else {
        log.find_prev(query);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--orch-mcp") {
        let mut sock_path: Option<PathBuf> = None;
        let mut i = 2usize;
        while i < args.len() {
            if args[i] == "--sock" {
                if let Some(p) = args.get(i + 1) {
                    sock_path = Some(PathBuf::from(p));
                    i += 2;
                    continue;
                } else {
                    eprintln!("Missing value for --sock");
                    std::process::exit(1);
                }
            } else if let Some(p) = args[i].strip_prefix("--sock=") {
                sock_path = Some(PathBuf::from(p));
            } else {
                eprintln!("Unknown argument for --orch-mcp: {}", args[i]);
                std::process::exit(1);
            }
            i += 1;
        }
        if let Err(e) = orch_mcp::run_mcp_stdio(sock_path.as_deref()) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
    if args.get(1).map(String::as_str) == Some("--orch-ctl") {
        let code = orch_mcp::run_ctl(&args[1..]);
        std::process::exit(code);
    }

    let _app = app::App::default().with_scheme(app::Scheme::Base);
    // Disable FLTK's transient toolkit-level Ctrl+/-/0 window zooming so our
    // persistent UI scaling (font_size + scaled layout metrics) owns those keys.
    app::keyboard_screen_scaling(false);
    let (tx, rx) = app::channel::<Action>();
    let mut store = store::Store::open(config_dir());
    let cfg = store.load_config();
    let theme = Theme::from_config(&cfg);
    theme.apply();
    let state = store.load_state();
    let mut ui = Ui::new(tx);
    ui.sidebar_width = cfg["side_width"].as_i64().map(|v| v.clamp(150, 520) as i32);
    ui.inspector_width = cfg["inspector_width"]
        .as_i64()
        .unwrap_or(inspector::DEFAULT_INSPECTOR_WIDTH as i64)
        .clamp(
            inspector::MIN_INSPECTOR_WIDTH as i64,
            inspector::MAX_INSPECTOR_WIDTH as i64,
        ) as i32;
    ui.inspector_open = state["inspector"]
        .as_bool()
        .unwrap_or(ui.window.w() >= 1050);
    ui.style(&theme);
    let mut desktop = Desktop {
        ui,
        tx,
        cfg,
        theme,
        tabs: Vec::new(),
        active: 0,
        next: 0,
        closed: state["closed"].as_array().cloned().unwrap_or_default(),
        history: vec![],
        peer: None,
        side: state["sidebar"].as_bool().unwrap_or(true),
        memory: String::new(),
        query: String::new(),
        declined_hook_projects: std::collections::HashSet::new(),
        global_active: Arc::new(AtomicUsize::new(0)),
        interview_queue: VecDeque::new(),
        interview_active: false,
        compare_seq: 0,
        store,
        composer_tab: None,
        inspector_scan: None,
    };
    let mut active = 0;
    let mut peer = state["peer"].as_u64().map(|v| v as usize);
    let focus = state["focus"].as_u64().unwrap_or(0) as usize;
    let mut right_active = state["rightActive"] == true;
    if desktop.cfg["restore_tabs"] != "no" && desktop.cfg["restore_tabs"] != false {
        for (index, pane) in state["panes"].as_array().into_iter().flatten().enumerate() {
            let Some(tabs) = pane["tabs"].as_array().filter(|tabs| !tabs.is_empty()) else {
                continue;
            };
            let selected = desktop.tabs.len()
                + (pane["active"].as_u64().unwrap_or(0) as usize).min(tabs.len() - 1);
            if index == focus {
                active = selected;
            } else if index < 2 {
                // First import from Tauri has one active tab per pane.
                peer = Some(selected);
                right_active = focus == 1;
            }
            for snap in tabs {
                desktop.open(Session::restore(snap, &desktop.cfg));
            }
        }
    }
    if desktop.tabs.is_empty() {
        desktop.open(Session::new(&desktop.cfg));
    }
    desktop.compare_seq = max_compare_group_seq(
        desktop
            .tabs
            .iter()
            .filter_map(|t| t.session.compare_group.as_deref()),
    );
    desktop.ui.window.show();
    signals::quit_cleanly();
    let active = active.min(desktop.tabs.len() - 1);
    if let Some(other) = peer.filter(|i| *i < desktop.tabs.len() && *i != active) {
        desktop.select(other);
        desktop.select(active);
        desktop.peer = Some(desktop.tabs[other].id);
        desktop.ui.right = Some(desktop.tabs[if right_active { active } else { other }].id);
        desktop.refresh();
    } else {
        desktop.select(active);
    }
    scan(tx);
    std::thread::spawn(|| {
        // Saved drafts may still have old pastes attached, also in a state file that was set aside as damaged. If one
        // cannot be read, delete nothing this time.
        let Ok(files) = std::fs::read_dir(config_dir()) else { return };
        let mut in_use = String::new();
        for f in files.flatten().filter(|f| f.file_name().to_string_lossy().starts_with("native-state.json")) {
            let Ok(text) = std::fs::read(f.path()) else { return };
            in_use.push_str(&String::from_utf8_lossy(&text));
        }
        sys::prune_old(&backends::img_cache_dir(), 14, &in_use);
    });
    let mut last = Instant::now() - Duration::from_secs(3);
    let mut dirty = true;
    let mut save_failed = false;
    for text in std::mem::take(&mut desktop.store.warnings) {
        dialog::alert_default(&theme::safe_dialog_text(&text));
    }
    while desktop.ui.window.shown() {
        let has_pending_changes = desktop.tabs.iter().any(|t| t.changes_due.is_some());
        app::wait_for(if has_pending_changes { 0.05 } else { 0.2 }).ok();
        desktop.drain_changes_due();
        desktop.replay_pending();
        // Leave time for painting and input while replaying a long conversation.
        for index in 0..128 {
            // Closed by a signal: a queued event must not open a dialog now.
            if !desktop.ui.window.shown() {
                break;
            }
            let Some(a) = rx.recv() else { break };
            if index == 127 {
                app::awake();
            }
            if matches!(a, Action::Quit) {
                if !desktop.confirm_stop(|_| true, true) {
                    continue;
                }
                if let Err(e) = desktop.save_state() {
                    let text = format!("Your open tabs could not be saved.\n{e}");
                    if dialog::choice2_default(
                        &theme::safe_dialog_text(&text),
                        "Keep open",
                        "Quit anyway",
                        "",
                    ) != Some(1)
                    {
                        continue;
                    }
                }
                desktop.ui.window.hide();
                break;
            }
            if !matches!(
                a,
                Action::Event(_, _)
                    | Action::Resize
                    | Action::Filter
                    | Action::WindowFocus(_)
                    | Action::ComposeResize(_, _)
                    | Action::ComposeReset
                    | Action::ToggleEditMode
                    | Action::ChatMenu
                    | Action::ChangesLoaded(_, _, _)
                    | Action::InspectorCmd(
                        InspectorCommand::WidthPreview(_)
                            | InspectorCommand::TabChanged(_)
                            | InspectorCommand::RefreshChanges
                    )
            ) {
                dirty = true;
            }
            if let Action::Event(_, ref ev) = a {
                if ev["kind"] == "init" || ev["kind"] == "result" {
                    dirty = true;
                }
            }
            if let Err(e) = desktop.handle(a) {
                dialog::alert_default(&theme::safe_dialog_text(&e));
            }
        }
        desktop.drain_changes_due();
        for tab in &mut desktop.tabs {
            if let Some(log) = &mut tab.log {
                log.flush();
            }
        }
        if last.elapsed() >= Duration::from_secs(3) {
            if dirty || desktop.ui.message.changed() {
                let result = desktop.save_state();
                desktop.ui.message.clear_changed();
                // A failed save stays due, and is reported once until one works again.
                dirty = result.is_err();
                if let Err(e) = result {
                    if !std::mem::replace(&mut save_failed, true) {
                        dialog::alert_default(&theme::safe_dialog_text(&format!(
                            "Your open tabs could not be saved. feather-code will keep trying.\n{e}"
                        )));
                    }
                } else {
                    save_failed = false;
                }
            }
            let table = sys::ProcTable::read();
            let total = table.tree_rss_kb(std::process::id());
            let mut agents: u64 = 0;
            for tab in &mut desktop.tabs {
                let rss: u64 = tab
                    .session
                    .live
                    .as_ref()
                    .into_iter()
                    .flat_map(|b| b.pids())
                    .map(|pid| table.tree_rss_kb(pid))
                    .sum();
                tab.rss_kb = if tab.session.live.is_some() {
                    Some(rss)
                } else {
                    None
                };
                agents += rss;
            }
            desktop.memory = format!(
                "App {} MiB   Agents {} MiB",
                total.saturating_sub(agents) / 1024,
                agents / 1024
            );
            desktop
                .ui
                .status(&desktop.tabs[desktop.active], &desktop.memory, &desktop.cfg);
            desktop.sync_inspector_status();
            last = Instant::now();
        }
    }
    desktop.capture().ok();
    if let Err(e) = desktop.save_state() {
        eprintln!("Saving tabs: {e}");
    }
    while let Some(item) = desktop.interview_queue.pop_front() {
        let (lock, cvar) = &*item.reply_slot;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(InterviewResponse {
                cancelled: true,
                ..Default::default()
            });
        }
        cvar.notify_all();
    }
    let mut kept = Vec::new();
    for tab in &mut desktop.tabs {
        tab.session.stop();
        kept.extend(tab.session.shutdown_orchestrator());
    }
    // Everything above only signals; after this process ends nobody could kill an agent that ignored it.
    backends::stop_all_and_wait(Duration::from_millis(1500));
    // SessionEnd hooks started above would end with the process.
    hooks::wait_idle(Duration::from_millis(if signals::received() { 200 } else { 1000 }));
    // Logging out: nobody is there to close a dialog. The worktrees stay listed under Kept worktrees.
    if !signals::received() {
        worktrees::announce(&kept);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_attention_target_prioritizes_perms_over_unread_round_robin() {
        let tabs = vec![
            AttentionCandidate {
                tab_id: 10,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 20,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 30,
                pending_orch_perms: 1,
                pending_main_perms: 0,
                unread: false,
            },
            AttentionCandidate {
                tab_id: 40,
                pending_orch_perms: 0,
                pending_main_perms: 1,
                unread: true,
            },
        ];

        // Starting from active=0: should pick index 2 (tab 30) because perms outrank unread at index 1.
        let t1 = next_attention_target(&tabs, 0).unwrap();
        assert_eq!(
            t1,
            AttentionTarget {
                tab_index: 2,
                tab_id: 30,
                has_pending_perm: true,
            }
        );

        // Starting from active=2: round-robin picks index 3 (tab 40, pending_main_perms=1).
        let t2 = next_attention_target(&tabs, 2).unwrap();
        assert_eq!(
            t2,
            AttentionTarget {
                tab_index: 3,
                tab_id: 40,
                has_pending_perm: true,
            }
        );

        // Without any pending perms, round-robin picks unread starting from active+1.
        let unread_only = vec![
            AttentionCandidate {
                tab_id: 10,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
            AttentionCandidate {
                tab_id: 20,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: false,
            },
            AttentionCandidate {
                tab_id: 30,
                pending_orch_perms: 0,
                pending_main_perms: 0,
                unread: true,
            },
        ];
        assert_eq!(
            next_attention_target(&unread_only, 0),
            Some(AttentionTarget {
                tab_index: 2,
                tab_id: 30,
                has_pending_perm: false,
            })
        );
        assert_eq!(
            next_attention_target(&unread_only, 2),
            Some(AttentionTarget {
                tab_index: 0,
                tab_id: 10,
                has_pending_perm: false,
            })
        );

        // Empty or all clear -> None.
        assert_eq!(next_attention_target(&[], 0), None);
    }

    #[test]
    fn notification_gating_respects_config_focus_duration_and_subagents() {
        let default_cfg = json!({});
        assert!(!should_notify_attention_event(&default_cfg, true));
        assert!(should_notify_attention_event(&default_cfg, false));

        // Short foreground or short background turn without subagents -> no notify
        assert!(!should_notify_turn_finished(
            &default_cfg,
            true,
            Some(Duration::from_secs(30)),
            30_000,
            true
        ));
        assert!(!should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(4)),
            4_000,
            false
        ));

        // Background turn >= default 10s -> notify
        assert!(should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(10)),
            10_000,
            false
        ));

        // Background turn with subagents even if < 10s -> notify
        assert!(should_notify_turn_finished(
            &default_cfg,
            false,
            Some(Duration::from_secs(2)),
            2_000,
            true
        ));

        // Custom threshold & disabled notifications
        let custom_cfg = json!({"notify_min_secs": 3});
        assert!(should_notify_turn_finished(
            &custom_cfg,
            false,
            None,
            3_500,
            false
        ));
        let disabled_cfg = json!({"notifications_enabled": false});
        assert!(!should_notify_attention_event(&disabled_cfg, false));
        assert!(!should_notify_turn_finished(
            &disabled_cfg,
            false,
            Some(Duration::from_secs(60)),
            60_000,
            true
        ));
    }

    #[test]
    fn format_compare_summary_includes_timings_costs_and_errors() {
        let s1 = session::TurnSummary {
            backend: "claude".into(),
            model: "sonnet".into(),
            duration_ms: 12_400,
            cost_usd: 0.042,
            is_error: false,
            completed_seq: 1,
        };
        let s2 = session::TurnSummary {
            backend: "codex".into(),
            model: "".into(),
            duration_ms: 9_800,
            cost_usd: 0.0,
            is_error: true,
            completed_seq: 2,
        };
        let line = format_compare_summary(&[&s1, &s2]);
        assert_eq!(
            line,
            "Compare: claude:sonnet 12.4s ($0.0420) · codex 9.8s [error]"
        );
    }

    #[test]
    fn plugin_schema_discovery_with_cfg_respects_enablement() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "feather-m7-schema-{}-{nanos}",
            std::process::id()
        ));
        let proj = root.join("proj");
        let cfg_dir = root.join("cfg");
        let plug = proj.join(".feather-code/plugins/myplug");
        std::fs::create_dir_all(plug.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plug.join("schemas")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            plug.join(".feather-code/plugin.json"),
            r#"{"name":"myplug","version":"0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            plug.join("schemas/custom-team.json"),
            r#"{"name":"Custom Team","workers":[{"id":"w1","label":"W1"}]}"#,
        )
        .unwrap();

        let enabled_cfg = trust::trusting(&proj);
        assert!(orchestrator_schema::load_schema_with_cfg(
            "custom-team",
            &proj.to_string_lossy(),
            &cfg_dir,
            &enabled_cfg
        )
        .is_some());
        assert!(orchestrator_schema::discover_schemas_with_cfg(
            &proj.to_string_lossy(),
            &cfg_dir,
            &enabled_cfg
        )
        .iter()
        .any(|s| s.slug == "custom-team"));

        let mut disabled_cfg = enabled_cfg.clone();
        plugins::set_plugin_enabled(&mut disabled_cfg, "myplug", false);
        assert!(orchestrator_schema::load_schema_with_cfg(
            "custom-team",
            &proj.to_string_lossy(),
            &cfg_dir,
            &disabled_cfg
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_checkpoint_finalize_and_compare_broadcast_state_flow() {
        let cfg = json!({
            "backend": "codex",
            "codex_path": "/dev/null/missing-codex-binary",
        });
        let mut s1 = Session::new(&cfg);
        s1.compare_group = Some("cmp-1".into());
        s1.broadcast = true;
        s1.last_turn_summary = Some(session::TurnSummary {
            backend: "codex".into(),
            model: "".into(),
            duration_ms: 500,
            cost_usd: 0.01,
            is_error: false,
            completed_seq: 1,
        });

        // Before a broadcast, clearing last_turn_summary prevents stale Compare notes.
        s1.last_turn_summary = None;
        s1.draft = "Compare prompt".into();
        let err = s1.send(&cfg, Arc::new(|_| {})).unwrap_err();
        assert!(!err.is_empty());
        assert!(s1.last_turn_summary.is_none());

        // Checkpoint finalization records exact block count before user event push.
        let mut s2 = Session::new(&json!({}));
        s2.pending_checkpoints.push(checkpoint::TurnCheckpoint {
            turn_index: 1,
            label: "Turn 1: hi".into(),
            prompt_text: "hi".into(),
            timestamp_secs: 100,
            transcript_blocks: 0,
            backend: "claude".into(),
            resume_id: String::new(),
            stats: checkpoint::UsageSnapshot::default(),
            storage: checkpoint::CheckpointStorage::None,
        });
        assert!(s2.finalize_checkpoint_blocks(1, 3));
        assert_eq!(s2.find_checkpoint(1).unwrap().transcript_blocks, 3);
    }

    #[test]
    fn typed_text_returns_to_the_tab_it_was_typed_for() {
        let mut tabs: Vec<Tab> = (1..=3)
            .map(|id| Tab::new(id, Session::new(&json!({}))))
            .collect();
        tabs[1].session.draft = "old".into();
        // Moved since it was shown.
        tabs.swap(0, 1);
        store_draft(&mut tabs, Some(2), "typed".into());
        assert_eq!(tabs[0].session.draft, "typed");
        assert!(tabs[1..].iter().all(|t| t.session.draft.is_empty()));
        // Closed since, or nothing shown yet.
        store_draft(&mut tabs, Some(9), "lost".into());
        store_draft(&mut tabs, None, String::new());
        assert_eq!(tabs[0].session.draft, "typed");
        assert!(tabs[1..].iter().all(|t| t.session.draft.is_empty()));
    }

    #[test]
    fn lines_wait_for_history_that_is_still_loading() {
        let mut tab = Tab::new(1, Session::new(&json!({})));
        let (_tx, rx) = mpsc::sync_channel(1);
        tab.replay = Some(rx);
        tab.show(&json!({"kind": "note"}));
        assert_eq!(tab.held.len(), 1);
        tab.replay = None;
        tab.show(&json!({"kind": "note"}));
        assert_eq!(tab.held.len(), 1);
    }

    #[test]
    fn permission_summary_always_shows_tool_and_input() {
        let input = json!({"command": "rm -rf build"});
        let text = permission_summary("Bash", " Clean up ", &input);
        assert!(text.starts_with("Clean up\n\nBash:\n"));
        assert!(text.contains("rm -rf build"));
        assert_eq!(permission_summary("Read", "", &Value::Null), "Read");
        assert_eq!(permission_summary("Run", "", &json!("ls")), "Run:\nls");
        let long = permission_summary("Bash", "", &json!("é".repeat(20_000)));
        assert!(long.len() < MAX_PERMISSION_TEXT + 60);
        assert!(long.ends_with("more bytes not shown"));
    }

    #[test]
    fn discard_prompt_names_the_worktree() {
        let mut wt = orchestrator::WorktreeRecord {
            subagent_id: "sub-1".into(),
            label: "Reviewer".into(),
            repo_root: "/r".into(),
            worktree_path: "/w/sub-1".into(),
            base_oid: None,
        };
        let text = discard_worktree_prompt("sub-1", Some(&wt));
        assert!(text.contains("\"Reviewer\"") && text.ends_with("/w/sub-1"));
        wt.label.clear();
        assert!(discard_worktree_prompt("sub-1", Some(&wt)).contains("\"sub-1\""));
        assert!(discard_worktree_prompt("gone", None).contains("\"gone\""));
    }

    #[test]
    fn inspector_scan_expires_with_age_and_context() {
        let cfg = json!({"a": 1});
        let scan = InspectorScan {
            cwd: "/p".into(),
            backend: "claude".into(),
            cfg: cfg.clone(),
            at: Instant::now(),
            plugins_summary: String::new(),
            mcp_names: vec![],
            agents: vec![],
            schemas: vec![],
            context: vec![],
        };
        let now = scan.at + Duration::from_secs(3);
        assert!(scan.is_current("/p", "claude", &cfg, now));
        assert!(!scan.is_current("/q", "claude", &cfg, now));
        assert!(!scan.is_current("/p", "codex", &cfg, now));
        assert!(!scan.is_current("/p", "claude", &json!({"a": 2}), now));
        assert!(!scan.is_current("/p", "claude", &cfg, scan.at + InspectorScan::MAX_AGE));
    }

    #[test]
    fn max_compare_group_seq_seeds_from_restored_cmp_groups() {
        assert_eq!(max_compare_group_seq(std::iter::empty()), 0);
        assert_eq!(
            max_compare_group_seq(["cmp-1", "cmp-4", "other", "cmp-bad", "cmp-2"].into_iter()),
            4
        );
    }
}
