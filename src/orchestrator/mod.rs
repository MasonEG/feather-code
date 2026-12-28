//! Per-session multi-agent orchestration runtime: private `0600` Unix domain socket
//! server, NDJSON RPC handler for the bridge methods, atomic concurrent/session/slot
//! limit & depth enforcement, `Backend` spawning, `SubagentStart`/`SubagentStop` hook
//! dispatch, `AgentDef` attachment, and `git worktree` isolation.

use crate::agents::{claude_agents_arg, AgentDef};
use crate::backends::acp::Acp;
use crate::backends::claude::Claude;
use crate::backends::codex::Codex;
use crate::backends::{Backend, Emit, StartOpts};
use crate::hooks;
use crate::mcp;
use crate::orchestrator_schema::{ContactScope, MultiAgentSchema, WorkerSlot};
use crate::platform::{set_mode, UnixListener, UnixStream};
use crate::plugin_bridge::{
    inject_orchestrator_opts, prepend_agent_instructions, prepend_orchestrator_instructions,
    OrchestratorContext,
};
use crate::plugins::PluginRegistry;
use crate::worktrees;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

mod activity;
mod chat;
mod control;
mod events;
mod finishing;
mod identity;
mod interview;
mod messaging;
mod permissions;
mod profiles;
mod record;
mod run_log;
mod server;
mod spawn;
#[cfg(test)]
mod tests;
mod types;
mod waiting;
mod worktree;

pub use activity::describe_tool;
use activity::{LiveLog, RunningTool};
use chat::ChatLog;
use events::run_stop_hook;
use identity::new_token;
#[cfg(test)]
pub use interview::parse_interview_request;
pub use interview::{
    build_interview_summary, InterviewAnswer, InterviewHandler, InterviewOption, InterviewQuestion,
    InterviewRequest, InterviewResponse, QuestionKind, DEFAULT_INTERVIEW_TIMEOUT_MS,
};
use permissions::cap_permission_mode;
use profiles::{format_slot_summary, resolve_slot};
pub use profiles::{reports_cost, reports_cost_for};
use record::subtree;
use run_log::RunLog;
use server::handle_connection;
pub use server::socket_path;
use spawn::reserve_global_slot;
pub use spawn::spawn_real_backend;
pub use types::{
    AgentMessage, BackendSpawner, ChatPost, ChatView, CheckResult, OrchestratorOptions,
    ParentContext, PendingPermission, SlotUsageSnapshot, SubagentSnapshot, WorktreeRecord,
    GLOBAL_CHAT, SIBLINGS_CHAT,
};
use worktree::{create_git_worktree, wants_worktree, WorktreeGuard};

const MAX_LIVE_LINES: usize = 500;

/// Finished children whose process stays loaded for a follow-up message. Each one also holds its MCP servers.
const MAX_IDLE_LIVE: usize = 3;

/// How long closing a tab waits for stopped agents to exit before their worktrees are judged.
const EXIT_WAIT: Duration = Duration::from_secs(2);

const UNLOADED: &str = "is no longer loaded and cannot be resumed. Spawn a new subagent and include the context it needs";

const SHUTTING_DOWN: &str = "Orchestrator session is shutting down";

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 300_000;

fn default_true() -> bool {
    true
}

