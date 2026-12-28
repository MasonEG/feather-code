//! One tab owns a backend. Only the GUI thread mutates the tab; reader threads post events.
//! This file holds the `Session` struct, its constructors and backend switching.
use crate::backends::{self, Attachment, Backend, Emit, StartOpts};
use crate::checkpoint::{CheckpointStorage, TurnCheckpoint, UsageSnapshot};
use crate::inspector::AgentAttribution;
use crate::orchestrator::{Orchestrator, ParentContext};
use crate::orchestrator_schema::{MultiAgentSchema, DEFAULT_SCHEMA_SLUG};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod archive;
mod checkpoints;
mod context;
mod events;
mod permissions;
mod send;
mod snapshot;
mod start;
mod stop;
#[cfg(test)]
mod tests_support;
mod traces;
mod usage;

use crate::util::expand;
use archive::{next_archive_session_key, ArchiveDelta};
pub use context::short_tokens;
use context::ContextUse;
use permissions::PendingMainPermission;
use send::SentTurn;
use traces::{BgTask, NativeSubagentTrace};
pub use usage::TurnSummary;
use usage::{format_rate_limits, BudgetConfig, BudgetStatus, UsageTotals};

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Returns `true` if `path` points inside a Claude Code `.claude/projects` directory.
pub fn is_claude_transcript_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let comps: Vec<_> = Path::new(trimmed)
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => os.to_str(),
            _ => None,
        })
        .collect();
    comps
        .windows(2)
        .any(|w| w[0] == ".claude" && w[1] == "projects")
}

pub struct Session {
    pub backend: String,
    pub cwd: String,
    pub model: String,
    pub effort: String,
    pub acp_effort: Value,
    pub acp_modes: Value,
    pub claude_efforts: Value,
    pub mode: String,
    pub agent: String,
    pub schema: String,
    /// The cards of the inspector's Status tab that are open in this chat.
    pub open_sections: BTreeSet<String>,
    /// Per-session custom system prompt override (`None` inherits endpoint default on API backends;
    /// `Some("")` explicitly clears the prompt for this session).
    pub system_prompt: Option<String>,
    /// Per-session override for auto-including workspace rules on API backends (`None` inherits endpoint default).
    pub include_workspace_rules: Option<bool>,
    /// Cached orchestrator system-prompt suffix so live system-prompt updates preserve it.
    pub(crate) orch_prompt_block: String,
    pub resume: String,
    pub history_path: String,
    pub title: String,
    pub draft: String,
    pub attachments: Vec<Attachment>,
    pub queue: VecDeque<(String, Vec<Attachment>)>,
    pub bg_tasks: Vec<BgTask>,
    pub native_subagents: HashMap<String, NativeSubagentTrace>,
    pub native_subagent_order: Vec<String>,
    pub rate_limits_summary: String,
    pub last_duration_ms: u64,
    context: ContextUse,
    /// What an ACP agent calls its command for compacting.
    compact_command: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub total_cost_usd: f64,
    /// Part of `total_cost_usd` that the current Claude process has reported (it reports a running total).
    process_cost_usd: f64,
    pub subagent_cost_usd: f64,
    pub subagent_input_tokens: u64,
    pub subagent_output_tokens: u64,
    subagent_anon_cost_usd: f64,
    subagent_costs: HashMap<String, f64>,
    pub exited: bool,
    pub attribution: AgentAttribution,
    pub orchestrator: Option<Arc<Orchestrator>>,
    pub running: bool,
    pub live: Option<Arc<dyn Backend>>,
    selections: Value,
    pub fork: bool,
    pub fork_context: String,
    pub checkpoints: Vec<TurnCheckpoint>,
    pub pending_checkpoints: Vec<TurnCheckpoint>,
    pub turn_started_at: Option<Instant>,
    pub last_turn_duration: Option<Duration>,
    pub pending_main_perms: Vec<PendingMainPermission>,
    pub compare_group: Option<String>,
    pub broadcast: bool,
    pub last_turn_summary: Option<TurnSummary>,
    pub budget: BudgetConfig,
    last_sent: Option<SentTurn>,
    /// Whether an ACP agent's replay of the resumed conversation is the only copy to show; None = not checked yet.
    show_replay: Option<bool>,
    last_turn_is_error: bool,
    generation: u64,
    turns_sent: u64,
    /// A command went out first, so what belongs before the first message still has to go.
    preamble_due: bool,
    plugin_registry: Option<crate::plugins::PluginRegistry>,
    trusted_project: bool,
    tool_names: crate::plugin_bridge::ToolNames,
    /// The generated --mcp-config file of the running backend; it may hold secrets.
    mcp_file: String,
    archive_key: String,
    archive_meta_written: bool,
    archive_delta_buf: Option<ArchiveDelta>,
    local_archive_dir: Option<PathBuf>,
    checkpoint_dir: Option<PathBuf>,
    /// Agents told to stop, and when: they may take a moment to exit.
    stopping: Vec<(u32, Instant)>,
    /// Prompt that the last rewind put into the draft.
    rewound_draft: String,
    /// The files from before the last rewind.
    pub rewind_undo: Option<CheckpointStorage>,
}