struct SubagentRecord {
    id: String,
    slot_id: String,
    hook_target: String,
    label: String,
    parent_id: Option<String>,
    depth: usize,
    can_orchestrate: bool,
    system_prompt: String,
    backend: String,
    model: String,
    effort: String,
    permission_mode: String,
    cwd: String,
    worktree_path: Option<String>,
    repo_root: Option<String>,
    base_oid: Option<String>,
    status: String,
    active_counted: bool,
    stop_hook_fired: bool,
    turns_sent: u64,
    started_at: Instant,
    finished_at: Option<Instant>,
    duration_ms: u64,
    output: String,
    streaming_delta: bool,
    error: Option<String>,
    tool_count: usize,
    live_lines: LiveLog,
    running_tools: Vec<RunningTool>,
    last_event: Instant,
    /// It has done something this turn, so an idle report is about this turn and not a late one about the last.
    turn_active: bool,
    /// How long it has waited for approvals in all.
    approval_wait_ms: u64,
    /// The usage the backend reported for the last turn.
    usage: Value,
    files_touched: Vec<String>,
    parent_cwd: String,
    trusted_project: bool,
    cfg: Value,
    live: Option<Arc<dyn Backend>>,
    /// The stopped backend, if the conversation exists only in its memory.
    parked: Option<Arc<dyn Backend>>,
    /// The ACP agent said that it can reopen a conversation.
    can_reopen: bool,
    /// Who stopped it: "user", "main", "budget" or a subagent id.
    stopped_by: Option<String>,
    /// The user stopped it and has not written since, so no agent may start it again.
    held: bool,
    /// Secret that identifies this child on the socket. Never log it or put it in a snapshot.
    token: String,
    /// Counts the processes this child has had; events from an earlier one are stale.
    gen: u64,
    /// The backend's own session id, for resuming after the process was unloaded.
    native_id: String,
    start_opts: StartOpts,
    /// Process groups of the last stopped backend, which may still be exiting.
    last_pids: Vec<u32>,
    bg_tasks: usize,
    /// Cost of earlier processes: a resumed one counts from zero again.
    cost_base: f64,
    cost_seen: f64,
    /// Callers ("" is the main session) that already received this turn's result.
    delivered_to: HashSet<String>,
    worktree: Option<worktrees::Record>,
    /// The turn ended well, but unread messages or the slot's check come before it counts as completed.
    finishing: bool,
    /// The backend reported idle since the turn ended, so it can take the next one.
    settled: bool,
    /// Where the present turn's text starts in `output`.
    turn_start: usize,
    inbox: Vec<AgentMessage>,
    /// Turns that other agents' messages started since the parent last gave work.
    peer_turns: usize,
    /// Seq of the last chat post it has seen.
    chat_seen: u64,
    /// The slot's `contacts` setting: it may message every agent.
    contacts_everyone: bool,
    /// Agents that messaged or mentioned it, which it may therefore answer.
    heard_from: HashSet<String>,
    check: Option<CheckResult>,
    check_command: String,
    check_retries: usize,
    /// Process group of the check that is running.
    check_pid: Option<u32>,
}

/// The part of a record a follow-up message resets, kept to restore if the message cannot be sent.
struct PrevTurn {
    status: String,
    turns_sent: u64,
    stop_hook_fired: bool,
    started_at: Instant,
    finished_at: Option<Instant>,
    duration_ms: u64,
    output: String,
    turn_start: usize,
    peer_turns: usize,
    chat_seen: u64,
    check: Option<CheckResult>,
    delivered_to: HashSet<String>,
    stopped_by: Option<String>,
}

struct OrchState {
    schema_slug: String,
    schema: MultiAgentSchema,
    parent_ctx: ParentContext,
    next_seq: usize,
    pending_spawns: HashMap<usize, String>,
    subagents: Vec<SubagentRecord>,
    pending_permissions: Vec<PendingPermission>,
    /// Unread messages to the main session.
    main_inbox: Vec<AgentMessage>,
    chat: ChatLog,
    /// Bumped whenever everything is stopped, so spawns still in flight at that moment are undone.
    stop_epoch: u64,
}

/// Who is calling, as proven by the token. `id` is None for the main session.
#[derive(Clone, Debug, Default)]
struct Caller {
    id: Option<String>,
    depth: usize,
}

struct StopHookPayload {
    subagent_id: String,
    slot_id: String,
    hook_target: String,
    label: String,
    backend: String,
    model: String,
    cwd: String,
    parent_cwd: String,
    trusted_project: bool,
    cfg: Value,
    status: String,
    duration_ms: u64,
}

/// Per-session orchestrator runtime managing the Unix socket bridge and child backends.
pub struct Orchestrator {
    inner: Arc<OrchestratorInner>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

struct OrchestratorInner {
    tab_id: usize,
    sock_path: PathBuf,
    worktree_base: PathBuf,
    global_active: Arc<AtomicUsize>,
    parent_emit: Emit,
    spawner: BackendSpawner,
    interview_handler: Option<InterviewHandler>,
    state: Arc<(Mutex<OrchState>, Condvar)>,
    /// The main session's own token.
    token: String,
    run_log: Option<RunLog>,
    budget_exceeded: AtomicBool,
    shutdown: Arc<AtomicBool>,
    shutdown_signal: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for Orchestrator {
    fn drop(&mut self) {
        self.shutdown();
        for kept in self.cleanup_worktrees() {
            eprintln!("kept worktree {}: {}", kept.path, kept.reason);
        }
    }
}

impl Orchestrator {
    /// Start a new per-session orchestrator with custom spawner / path overrides (for testing).
    pub fn start_with_options(mut opts: OrchestratorOptions) -> Result<Self, String> {
        let sock_path = opts
            .sock_path_override
            .take()
            .unwrap_or_else(|| socket_path(opts.tab_id));
        if let Some(parent) = sock_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create socket dir {}: {e}", parent.display()))?;
            set_mode(parent, 0o700)
                .map_err(|e| format!("Failed to chmod 0700 {}: {e}", parent.display()))?;
        }
        if std::fs::symlink_metadata(&sock_path).is_ok() {
            let _ = std::fs::remove_file(&sock_path);
        }

        let listener = UnixListener::bind(&sock_path).map_err(|e| {
            format!(
                "Failed to bind orchestrator socket {}: {e}",
                sock_path.display()
            )
        })?;
        set_mode(&sock_path, 0o600)
            .map_err(|e| format!("Failed to chmod 0600 {}: {e}", sock_path.display()))?;

        let inner = Self::build_inner(opts, sock_path)?;
        let accept_inner = Arc::clone(&inner);
        let accept_thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if accept_inner.shutdown.load(Ordering::Acquire) {
                    break;
                }
                match stream {
                    Ok(s) => {
                        let conn_inner = Arc::clone(&accept_inner);
                        std::thread::spawn(move || handle_connection(conn_inner, s));
                    }
                    Err(_) => {
                        if accept_inner.shutdown.load(Ordering::Acquire) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            inner,
            accept_thread: Mutex::new(Some(accept_thread)),
        })
    }

    /// Exercise dispatch and worker startup without a transport in unit tests.
    #[cfg(test)]
    pub(crate) fn in_process(mut opts: OrchestratorOptions) -> Self {
        let path = opts.sock_path_override.take().expect("temporary test path");
        Self {
            inner: Self::build_inner(opts, path).unwrap(),
            accept_thread: Mutex::new(None),
        }
    }

    fn build_inner(
        opts: OrchestratorOptions,
        sock_path: PathBuf,
    ) -> Result<Arc<OrchestratorInner>, String> {
        let worktree_base = opts
            .worktree_base_override
            .unwrap_or_else(worktrees::default_base);
        let global_active = opts
            .global_active
            .unwrap_or_else(|| Arc::new(AtomicUsize::new(0)));
        let spawner = opts.spawner.unwrap_or_else(|| Arc::new(spawn_real_backend));

        if !opts.parent_ctx.config_dir.as_os_str().is_empty() {
            crate::mcp::remove_stale(&opts.parent_ctx.config_dir);
        }

        Ok(Arc::new(OrchestratorInner {
            token: new_token()?,
            run_log: RunLog::new(
                opts.tab_id,
                &opts.schema_slug,
                &opts.schema.name,
                &opts.parent_ctx,
            ),
            tab_id: opts.tab_id,
            sock_path,
            worktree_base,
            global_active,
            parent_emit: opts.parent_emit,
            spawner,
            interview_handler: opts.interview_handler,
            state: Arc::new((
                Mutex::new(OrchState {
                    schema_slug: opts.schema_slug,
                    schema: opts.schema,
                    parent_ctx: opts.parent_ctx,
                    next_seq: 0,
                    pending_spawns: HashMap::new(),
                    subagents: Vec::new(),
                    pending_permissions: Vec::new(),
                    main_inbox: Vec::new(),
                    chat: ChatLog::default(),
                    stop_epoch: 0,
                }),
                Condvar::new(),
            )),
            budget_exceeded: AtomicBool::new(false),
            shutdown: Arc::new(AtomicBool::new(false)),
            shutdown_signal: Arc::new((Mutex::new(false), Condvar::new())),
        }))
    }

    #[cfg(test)]
    pub fn tab_id(&self) -> usize {
        self.inner.tab_id
    }

    #[cfg(test)]
    pub fn sock_path(&self) -> &Path {
        &self.inner.sock_path
    }

    pub fn socket_path_str(&self) -> String {
        self.inner.sock_path.to_string_lossy().into_owned()
    }