/// Saved cards, or the only one that a new chat opens with.
fn open_sections(saved: &Value) -> BTreeSet<String> {
    let mut set: BTreeSet<String> = serde_json::from_value(saved.clone())
        .unwrap_or_else(|_| BTreeSet::from(["session".into()]));
    // Migrate legacy "controls" section key to unified "session" card.
    if set.remove("controls") {
        set.insert("session".into());
    }
    set
}

impl Session {
    pub fn new(cfg: &Value) -> Self {
        Self::restore(&Value::Null, cfg)
    }

    pub fn restore(s: &Value, cfg: &Value) -> Self {
        let backend = s["backend"]
            .as_str()
            .or(cfg["backend"].as_str())
            .unwrap_or("claude");
        // A tab or setting from a version that ran another agent. Its thread and options mean nothing to Claude.
        let retired = !backends::is_known(backend);
        let backend = if retired { "claude" } else { backend };
        let cwd = s["cwd"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or(cfg["cwd"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("~");
        let schema = s
            .get("schema")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(DEFAULT_SCHEMA_SLUG)
            .to_string();
        let fork_context = s["fork_context"].as_str().unwrap_or_default().to_string();
        let compare_group = s
            .get("compare_group")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from);
        let broadcast = s["broadcast"] == true;
        let budget: BudgetConfig = s
            .get("budget")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        // A fork starts its own count.
        let usage: UsageTotals = s
            .get("usage")
            .filter(|_| s["fork"] != true)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        #[cfg(not(test))]
        let local_archive_dir = Some(crate::history::local_archive_dir());
        #[cfg(test)]
        let local_archive_dir = None;

        let mut tab = Self {
            cwd: expand(cwd),
            title: s["title"].as_str().unwrap_or_default().into(),
            draft: s["draft"].as_str().unwrap_or_default().into(),
            history_path: s["historyPath"]
                .as_str()
                .or(s["path"].as_str())
                .unwrap_or_default()
                .into(),
            agent: s["agent"].as_str().unwrap_or_default().into(),
            schema,
            open_sections: open_sections(&s["open_sections"]),
            system_prompt: s
                .get("system_prompt")
                .and_then(Value::as_str)
                .map(String::from),
            include_workspace_rules: s.get("include_workspace_rules").and_then(Value::as_bool),
            orch_prompt_block: String::new(),
            selections: s["selections"]
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into(),
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            acp_effort: Value::Null,
            acp_modes: Value::Null,
            claude_efforts: Value::Null,
            mode: String::new(),
            resume: String::new(),
            attachments: Vec::new(),
            queue: VecDeque::new(),
            bg_tasks: Vec::new(),
            native_subagents: HashMap::new(),
            native_subagent_order: Vec::new(),
            rate_limits_summary: String::new(),
            last_duration_ms: 0,
            context: s
                .get("context")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
            compact_command: None,
            preamble_due: false,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_read_tokens: usage.cache_read_tokens,
            cache_write_tokens: usage.cache_write_tokens,
            total_cost_usd: usage.cost_usd,
            process_cost_usd: 0.0,
            subagent_cost_usd: usage.subagent_cost_usd,
            subagent_input_tokens: usage.subagent_input_tokens,
            subagent_output_tokens: usage.subagent_output_tokens,
            // Not under their ids: a new orchestrator numbers its subagents from the start again.
            subagent_anon_cost_usd: usage.subagent_cost_usd,
            subagent_costs: HashMap::new(),
            exited: false,
            attribution: AgentAttribution::new(),
            orchestrator: None,
            live: None,
            running: false,
            fork: false,
            fork_context,
            checkpoints: Vec::new(),
            pending_checkpoints: Vec::new(),
            turn_started_at: None,
            last_turn_duration: None,
            pending_main_perms: Vec::new(),
            compare_group,
            broadcast,
            last_turn_summary: None,
            budget,
            last_sent: None,
            show_replay: None,
            last_turn_is_error: false,
            generation: 0,
            turns_sent: 0,
            plugin_registry: None,
            trusted_project: false,
            tool_names: Default::default(),
            mcp_file: String::new(),
            archive_key: String::new(),
            archive_meta_written: false,
            archive_delta_buf: None,
            local_archive_dir,
            checkpoint_dir: None,
            stopping: Vec::new(),
            rewound_draft: String::new(),
            rewind_undo: None,
        };
        if retired {
            tab.select(backend, &json!({"fork": s["fork"]}), cfg);
        } else {
            tab.select(backend, s, cfg);
        }
        // A few older snapshots kept the Claude transcript ID after switching CLIs.
        // Only clear `resume` when `history_path` is a Claude `.claude/projects` path,
        // preserving resume IDs for local archive and Codex/Antigravity/ACP transcripts.
        if backend != "claude" && is_claude_transcript_path(&tab.history_path) {
            let transcript_id = Path::new(&tab.history_path)
                .file_stem()
                .and_then(|x| x.to_str());
            if transcript_id == Some(tab.resume.as_str()) {
                tab.resume.clear();
                if backend == "codex" && tab.model == "gpt-5.2-codex" {
                    let models = backends::codex::models();
                    if !models.is_empty() && !models.contains(&tab.model) {
                        tab.model = cfg["codex_model"].as_str().unwrap_or_default().into();
                    }
                }
            }
            let source = s["sourceId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .or(transcript_id);
            if let Some(id) = source.filter(|_| tab.selections["claude"]["resume"].is_null()) {
                tab.selections["claude"]["resume"] = json!(id);
            }
        } else if backend != "claude" {
            if let Some(id) = s["sourceId"]
                .as_str()
                .filter(|v| !v.is_empty() && tab.selections["claude"]["resume"].is_null())
            {
                tab.selections["claude"]["resume"] = json!(id);
            }
        }
        tab.archive_key = if !tab.resume.trim().is_empty() {
            tab.resume.trim().to_string()
        } else {
            next_archive_session_key()
        };
        if let Some(attachments) = s.get("attachments") {
            tab.attachments = serde_json::from_value(attachments.clone()).unwrap_or_default();
        }
        tab
    }

    fn select(&mut self, backend: &str, saved: &Value, cfg: &Value) {
        self.backend = backend.into();
        let mode = match backend {
            "codex" => cfg["sandbox"]
                .as_str()
                .unwrap_or("workspace-write")
                .to_string(),
            "claude" => cfg["permission_mode"]
                .as_str()
                .unwrap_or("default")
                .to_string(),
            "antigravity" => cfg["antigravity_mode"]
                .as_str()
                .unwrap_or("default")
                .to_string(),
            b if backends::api::is_api_backend(b) => backends::api::default_mode_for_api(b, cfg),
            _ => "default".to_string(),
        };
        self.mode = saved["mode"].as_str().map(String::from).unwrap_or(mode);
        let default_model = if backends::api::is_api_backend(backend) {
            backends::api::default_model_for_api(backend, cfg)
        } else {
            cfg[format!("{backend}_model")]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        self.model = saved["model"]
            .as_str()
            .map(String::from)
            .unwrap_or(default_model);
        self.effort = saved["effort"].as_str().unwrap_or_default().into();
        self.resume = saved["resume"]
            .as_str()
            .or(saved["native_id"].as_str())
            .unwrap_or_default()
            .into();
        self.fork = saved["fork"] == true;
        self.show_replay = None;
    }

    /// Opens a card of the inspector's Status tab, or closes it if it is open.
    pub fn toggle_section(&mut self, key: &str) {
        if !self.open_sections.remove(key) {
            self.open_sections.insert(key.into());
        }
    }

    /// Opens the cards that were open when `closed`, a saved form of this chat, was put away.
    pub fn take_sections(&mut self, closed: &Value) {
        self.open_sections = open_sections(&closed["open_sections"]);
    }

    pub fn switch_backend(&mut self, backend: &str, cfg: &Value) {
        if self.backend == backend {
            return;
        }
        self.stop();
        self.selections[&self.backend] = json!({
            "resume": self.resume, "model": self.model, "effort": self.effort, "mode": self.mode, "fork": self.fork
        });
        self.select(backend, &self.selections[backend].clone(), cfg);
        // What the other agent said about itself. This one has yet to say.
        self.rate_limits_summary.clear();
        self.compact_command = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_of_a_retired_agent_opens_on_claude_without_its_thread() {
        let cfg = json!({"backend": "retired", "claude_model": "opus"});
        let saved = json!({
            "backend": "retired", "resume": "r-1", "model": "old", "mode": "odd",
            "draft": "Hello", "historyPath": "/archive/retired/r-1.jsonl"
        });
        let tab = Session::restore(&saved, &cfg);
        assert_eq!(
            (tab.backend.as_str(), tab.model.as_str()),
            ("claude", "opus")
        );
        assert_eq!(tab.mode, "default");
        assert!(tab.resume.is_empty());
        assert_eq!(tab.draft, "Hello");
        assert_eq!(tab.history_path, "/archive/retired/r-1.jsonl");
        assert_eq!(Session::new(&cfg).backend, "claude");
    }

    #[test]
    fn switching_preserves_the_right_thread_and_model() {
        let cfg = json!({"codex_model":"test-model", "sandbox":"read-only"});
        let saved =
            json!({"backend":"claude","resume":"original","model":"sonnet","effort":"medium"});
        let mut tab = Session::restore(&saved, &cfg);
        tab.rate_limits_summary = "five_hour: 42%".into();
        tab.compact_command = Some("/compress".into());
        tab.switch_backend("codex", &cfg);
        assert!(tab.rate_limits_summary.is_empty());
        assert_eq!(tab.compact_command(), None);
        assert!(tab.resume.is_empty());
        assert_eq!(tab.model, "test-model");
        assert_eq!(tab.mode, "read-only");
        assert!(tab.effort.is_empty());
        tab.set_effort("high").unwrap();
        tab.resume = "second".into();
        let mut restored = Session::restore(&tab.snapshot(), &cfg);
        restored.switch_backend("claude", &cfg);
        assert_eq!(restored.resume, "original");
        assert_eq!(restored.model, "sonnet");
        assert_eq!(restored.effort, "medium");
        restored.switch_backend("codex", &cfg);
        assert_eq!(restored.resume, "second");
        assert_eq!(restored.effort, "high");
    }

    #[test]
    fn restore_preserves_non_claude_resume_fork_and_cleans_only_claude_paths() {
        let cfg = json!({});

        // Codex local archive path with stem == resume MUST NOT clear resume, and fork is preserved.
        let codex_saved = json!({
            "backend": "codex",
            "cwd": "/tmp",
            "resume": "rollout-123",
            "historyPath": "/home/user/.local/share/feather-code/history/codex/rollout-123.jsonl",
            "fork": true,
            "fork_context": "Prior codex context",
            "compare_group": "cmp-1",
            "broadcast": true,
            "budget": {
                "warn_cost_usd": 1.25,
                "max_cost_usd": 5.0,
                "warn_tokens": 1000,
                "max_tokens": 5000
            }
        });
        let codex = Session::restore(&codex_saved, &cfg);
        assert_eq!(codex.resume, "rollout-123");
        assert!(codex.fork);
        assert_eq!(codex.fork_context, "Prior codex context");
        assert_eq!(codex.compare_group.as_deref(), Some("cmp-1"));
        assert!(codex.broadcast);
        assert_eq!(codex.budget.max_cost_usd, Some(5.0));

        // Roundtrip through snapshot() -> Session::restore()
        let codex_rt = Session::restore(&codex.snapshot(), &cfg);
        assert_eq!(codex_rt.resume, "rollout-123");
        assert!(codex_rt.fork);
        assert_eq!(codex_rt.fork_context, "Prior codex context");
        assert_eq!(codex_rt.compare_group.as_deref(), Some("cmp-1"));
        assert!(codex_rt.broadcast);
        assert_eq!(codex_rt.budget.warn_tokens, Some(1000));

        // ACP, Antigravity paths with stem == resume MUST NOT clear resume.
        for (backend, path, id) in [
            ("acp", "/home/u/.openclaw/sessions/acp-42.jsonl", "acp-42"),
            (
                "antigravity",
                "/home/u/.local/share/feather-code/history/antigravity/agy-9.jsonl",
                "agy-9",
            ),
        ] {
            let s = Session::restore(
                &json!({
                    "backend": backend,
                    "resume": id,
                    "historyPath": path,
                    "fork": true,
                }),
                &cfg,
            );
            assert_eq!(s.resume, id, "backend {backend} should keep resume");
            assert!(s.fork, "backend {backend} should preserve fork");
        }

        // Legacy Claude transcript path under .claude/projects DOES clear resume when switched to another CLI.
        let legacy = Session::restore(
            &json!({
                "backend": "codex",
                "resume": "claude-uuid-1",
                "historyPath": "/home/u/.claude/projects/proj-a/claude-uuid-1.jsonl",
            }),
            &cfg,
        );
        assert!(legacy.resume.is_empty());
        assert_eq!(legacy.selections["claude"]["resume"], "claude-uuid-1");
    }
}