    /// Returns a shared flag that flips to `true` when `Orchestrator::shutdown()` is called.
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.shutdown)
    }

    /// Returns a shared `(Mutex<bool>, Condvar)` notified immediately when `Orchestrator::shutdown()` is called.
    pub fn shutdown_signal(&self) -> Arc<(Mutex<bool>, Condvar)> {
        Arc::clone(&self.inner.shutdown_signal)
    }

    /// Key for the main session's MCP config file. The pid keeps two app instances apart.
    pub fn main_config_key(&self) -> String {
        format!("p{}-tab-{}", std::process::id(), self.inner.tab_id)
    }

    pub fn global_active_count(&self) -> usize {
        self.inner.global_active.load(Ordering::Acquire)
    }

    pub fn session_active_count(&self) -> usize {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running")
            .count()
    }

    pub fn schema_snapshot(&self) -> (String, MultiAgentSchema) {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        (st.schema_slug.clone(), st.schema.clone())
    }

    pub fn update_schema(&self, slug: String, schema: MultiAgentSchema) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        st.schema_slug = slug;
        st.schema = schema;
    }

    pub fn update_parent_options(&self, model: &str, effort: &str, mode: &str) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        let ctx = &mut st.parent_ctx;
        model.clone_into(&mut ctx.model);
        effort.clone_into(&mut ctx.effort);
        mode.clone_into(&mut ctx.mode);
    }

    pub fn update_parent_context(&self, ctx: ParentContext) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        st.parent_ctx = ctx;
    }

    pub fn update_parent_system_prompt(&self, prompt: String) {
        let (lock, _) = &*self.inner.state;
        let mut st = lock.lock().unwrap();
        st.parent_ctx.system_prompt = prompt;
    }

    pub fn orchestrator_context(&self) -> OrchestratorContext {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        let mut ctx = preview_orchestrator_context(&st.schema);
        ctx.sock_path = self.socket_path_str();
        ctx.token = self.inner.token.clone();
        ctx
    }

    #[cfg(test)]
    /// Dispatch one RPC method as the main session.
    pub fn dispatch_rpc(&self, method: &str, params: &Value) -> Result<Value, String> {
        self.inner.dispatch_rpc(&Caller::default(), method, params)
    }

    /// Cleanly stop all running subagents, stop the accept loop, and remove the socket file.
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        {
            let (sig_lock, sig_cvar) = &*self.inner.shutdown_signal;
            if let Ok(mut stopped) = sig_lock.lock() {
                *stopped = true;
            }
            sig_cvar.notify_all();
        }
        if let Some(handle) = self.accept_thread.lock().unwrap().take() {
            // The thread taking the handle must also wake the blocking accept.
            let _ = UnixStream::connect(&self.inner.sock_path);
            let _ = handle.join();
        }
        self.stop_all();
        let (lock, cvar) = &*self.inner.state;
        cvar.notify_all();
        // Spawns in flight undo themselves; give them a moment so none outlives the app.
        let st = lock.lock().unwrap();
        let (st, _) = cvar
            .wait_timeout_while(st, EXIT_WAIT, |st| !st.pending_spawns.is_empty())
            .unwrap();
        for r in &st.subagents {
            if !r.start_opts.mcp_config.is_empty() {
                let _ = std::fs::remove_file(&r.start_opts.mcp_config);
            }
        }
        let main_config = format!("mcp.generated.{}.json", self.main_config_key());
        let _ = std::fs::remove_file(st.parent_ctx.config_dir.join(main_config));
        drop(st);
        if std::fs::symlink_metadata(&self.inner.sock_path).is_ok() {
            let _ = std::fs::remove_file(&self.inner.sock_path);
        }
    }
}

/// Builds a token-free `OrchestratorContext` for previewing a multi-agent schema's instructions.
pub fn preview_orchestrator_context(schema: &MultiAgentSchema) -> OrchestratorContext {
    OrchestratorContext {
        sock_path: String::new(),
        token: String::new(),
        depth: 0,
        max_depth: schema.max_depth.max(1),
        parent_id: None,
        instructions: schema.orchestrator_instructions.clone(),
        slot_summary: format_slot_summary(schema, None),
        peer_messaging: schema.peer_messaging,
        contacts_everyone: false,
        siblings_chat: false,
        global_chat: schema.peer_messaging && schema.global_chat,
    }
}
