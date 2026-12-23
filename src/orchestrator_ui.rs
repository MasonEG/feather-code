//! Modal FLTK Schema Manager & Editor dialog for multi-agent orchestration schemas.

use crate::agents::AgentDef;
use crate::connections;
use crate::modal::{self, EmitTo};
use crate::orchestrator_schema::{
    self, default_same_model, delete_schema, discover_schemas_for_editor, save_schema, slugify,
    validate_slug, ContactScope, LoadedSchema, MultiAgentSchema, PermissionModePolicy, SchemaScope,
    SystemPromptPolicy, WorkerSlot, DEFAULT_SCHEMA_SLUG,
};
use crate::paint;
use crate::plugins::PluginRegistry;
use crate::theme::{self, Theme};
use crate::util::escape_menu_label;
use crate::util::shorten_home;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    dialog,
    enums::{Align, Event, Font, FrameType, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::Choice,
    misc::Spinner,
    prelude::*,
    text::{TextBuffer, TextEditor, WrapMode},
    window::Window,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const BACKENDS: &[(&str, &str)] = &[
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("gemini", "Gemini"),
    ("acp", "ACP"),
];

pub fn available_backends_for_cfg(cfg: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = BACKENDS
        .iter()
        .map(|(id, label)| ((*id).to_string(), (*label).to_string()))
        .collect();
    for ep in crate::backends::api::endpoints_from_cfg(cfg) {
        if !out.iter().any(|(id, _)| id == &ep.id) {
            out.push((ep.id, format!("{} (API)", ep.name)));
        }
    }
    out
}

pub const PERMISSION_MODES: &[&str] = &[
    "inherit",
    "default",
    "acceptEdits",
    "auto",
    "plan",
    "bypassPermissions",
    "workspace-write",
    "read-only",
    "danger-full-access",
    "auto_edit",
    "yolo",
];

pub const STANDARD_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

pub fn scope_tag(scope: SchemaScope) -> &'static str {
    match scope {
        SchemaScope::Builtin => "Built-in",
        SchemaScope::Plugin => "Plugin",
        SchemaScope::User => "User",
        SchemaScope::Project => "Project",
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SchemaEntry {
    pub slug: String,
    pub scope: SchemaScope,
    pub path: Option<PathBuf>,
    pub persisted: bool,
    pub disk_snapshot: Option<MultiAgentSchema>,
    pub schema: MultiAgentSchema,
}

impl SchemaEntry {
    pub fn from_loaded(loaded: LoadedSchema) -> Self {
        let persisted = loaded.path.is_some();
        let disk_snapshot = Some(loaded.schema.clone());
        Self {
            slug: loaded.slug,
            scope: loaded.scope,
            path: loaded.path,
            persisted,
            disk_snapshot,
            schema: loaded.schema,
        }
    }

    pub fn is_dirty(&self) -> bool {
        if !matches!(self.scope, SchemaScope::Builtin | SchemaScope::Plugin) && !self.persisted {
            return true;
        }
        match &self.disk_snapshot {
            Some(orig) => &self.schema != orig,
            None => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavePlan {
    pub scope: SchemaScope,
    pub slug_override: Option<String>,
}

#[derive(Clone, Debug)]
pub struct EditorState {
    pub entries: Vec<SchemaEntry>,
    pub selected_schema: usize,
    pub selected_slot: usize,
}

impl EditorState {
    pub fn from_discovered(loaded: Vec<LoadedSchema>, active_slug: &str) -> Self {
        let mut entries: Vec<SchemaEntry> =
            loaded.into_iter().map(SchemaEntry::from_loaded).collect();
        if entries.is_empty() {
            entries.push(SchemaEntry::from_loaded(LoadedSchema {
                slug: DEFAULT_SCHEMA_SLUG.to_string(),
                scope: SchemaScope::Builtin,
                path: None,
                schema: default_same_model(),
            }));
        }
        let selected_schema = entries
            .iter()
            .position(|e| e.slug == active_slug)
            .unwrap_or(0);
        Self {
            entries,
            selected_schema,
            selected_slot: 0,
        }
    }

    pub fn current_entry(&self) -> Option<&SchemaEntry> {
        self.entries.get(self.selected_schema)
    }

    pub fn current_entry_mut(&mut self) -> Option<&mut SchemaEntry> {
        self.entries.get_mut(self.selected_schema)
    }

    pub fn current_slot_mut(&mut self) -> Option<&mut WorkerSlot> {
        let slot_idx = self.selected_slot;
        self.current_entry_mut()
            .and_then(|e| e.schema.workers.get_mut(slot_idx))
    }

    pub fn can_delete_current(&self) -> bool {
        self.current_entry()
            .is_some_and(|e| !matches!(e.scope, SchemaScope::Builtin | SchemaScope::Plugin))
    }

    fn unique_name_and_slug(&self, base_name: &str) -> (String, String) {
        let existing_slugs: HashSet<&str> = self.entries.iter().map(|e| e.slug.as_str()).collect();
        let base_trimmed = if base_name.trim().is_empty() {
            "New Schema"
        } else {
            base_name.trim()
        };
        let mut n = 1usize;
        loop {
            let candidate_name = if n == 1 {
                base_trimmed.to_string()
            } else {
                format!("{base_trimmed} {n}")
            };
            let candidate_slug = slugify(&candidate_name);
            if !existing_slugs.contains(candidate_slug.as_str()) {
                return (candidate_name, candidate_slug);
            }
            n += 1;
        }
    }

    pub fn add_new_schema(&mut self) -> usize {
        let (name, slug) = self.unique_name_and_slug("Custom Schema");
        let schema = MultiAgentSchema {
            name,
            description: String::new(),
            orchestrator_instructions: String::new(),
            max_depth: 2,
            concurrent_cap_enabled: true,
            concurrent_cap: 10,
            session_limit: 10,
            permission_mode: PermissionModePolicy::Inherit,
            peer_messaging: true,
            siblings_chat: false,
            global_chat: false,
            warn_cost_usd: None,
            max_cost_usd: None,
            warn_tokens: None,
            max_tokens: None,
            workers: vec![WorkerSlot {
                id: "worker".to_string(),
                label: "Worker".to_string(),
                inherit_parent: true,
                purpose: "General-purpose worker slot.".to_string(),
                ..WorkerSlot::default()
            }],
        };
        self.entries.push(SchemaEntry {
            slug,
            scope: SchemaScope::User,
            path: None,
            persisted: false,
            disk_snapshot: None,
            schema,
        });
        self.selected_schema = self.entries.len() - 1;
        self.selected_slot = 0;
        self.selected_schema
    }

    pub fn duplicate_current_schema(&mut self) -> Option<usize> {
        let cur = self.current_entry()?.clone();
        let copy_base = format!("{} Copy", cur.schema.name.trim());
        let (name, slug) = self.unique_name_and_slug(&copy_base);
        let mut schema = cur.schema;
        schema.name = name;
        if schema.workers.is_empty() {
            schema.workers.push(WorkerSlot {
                id: "worker".to_string(),
                label: "Worker".to_string(),
                inherit_parent: true,
                ..WorkerSlot::default()
            });
        }
        let target_scope = match cur.scope {
            SchemaScope::Builtin | SchemaScope::Plugin => SchemaScope::User,
            other => other,
        };
        self.entries.push(SchemaEntry {
            slug,
            scope: target_scope,
            path: None,
            persisted: false,
            disk_snapshot: None,
            schema,
        });
        self.selected_schema = self.entries.len() - 1;
        self.selected_slot = 0;
        Some(self.selected_schema)
    }

    pub fn add_slot(&mut self) -> Option<usize> {
        let entry = self.current_entry_mut()?;
        let existing_ids: HashSet<String> = entry
            .schema
            .workers
            .iter()
            .map(|w| w.id.trim().to_string())
            .collect();
        let mut n = 1usize;
        let id = loop {
            let candidate = if n == 1 && !existing_ids.contains("worker") {
                "worker".to_string()
            } else {
                format!("worker-{}", n + 1)
            };
            if !existing_ids.contains(&candidate) {
                break candidate;
            }
            n += 1;
        };
        let label = format!("Worker {}", entry.schema.workers.len() + 1);
        entry.schema.workers.push(WorkerSlot {
            id,
            label,
            inherit_parent: true,
            ..WorkerSlot::default()
        });
        self.selected_slot = entry.schema.workers.len() - 1;
        Some(self.selected_slot)
    }

    pub fn remove_current_slot(&mut self) -> Result<usize, String> {
        let slot_idx = self.selected_slot;
        let Some(entry) = self.current_entry_mut() else {
            return Err("No schema selected.".to_string());
        };
        if entry.schema.workers.len() <= 1 {
            return Err("A schema must keep at least one worker slot.".to_string());
        }
        if slot_idx < entry.schema.workers.len() {
            entry.schema.workers.remove(slot_idx);
        }
        let new_len = entry.schema.workers.len();
        if self.selected_slot >= new_len {
            self.selected_slot = new_len.saturating_sub(1);
        }
        Ok(self.selected_slot)
    }

    pub fn apply_saved(&mut self, idx: usize, saved: LoadedSchema) {
        if let Some(entry) = self.entries.get_mut(idx) {
            entry.slug = saved.slug;
            entry.scope = saved.scope;
            entry.path = saved.path;
            entry.persisted = true;
            entry.disk_snapshot = Some(saved.schema.clone());
            entry.schema = saved.schema;
        }
    }

    pub fn reload_preserving_unsaved(&mut self, loaded: Vec<LoadedSchema>, select_slug: &str) {
        let unsaved: Vec<SchemaEntry> = self
            .entries
            .iter()
            .filter(|e| e.is_dirty())
            .cloned()
            .collect();
        let mut next: Vec<SchemaEntry> = loaded.into_iter().map(SchemaEntry::from_loaded).collect();
        for draft in unsaved {
            match next
                .iter_mut()
                .find(|e| e.slug == draft.slug && e.scope == draft.scope)
            {
                // Edits to a saved schema stay on top of the copy just read from disk.
                Some(entry) if draft.persisted || draft.disk_snapshot.is_some() => {
                    entry.schema = draft.schema;
                }
                // The name was taken on disk meanwhile; saving picks a free one.
                _ => next.push(draft),
            }
        }
        if next.is_empty() {
            next.push(SchemaEntry::from_loaded(LoadedSchema {
                slug: DEFAULT_SCHEMA_SLUG.to_string(),
                scope: SchemaScope::Builtin,
                path: None,
                schema: default_same_model(),
            }));
        }
        let pos = next.iter().position(|e| e.slug == select_slug).unwrap_or(0);
        self.entries = next;
        self.selected_schema = pos;
        let slot_len = self
            .current_entry()
            .map(|e| e.schema.workers.len())
            .unwrap_or(0);
        if self.selected_slot >= slot_len {
            self.selected_slot = slot_len.saturating_sub(1);
        }
    }
}

pub fn normalize_schema_for_save(schema: &MultiAgentSchema) -> MultiAgentSchema {
    let mut out = schema.clone();
    out.name = out.name.trim().to_string();
    out.description = out.description.trim().to_string();
    out.orchestrator_instructions = out.orchestrator_instructions.trim_end().to_string();
    out.max_depth = out.max_depth.clamp(1, 8);
    out.concurrent_cap = out.concurrent_cap.clamp(1, 100);
    out.session_limit = out.session_limit.clamp(1, 100);
    out.permission_mode =
        PermissionModePolicy::from_raw(out.permission_mode.as_opt_str().unwrap_or("inherit"));

    for w in &mut out.workers {
        w.id = w.id.trim().to_string();
        w.label = w.label.trim().to_string();
        w.backend = w.backend.trim().to_string();
        let trimmed_model = w.model.trim();
        w.model = if trimmed_model.eq_ignore_ascii_case("default") {
            String::new()
        } else {
            trimmed_model.to_string()
        };
        w.effort = w.effort.trim().to_string();
        w.purpose = w.purpose.trim().to_string();
        for list in [&mut w.tools, &mut w.disallowed_tools] {
            for t in list.iter_mut() {
                *t = t.trim().to_string();
            }
            list.retain(|t| !t.is_empty());
        }
        w.check_command = w.check_command.trim().to_string();
        w.check_retries = w.check_retries.min(orchestrator_schema::MAX_CHECK_RETRIES);
        w.session_limit = w.session_limit.map(|v| v.clamp(1, 100));
        w.concurrent_limit = w.concurrent_limit.map(|v| v.clamp(1, 100));
        w.permission_mode =
            PermissionModePolicy::from_raw(w.permission_mode.as_opt_str().unwrap_or("inherit"));
        w.agent_def = w
            .agent_def
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
            .map(str::to_string);
    }
    out
}

pub fn validate_schema(schema: &MultiAgentSchema) -> Result<(), String> {
    let name = schema.name.trim();
    if name.is_empty() {
        return Err("Schema name cannot be empty.".to_string());
    }
    let slug = slugify(name);
    validate_slug(&slug)?;

    if schema.orchestrator_instructions.len() > orchestrator_schema::MAX_INSTRUCTIONS {
        return Err("Orchestrator instructions cannot exceed 64 KB.".into());
    }
    if schema.max_depth == 0 || schema.max_depth > 8 {
        return Err("Max depth must be between 1 and 8.".to_string());
    }
    if schema.session_limit == 0 || schema.session_limit > 100 {
        return Err("Per-session limit must be between 1 and 100.".to_string());
    }
    if schema.concurrent_cap_enabled && (schema.concurrent_cap == 0 || schema.concurrent_cap > 100)
    {
        return Err("Concurrent max cap must be between 1 and 100.".to_string());
    }
    if let Some(w) = schema.warn_cost_usd {
        if !w.is_finite() || w <= 0.0 {
            return Err("Cost warning must be a finite number greater than 0.".to_string());
        }
    }
    if let Some(m) = schema.max_cost_usd {
        if !m.is_finite() || m <= 0.0 {
            return Err("Max cost cap must be a finite number greater than 0.".to_string());
        }
    }
    if let (Some(w), Some(m)) = (schema.warn_cost_usd, schema.max_cost_usd) {
        if w > m {
            return Err("Cost warning cannot exceed max cost cap.".to_string());
        }
    }
    if let Some(0) = schema.warn_tokens {
        return Err("Token warning must be greater than 0.".to_string());
    }
    if let Some(0) = schema.max_tokens {
        return Err("Max token cap must be greater than 0.".to_string());
    }
    if let (Some(w), Some(m)) = (schema.warn_tokens, schema.max_tokens) {
        if w > m {
            return Err("Token warning cannot exceed max token cap.".to_string());
        }
    }
    if schema.workers.is_empty() {
        return Err("Schema must define at least one worker slot.".to_string());
    }

    let mut seen_ids = HashSet::new();
    for (idx, w) in schema.workers.iter().enumerate() {
        let id = w.id.trim();
        if id.is_empty() {
            return Err(format!("Worker slot #{} ID cannot be empty.", idx + 1));
        }
        if id.contains(char::is_whitespace) {
            return Err(format!("Worker slot ID '{id}' cannot contain whitespace."));
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(format!("Duplicate worker slot ID '{id}'."));
        }
        if let Some(lim) = w.session_limit {
            if lim == 0 || lim > 100 {
                return Err(format!(
                    "Worker slot '{id}' session limit must be between 1 and 100."
                ));
            }
        }
        if let Some(cap) = w.concurrent_limit {
            if cap == 0 || cap > 100 {
                return Err(format!(
                    "Worker slot '{id}' concurrent cap must be between 1 and 100."
                ));
            }
        }
        if w.system_prompt.len() > orchestrator_schema::MAX_INSTRUCTIONS {
            return Err(format!(
                "Worker slot '{id}' system prompt cannot exceed 64 KB."
            ));
        }
        crate::tool_policy::check_names(&w.tools, &w.disallowed_tools)
            .map_err(|e| format!("Worker slot '{id}': {e}."))?;
        if w.check_retries > orchestrator_schema::MAX_CHECK_RETRIES {
            return Err(format!(
                "Worker slot '{id}' check retries cannot exceed {}.",
                orchestrator_schema::MAX_CHECK_RETRIES
            ));
        }
        if !w.inherit_parent && w.backend.trim().is_empty() {
            return Err(format!(
                "Worker slot '{id}' must select a backend or enable 'Inherit parent'."
            ));
        }
    }

    Ok(())
}

/// Resolves the target scope and slug when persisting edits (either via Save to User/Project
/// or automatically when clicking Use Schema with dirty/unsaved edits).
pub fn resolve_save_plan(
    entry: &SchemaEntry,
    explicit_scope: Option<SchemaScope>,
    cwd: &str,
) -> Result<SavePlan, String> {
    let scope = match explicit_scope {
        Some(SchemaScope::Builtin) => {
            return Err("Cannot save directly to Built-in scope.".to_string());
        }
        Some(SchemaScope::Plugin) => {
            return Err("Cannot save directly to Plugin scope.".to_string());
        }
        Some(SchemaScope::Project) => {
            if cwd.trim().is_empty() {
                return Err("Project working directory is empty.".to_string());
            }
            SchemaScope::Project
        }
        Some(SchemaScope::User) => SchemaScope::User,
        None => match entry.scope {
            SchemaScope::Project if !cwd.trim().is_empty() => SchemaScope::Project,
            SchemaScope::Project
            | SchemaScope::User
            | SchemaScope::Builtin
            | SchemaScope::Plugin => SchemaScope::User,
        },
    };

    let slug_override = if matches!(entry.scope, SchemaScope::Builtin | SchemaScope::Plugin) {
        // Customizing Built-in or Plugin saves as a User/Project override under the existing slug
        // if kept with the same name/slug, or under a newly derived slug if renamed.
        let derived = slugify(&entry.schema.name);
        let unchanged_name = entry
            .disk_snapshot
            .as_ref()
            .is_some_and(|d| d.name == entry.schema.name);
        if derived == entry.slug || unchanged_name {
            Some(entry.slug.clone())
        } else {
            None
        }
    } else if entry.persisted {
        Some(entry.slug.clone())
    } else {
        None
    };

    Ok(SavePlan {
        scope,
        slug_override,
    })
}

pub fn available_models_for_backend(cfg: &Value, backend: &str) -> Vec<String> {
    let cached = connections::cached_models(cfg, backend);
    let configured_default: Option<String> = if crate::backends::api::is_api_backend(backend) {
        let m = crate::backends::api::default_model_for_api(backend, cfg);
        (!m.trim().is_empty()).then_some(m)
    } else {
        cfg[format!("{backend}_model")]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let defaults: Vec<String> = match backend {
        "codex" => crate::backends::codex::models(),
        "gemini" => crate::backends::gemini::models(),
        "claude" => ["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .map(String::from)
            .collect(),
        b if crate::backends::api::is_api_backend(b) => {
            crate::backends::api::default_models_for_cfg(b, cfg)
        }
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for m in configured_default.into_iter().chain(cached).chain(defaults) {
        if !m.trim().is_empty() && seen.insert(m.clone()) {
            out.push(m);
        }
    }
    out
}

/// `model` if the newly chosen backend offers it (or if the backend has no known model list yet),
/// else empty for its default.
pub fn model_for_backend(cfg: &Value, backend: &str, model: &str) -> String {
    let model = model.trim();
    if model.is_empty() {
        return String::new();
    }
    let avail = available_models_for_backend(cfg, backend);
    if avail.is_empty() {
        return model.to_string();
    }
    avail.into_iter().find(|m| m == model).unwrap_or_default()
}

/// `effort` if the newly chosen backend and model offer it, else empty for the default.
pub fn effort_for_backend(backend: &str, model: &str, effort: &str) -> String {
    available_efforts_for_backend(backend, model, "")
        .into_iter()
        .map(|(value, _)| value)
        .find(|v| v == effort.trim())
        .unwrap_or_default()
}

pub fn available_efforts_for_backend(
    backend: &str,
    model: &str,
    current: &str,
) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "Default".to_string())];
    let mut seen = HashSet::new();
    seen.insert(String::new());

    let levels: Vec<String> = if backend == "codex" && !model.trim().is_empty() {
        crate::backends::codex::model_efforts()
            .remove(model.trim())
            .unwrap_or_else(|| STANDARD_EFFORTS.iter().map(|s| (*s).to_string()).collect())
    } else {
        STANDARD_EFFORTS.iter().map(|s| (*s).to_string()).collect()
    };

    for lvl in levels {
        if seen.insert(lvl.clone()) {
            out.push((lvl.clone(), lvl));
        }
    }
    let cur = current.trim();
    if !cur.is_empty() && seen.insert(cur.to_string()) {
        out.push((cur.to_string(), cur.to_string()));
    }
    out
}

pub fn permission_mode_choices(policy: &PermissionModePolicy) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = PERMISSION_MODES
        .iter()
        .map(|&m| (m.to_string(), m.to_string()))
        .collect();
    if let Some(custom) = policy.as_opt_str() {
        if !PERMISSION_MODES.contains(&custom) {
            out.push((custom.to_string(), custom.to_string()));
        }
    }
    out
}

pub fn agent_def_choices(
    agents: &[AgentDef],
    current: Option<&str>,
) -> Vec<(Option<String>, String)> {
    let mut out = vec![(None, "None".to_string())];
    let mut seen = HashSet::new();
    for a in agents {
        let key = if a.qualified_name.trim().is_empty() {
            a.name.trim().to_string()
        } else {
            a.qualified_name.trim().to_string()
        };
        if !key.is_empty() && seen.insert(key.clone()) {
            out.push((Some(key.clone()), key));
        }
    }
    if let Some(cur) = current.map(str::trim).filter(|s| !s.is_empty()) {
        if !seen.contains(cur) {
            out.push((Some(cur.to_string()), format!("{cur} (missing)")));
        }
    }
    out
}

pub fn format_schema_row(entry: &SchemaEntry) -> String {
    let name = if entry.schema.name.trim().is_empty() {
        entry.slug.as_str()
    } else {
        entry.schema.name.trim()
    };
    let dirty = if entry.is_dirty() { " *" } else { "" };
    esc(&format!("{name}{dirty}  [{}]", scope_tag(entry.scope)))
}

pub fn format_slot_row(slot: &WorkerSlot, idx: usize) -> String {
    let id = if slot.id.trim().is_empty() {
        format!("slot-{}", idx + 1)
    } else {
        slot.id.trim().to_string()
    };
    let label = if slot.label.trim().is_empty() {
        id.clone()
    } else {
        slot.label.trim().to_string()
    };
    let target = if slot.inherit_parent {
        "inherit parent".to_string()
    } else {
        let b = if slot.backend.trim().is_empty() {
            "?"
        } else {
            slot.backend.trim()
        };
        if slot.model.trim().is_empty() {
            b.to_string()
        } else {
            format!("{b} · {}", slot.model.trim())
        }
    };
    esc(&format!("{id} — {label} ({target})"))
}

// ---------------------------------------------------------------------------
// FLTK Widgets & Helpers
// ---------------------------------------------------------------------------

fn make_label(x: i32, y: i32, w: i32, h: i32, text: &str, theme: &Theme) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(&esc(text));
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f.set_label_size((theme.size - 1).max(12));
    f.set_label_color(theme.color("text"));
    f
}

fn make_heading(x: i32, y: i32, w: i32, h: i32, text: &str, theme: &Theme) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(&esc(text));
    f.set_align(Align::Left | Align::Inside | Align::Clip);
    f.set_label_font(Font::HelveticaBold);
    f.set_label_size(theme.size.max(13));
    f.set_label_color(theme.color("heading"));
    f
}

fn make_input(x: i32, y: i32, w: i32, h: i32, theme: &Theme) -> Input {
    let mut inp = Input::new(x, y, w, h, None);
    inp.set_frame(FrameType::ThinDownBox);
    inp.set_color(theme.color("field"));
    inp.set_text_color(theme.color("field_fg"));
    inp.set_cursor_color(theme.color("cursor"));
    inp.set_text_size((theme.size - 1).max(12));
    inp
}

fn make_spinner(x: i32, y: i32, w: i32, h: i32, min: f64, max: f64, theme: &Theme) -> Spinner {
    let mut sp = Spinner::new(x, y, w, h, None);
    sp.set_range(min, max);
    sp.set_step(1.0);
    sp.set_text_size((theme.size - 1).max(12));
    sp.set_color(theme.color("field"));
    sp.set_text_color(theme.color("field_fg"));
    sp
}

fn make_choice(x: i32, y: i32, w: i32, h: i32, theme: &Theme) -> Choice {
    let mut c = Choice::new(x, y, w, h, None);
    paint::choice(&mut c, theme);
    c
}

fn make_check(x: i32, y: i32, w: i32, h: i32, label: &str, theme: &Theme) -> CheckButton {
    let mut cb = CheckButton::new(x, y, w, h, None);
    cb.set_label(&esc(label));
    cb.set_label_size((theme.size - 1).max(12));
    cb.set_label_color(theme.color("text"));
    cb.set_color(theme.color("panel"));
    cb.set_selection_color(theme.color("accent"));
    cb
}

struct DialogWidgets {
    schema_list: HoldBrowser,
    del_btn: Button,

    // Schema settings
    name_inp: Input,
    desc_inp: Input,
    max_depth_spin: Spinner,
    session_limit_spin: Spinner,
    conc_cap_cb: CheckButton,
    conc_cap_spin: Spinner,
    peer_cb: CheckButton,
    siblings_chat_cb: CheckButton,
    global_chat_cb: CheckButton,
    schema_perm_choice: Choice,
    schema_perm_values: Vec<String>,
    warn_cost_inp: Input,
    max_cost_inp: Input,
    warn_tokens_inp: Input,
    max_tokens_inp: Input,
    instr_buf: TextBuffer,

    // Worker slots
    slot_list: HoldBrowser,
    rem_slot_btn: Button,
    slot_id_inp: Input,
    slot_label_inp: Input,
    slot_purpose_inp: Input,
    inherit_cb: CheckButton,
    backend_choice: Choice,
    backend_values: Vec<String>,
    effort_choice: Choice,
    effort_values: Vec<String>,
    model_choice: crate::model_picker::ModelField,
    slot_limit_cb: CheckButton,
    slot_limit_spin: Spinner,
    slot_cap_cb: CheckButton,
    slot_cap_spin: Spinner,
    slot_perm_choice: Choice,
    slot_perm_values: Vec<String>,
    worktree_cb: CheckButton,
    agent_choice: Choice,
    agent_values: Vec<Option<String>>,
    slot_sp_policy_choice: Choice,
    slot_sp_edit_btn: Button,
    inherit_orch_cb: CheckButton,
    tools_inp: Input,
    blocked_inp: Input,
    check_inp: Input,
    retries_spin: Spinner,
    contacts_choice: Choice,

    status_frame: Frame,
}

fn populate_choice(
    choice: &mut Choice,
    options: &[(String, String)],
    selected: &str,
) -> Vec<String> {
    choice.clear();
    let mut values = Vec::with_capacity(options.len());
    for (val, label) in options {
        choice.add_choice(&escape_menu_label(label));
        values.push(val.clone());
    }
    let idx = values.iter().position(|v| v == selected).unwrap_or(0);
    choice.set_value(idx as i32);
    values
}

fn populate_models_widget(
    widget: &mut crate::model_picker::ModelField,
    cfg: &Value,
    backend: &str,
    current_model: &str,
) {
    let mut list = available_models_for_backend(cfg, backend);
    let cur = current_model.trim();
    if !cur.is_empty() && !list.iter().any(|m| m == cur) {
        list.insert(0, cur.to_string());
    }
    widget.set_models(list);
    widget.set_value(cur);
}

fn populate_efforts_widget(
    choice: &mut Choice,
    backend: &str,
    model: &str,
    current_effort: &str,
) -> Vec<String> {
    let options = available_efforts_for_backend(backend, model, current_effort);
    populate_choice(choice, &options, current_effort.trim())
}

fn populate_agents_widget(
    choice: &mut Choice,
    agents: &[AgentDef],
    current_agent: Option<&str>,
) -> Vec<Option<String>> {
    let options = agent_def_choices(agents, current_agent);
    choice.clear();
    let mut values = Vec::with_capacity(options.len());
    for (val, label) in options {
        choice.add_choice(&escape_menu_label(&label));
        values.push(val);
    }
    let target = current_agent.map(str::trim).filter(|s| !s.is_empty());
    let idx = values
        .iter()
        .position(|v| v.as_deref() == target)
        .unwrap_or(0);
    choice.set_value(idx as i32);
    values
}

fn repopulate_schema_list(list: &mut HoldBrowser, state: &EditorState) {
    list.clear();
    for entry in &state.entries {
        list.add(&format_schema_row(entry));
    }
    if !state.entries.is_empty() {
        let pos = state.selected_schema.min(state.entries.len() - 1);
        list.select((pos + 1) as i32);
    }
}

fn repopulate_slot_list(list: &mut HoldBrowser, entry: &SchemaEntry, selected_slot: usize) {
    list.clear();
    for (idx, slot) in entry.schema.workers.iter().enumerate() {
        list.add(&format_slot_row(slot, idx));
    }
    if !entry.schema.workers.is_empty() {
        let pos = selected_slot.min(entry.schema.workers.len() - 1);
        list.select((pos + 1) as i32);
    }
}

fn sync_enablement(w: &mut DialogWidgets, state: &EditorState) {
    if state.can_delete_current() {
        w.del_btn.activate();
    } else {
        w.del_btn.deactivate();
    }
    w.del_btn.redraw();

    if w.conc_cap_cb.value() {
        w.conc_cap_spin.activate();
    } else {
        w.conc_cap_spin.deactivate();
    }
    w.conc_cap_spin.redraw();

    let can_remove_slot = state
        .current_entry()
        .is_some_and(|e| e.schema.workers.len() > 1);
    if can_remove_slot {
        w.rem_slot_btn.activate();
    } else {
        w.rem_slot_btn.deactivate();
    }
    w.rem_slot_btn.redraw();

    // The chats and wider contacts need messaging; their values are kept while it is off.
    if w.peer_cb.value() {
        w.siblings_chat_cb.activate();
        w.global_chat_cb.activate();
        w.contacts_choice.activate();
    } else {
        w.siblings_chat_cb.deactivate();
        w.global_chat_cb.deactivate();
        w.contacts_choice.deactivate();
    }
    w.siblings_chat_cb.redraw();
    w.global_chat_cb.redraw();
    w.contacts_choice.redraw();

    let inherit = w.inherit_cb.value();
    if inherit {
        w.backend_choice.deactivate();
        w.model_choice.deactivate();
        w.effort_choice.deactivate();
    } else {
        w.backend_choice.activate();
        w.model_choice.activate();
        w.effort_choice.activate();
    }
    w.backend_choice.redraw();
    w.model_choice.redraw();
    w.effort_choice.redraw();

    if w.slot_limit_cb.value() {
        w.slot_limit_spin.activate();
    } else {
        w.slot_limit_spin.deactivate();
    }
    w.slot_limit_spin.redraw();

    if w.slot_cap_cb.value() {
        w.slot_cap_spin.activate();
    } else {
        w.slot_cap_spin.deactivate();
    }
    w.slot_cap_spin.redraw();

    let sp_editable = matches!(w.slot_sp_policy_choice.value(), 2 | 3);
    if sp_editable {
        w.slot_sp_edit_btn.activate();
    } else {
        w.slot_sp_edit_btn.deactivate();
    }
    w.slot_sp_edit_btn.redraw();
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotFormSnapshot {
    pub id: String,
    pub label: String,
    pub purpose: String,
    pub inherit_parent: bool,
    pub backend: String,
    pub model: String,
    pub effort: String,
    pub override_session_limit: bool,
    pub session_limit: usize,
    pub override_concurrent_limit: bool,
    pub concurrent_limit: usize,
    pub permission_mode: String,
    pub worktree_isolation: bool,
    pub agent_def: Option<String>,
    pub inherit_orchestrator_instructions: bool,
    pub system_prompt_policy: SystemPromptPolicy,
    /// Comma-separated, as typed.
    pub tools: String,
    pub disallowed_tools: String,
    pub check_command: String,
    pub check_retries: usize,
    pub contacts: ContactScope,
}

fn split_tools(list: &str) -> Vec<String> {
    list.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn slot_to_form_snapshot(
    slot: &WorkerSlot,
    schema_session_limit: usize,
    default_backend: &str,
) -> SlotFormSnapshot {
    let backend = if slot.backend.trim().is_empty() {
        default_backend.trim().to_string()
    } else {
        slot.backend.trim().to_string()
    };
    let model = if slot.model.trim().is_empty() {
        "Default".to_string()
    } else {
        slot.model.trim().to_string()
    };
    let (override_session_limit, session_limit) = match slot.session_limit {
        Some(lim) => (true, lim.clamp(1, 100)),
        None => (false, schema_session_limit.clamp(1, 100)),
    };
    let (override_concurrent_limit, concurrent_limit) = match slot.concurrent_limit {
        Some(cap) => (true, cap.clamp(1, 100)),
        None => (false, 1),
    };
    SlotFormSnapshot {
        id: slot.id.clone(),
        label: slot.label.clone(),
        purpose: slot.purpose.clone(),
        inherit_parent: slot.inherit_parent,
        backend,
        model,
        effort: slot.effort.trim().to_string(),
        override_session_limit,
        session_limit,
        override_concurrent_limit,
        concurrent_limit,
        permission_mode: slot
            .permission_mode
            .as_opt_str()
            .unwrap_or("inherit")
            .to_string(),
        worktree_isolation: slot.worktree_isolation,
        agent_def: slot.agent_def.clone(),
        inherit_orchestrator_instructions: slot.inherit_orchestrator_instructions,
        system_prompt_policy: slot.system_prompt_policy.clone(),
        tools: slot.tools.join(", "),
        disallowed_tools: slot.disallowed_tools.join(", "),
        check_command: slot.check_command.clone(),
        check_retries: slot
            .check_retries
            .min(orchestrator_schema::MAX_CHECK_RETRIES),
        contacts: slot.contacts,
    }
}

pub fn apply_slot_form_snapshot(slot: &mut WorkerSlot, snap: &SlotFormSnapshot) {
    slot.id = snap.id.trim().to_string();
    slot.label = snap.label.trim().to_string();
    slot.purpose = snap.purpose.trim().to_string();
    slot.inherit_parent = snap.inherit_parent;

    // Only apply backend/model/effort when inherit_parent is unchecked; otherwise keep
    // existing slot values intact so disabled fallback widgets never cause false-dirty edits.
    if !snap.inherit_parent {
        slot.backend = snap.backend.trim().to_string();
        let trimmed_model = snap.model.trim();
        slot.model = if trimmed_model.eq_ignore_ascii_case("default") {
            String::new()
        } else {
            trimmed_model.to_string()
        };
        slot.effort = snap.effort.trim().to_string();
    }

    slot.session_limit = if snap.override_session_limit {
        Some(snap.session_limit.clamp(1, 100))
    } else {
        None
    };

    slot.concurrent_limit = if snap.override_concurrent_limit {
        Some(snap.concurrent_limit.clamp(1, 100))
    } else {
        None
    };

    slot.permission_mode = PermissionModePolicy::from_raw(&snap.permission_mode);
    slot.worktree_isolation = snap.worktree_isolation;
    slot.agent_def = snap.agent_def.clone();
    slot.inherit_orchestrator_instructions = snap.inherit_orchestrator_instructions;
    slot.system_prompt_policy = snap.system_prompt_policy.clone();
    slot.tools = split_tools(&snap.tools);
    slot.disallowed_tools = split_tools(&snap.disallowed_tools);
    slot.check_command = snap.check_command.trim().to_string();
    slot.check_retries = snap
        .check_retries
        .min(orchestrator_schema::MAX_CHECK_RETRIES);
    slot.contacts = snap.contacts;
}

fn sp_policy_to_index(policy: &SystemPromptPolicy) -> i32 {
    match policy {
        SystemPromptPolicy::None => 0,
        SystemPromptPolicy::Inherit => 1,
        SystemPromptPolicy::Custom => 2,
        SystemPromptPolicy::Append => 3,
    }
}

fn sp_policy_from_index(idx: i32) -> SystemPromptPolicy {
    match idx {
        1 => SystemPromptPolicy::Inherit,
        2 => SystemPromptPolicy::Custom,
        3 => SystemPromptPolicy::Append,
        _ => SystemPromptPolicy::None,
    }
}

/// The "Contacts" choice, in menu order.
const CONTACT_CHOICES: [(ContactScope, &str); 2] = [
    (ContactScope::Family, "Parent, siblings and own subagents"),
    (ContactScope::Everyone, "Every agent in the session"),
];

fn contacts_to_index(scope: ContactScope) -> i32 {
    CONTACT_CHOICES
        .iter()
        .position(|(s, _)| *s == scope)
        .unwrap_or(0) as i32
}

fn contacts_from_index(idx: i32) -> ContactScope {
    usize::try_from(idx)
        .ok()
        .and_then(|i| CONTACT_CHOICES.get(i))
        .map_or(ContactScope::Family, |(s, _)| *s)
}

fn sp_edit_button_label(prompt: &str) -> &'static str {
    if prompt.trim().is_empty() {
        "Edit prompt…"
    } else {
        "Edit prompt ●"
    }
}

fn edit_worker_prompt_dialog(slot_label: &str, initial: &str, theme: &Theme) -> Option<String> {
    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let title = format!("Worker System Prompt — {slot_label}");
    let mut win = Window::new(0, 0, 640, 420, "").center_screen();
    win.set_label(&title);
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(420, 280, 1200, 900);
    win.set_color(theme.color("panel"));

    let mut hint = Frame::new(
        14,
        10,
        612,
        20,
        "Custom replaces the parent prompt. Append adds instructions below it.",
    );
    hint.set_align(Align::Left | Align::Inside | Align::Clip);
    hint.set_label_size((theme.size - 2).max(10));
    hint.set_label_color(theme.color("dim"));

    let mut buf = TextBuffer::default();
    buf.can_undo(true);
    buf.set_text(initial);

    let mut editor = TextEditor::new(14, 34, 612, 330, None);
    editor.set_buffer(buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    editor.set_frame(FrameType::ThinDownBox);
    editor.set_color(theme.color("field"));
    editor.set_text_color(theme.color("field_fg"));
    editor.set_cursor_color(theme.color("cursor"));
    editor.set_selection_color(theme.color("sel_bg"));
    editor.set_text_font(Font::Times);
    editor.set_text_size(theme.chat_size);
    editor.set_scrollbar_size(paint::scrollbar_size(theme));
    win.resizable(&editor);

    let clear_w = paint::button_width("Clear", theme, false, 84);
    let cancel_w = paint::button_width("Cancel", theme, false, 88);
    let save_w = paint::button_width("Save", theme, true, 88);
    let mut btn_clear = Button::new(14, 376, clear_w, 30, "Clear");
    let mut btn_cancel = Button::new(626 - save_w - 8 - cancel_w, 376, cancel_w, 30, "Cancel");
    let mut btn_save = Button::new(626 - save_w, 376, save_w, 30, "Save");
    paint::button(&mut btn_clear, theme, false);
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_save, theme, true);
    win.end();

    let result: std::rc::Rc<std::cell::RefCell<Option<String>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    {
        let mut buf_c = buf.clone();
        btn_clear.set_callback(move |_| buf_c.set_text(""));
    }
    btn_cancel.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    {
        let res = result.clone();
        let buf_s = buf.clone();
        btn_save.set_callback(move |b| {
            *res.borrow_mut() = Some(buf_s.text().trim().to_string());
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
    }
    win.set_callback(|w| w.hide());
    {
        let res = result.clone();
        let buf_k = buf.clone();
        win.handle(move |w, ev| {
            if ev == Event::KeyDown {
                let key = app::event_key();
                if key == Key::Escape {
                    w.hide();
                    return true;
                }
                if app::is_event_ctrl()
                    && (key == Key::from_char('s') || key == Key::from_char('S'))
                {
                    *res.borrow_mut() = Some(buf_k.text().trim().to_string());
                    w.hide();
                    return true;
                }
            }
            false
        });
    }

    win.show();
    win.wait_for_expose();
    editor.take_focus().ok();
    while win.shown() {
        app::wait();
    }
    editor.set_buffer(None);
    let out = result.borrow_mut().take();
    app::delete_widget(win);
    out
}

fn load_slot_to_ui(
    w: &mut DialogWidgets,
    state: &EditorState,
    cfg: &Value,
    discovered_agents: &[AgentDef],
) {
    let Some(entry) = state.current_entry() else {
        return;
    };
    let schema_limit = entry.schema.session_limit.clamp(1, 100);
    let default_backend = cfg["backend"].as_str().unwrap_or("claude");
    if let Some(slot) = entry.schema.workers.get(state.selected_slot) {
        let snap = slot_to_form_snapshot(slot, schema_limit, default_backend);
        w.slot_id_inp.set_value(&snap.id);
        w.slot_label_inp.set_value(&snap.label);
        w.slot_purpose_inp.set_value(&snap.purpose);
        w.inherit_cb.set_value(snap.inherit_parent);

        if !snap.backend.is_empty() && !w.backend_values.iter().any(|id| id == &snap.backend) {
            let lbl = crate::backends::api::endpoint_name(cfg, &snap.backend);
            w.backend_choice.add_choice(&escape_menu_label(&lbl));
            w.backend_values.push(snap.backend.clone());
        }
        let b_idx = w
            .backend_values
            .iter()
            .position(|id| id == &snap.backend)
            .unwrap_or(0);
        w.backend_choice.set_value(b_idx as i32);

        populate_models_widget(&mut w.model_choice, cfg, &snap.backend, &slot.model);
        w.effort_values = populate_efforts_widget(
            &mut w.effort_choice,
            &snap.backend,
            &slot.model,
            &snap.effort,
        );

        w.slot_limit_cb.set_value(snap.override_session_limit);
        w.slot_limit_spin.set_value(snap.session_limit as f64);

        w.slot_cap_cb.set_value(snap.override_concurrent_limit);
        w.slot_cap_spin.set_value(snap.concurrent_limit as f64);

        let slot_perm_opts = permission_mode_choices(&slot.permission_mode);
        w.slot_perm_values = populate_choice(
            &mut w.slot_perm_choice,
            &slot_perm_opts,
            &snap.permission_mode,
        );

        w.worktree_cb.set_value(snap.worktree_isolation);
        w.agent_values = populate_agents_widget(
            &mut w.agent_choice,
            discovered_agents,
            snap.agent_def.as_deref(),
        );
        w.slot_sp_policy_choice
            .set_value(sp_policy_to_index(&snap.system_prompt_policy));
        w.slot_sp_edit_btn
            .set_label(sp_edit_button_label(&slot.system_prompt));
        w.inherit_orch_cb
            .set_value(snap.inherit_orchestrator_instructions);
        w.tools_inp.set_value(&snap.tools);
        w.blocked_inp.set_value(&snap.disallowed_tools);
        w.check_inp.set_value(&snap.check_command);
        w.retries_spin.set_value(snap.check_retries as f64);
        w.contacts_choice
            .set_value(contacts_to_index(snap.contacts));
    }
    sync_enablement(w, state);
}

fn format_opt_cost(v: Option<f64>) -> String {
    match v {
        Some(n) if n.is_finite() => n.to_string(),
        _ => String::new(),
    }
}

fn format_opt_tokens(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_default()
}

fn parse_opt_cost_input(raw: &str, label: &str) -> Result<Option<f64>, String> {
    let trimmed = raw.trim().trim_start_matches('$').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: f64 = trimmed
        .parse()
        .map_err(|_| format!("{label} must be a valid number (e.g. 2.50)."))?;
    if !val.is_finite() || val <= 0.0 {
        return Err(format!("{label} must be greater than 0."));
    }
    Ok(Some(val))
}

fn parse_opt_tokens_input(raw: &str, label: &str) -> Result<Option<u64>, String> {
    let trimmed = raw.trim().replace(['_', ','], "");
    if trimmed.is_empty() {
        return Ok(None);
    }
    let val: u64 = trimmed
        .parse()
        .map_err(|_| format!("{label} must be a positive whole number."))?;
    if val == 0 {
        return Err(format!("{label} must be greater than 0."));
    }
    Ok(Some(val))
}

fn validate_guardrail_inputs(w: &DialogWidgets) -> Result<(), String> {
    let wc = parse_opt_cost_input(&w.warn_cost_inp.value(), "Warn cost ($)")?;
    let mc = parse_opt_cost_input(&w.max_cost_inp.value(), "Max cost ($)")?;
    if let (Some(wv), Some(mv)) = (wc, mc) {
        if wv > mv {
            return Err("Cost warning cannot exceed max cost cap.".to_string());
        }
    }
    let wt = parse_opt_tokens_input(&w.warn_tokens_inp.value(), "Warn tokens")?;
    let mt = parse_opt_tokens_input(&w.max_tokens_inp.value(), "Max tokens")?;
    if let (Some(wv), Some(mv)) = (wt, mt) {
        if wv > mv {
            return Err("Token warning cannot exceed max token cap.".to_string());
        }
    }
    Ok(())
}

fn load_state_to_ui(
    w: &mut DialogWidgets,
    state: &EditorState,
    cfg: &Value,
    discovered_agents: &[AgentDef],
) {
    repopulate_schema_list(&mut w.schema_list, state);
    if let Some(entry) = state.current_entry() {
        let s = &entry.schema;
        w.name_inp.set_value(&s.name);
        w.desc_inp.set_value(&s.description);
        w.max_depth_spin.set_value(s.max_depth.clamp(1, 8) as f64);
        w.session_limit_spin
            .set_value(s.session_limit.clamp(1, 100) as f64);
        w.conc_cap_cb.set_value(s.concurrent_cap_enabled);
        w.conc_cap_spin
            .set_value(s.concurrent_cap.clamp(1, 100) as f64);
        w.peer_cb.set_value(s.peer_messaging);
        w.siblings_chat_cb.set_value(s.siblings_chat);
        w.global_chat_cb.set_value(s.global_chat);

        let perm_opts = permission_mode_choices(&s.permission_mode);
        let perm_cur = s.permission_mode.as_opt_str().unwrap_or("inherit");
        w.schema_perm_values = populate_choice(&mut w.schema_perm_choice, &perm_opts, perm_cur);

        w.warn_cost_inp.set_value(&format_opt_cost(s.warn_cost_usd));
        w.max_cost_inp.set_value(&format_opt_cost(s.max_cost_usd));
        w.warn_tokens_inp
            .set_value(&format_opt_tokens(s.warn_tokens));
        w.max_tokens_inp.set_value(&format_opt_tokens(s.max_tokens));

        w.instr_buf.set_text(&s.orchestrator_instructions);
        repopulate_slot_list(&mut w.slot_list, entry, state.selected_slot);
        load_slot_to_ui(w, state, cfg, discovered_agents);

        let status = match entry.scope {
            SchemaScope::Builtin => "Built-in schema (edits save as User/Project override)",
            SchemaScope::Plugin => "Plugin schema (edits save as User/Project override)",
            SchemaScope::User if !entry.persisted => "Unsaved draft (will save to User)",
            SchemaScope::Project if !entry.persisted => "Unsaved draft (will save to Project)",
            SchemaScope::User => "User schema",
            SchemaScope::Project => "Project schema",
        };
        w.status_frame.set_label(&esc(status));
    }
    sync_enablement(w, state);
}

fn flush_slot_from_ui(w: &DialogWidgets, state: &mut EditorState) {
    let Some(slot) = state.current_slot_mut() else {
        return;
    };
    let backend = w
        .backend_values
        .get(w.backend_choice.value() as usize)
        .cloned()
        .unwrap_or_default();
    let effort = w
        .effort_values
        .get(w.effort_choice.value() as usize)
        .cloned()
        .unwrap_or_default();
    let permission_mode = w
        .slot_perm_values
        .get(w.slot_perm_choice.value() as usize)
        .cloned()
        .unwrap_or_else(|| "inherit".to_string());
    let agent_def = w
        .agent_values
        .get(w.agent_choice.value() as usize)
        .cloned()
        .flatten();
    let snap = SlotFormSnapshot {
        id: w.slot_id_inp.value(),
        label: w.slot_label_inp.value(),
        purpose: w.slot_purpose_inp.value(),
        inherit_parent: w.inherit_cb.value(),
        backend,
        model: w.model_choice.value(),
        effort,
        override_session_limit: w.slot_limit_cb.value(),
        session_limit: w.slot_limit_spin.value().round() as usize,
        override_concurrent_limit: w.slot_cap_cb.value(),
        concurrent_limit: w.slot_cap_spin.value().round() as usize,
        permission_mode,
        worktree_isolation: w.worktree_cb.value(),
        agent_def,
        inherit_orchestrator_instructions: w.inherit_orch_cb.value(),
        system_prompt_policy: sp_policy_from_index(w.slot_sp_policy_choice.value()),
        tools: w.tools_inp.value(),
        disallowed_tools: w.blocked_inp.value(),
        check_command: w.check_inp.value(),
        check_retries: w.retries_spin.value().round().max(0.0) as usize,
        contacts: contacts_from_index(w.contacts_choice.value()),
    };
    apply_slot_form_snapshot(slot, &snap);
}

fn flush_ui_to_state(w: &DialogWidgets, state: &mut EditorState) {
    flush_slot_from_ui(w, state);
    let Some(entry) = state.current_entry_mut() else {
        return;
    };
    entry.schema.name = w.name_inp.value().trim().to_string();
    entry.schema.description = w.desc_inp.value().trim().to_string();
    entry.schema.max_depth = (w.max_depth_spin.value().round() as usize).clamp(1, 8);
    entry.schema.concurrent_cap_enabled = w.conc_cap_cb.value();
    entry.schema.concurrent_cap = (w.conc_cap_spin.value().round() as usize).clamp(1, 100);
    entry.schema.session_limit = (w.session_limit_spin.value().round() as usize).clamp(1, 100);
    entry.schema.peer_messaging = w.peer_cb.value();
    entry.schema.siblings_chat = w.siblings_chat_cb.value();
    entry.schema.global_chat = w.global_chat_cb.value();
    let perm_raw = w
        .schema_perm_values
        .get(w.schema_perm_choice.value() as usize)
        .map(String::as_str)
        .unwrap_or("inherit");
    entry.schema.permission_mode = PermissionModePolicy::from_raw(perm_raw);
    if let Ok(v) = parse_opt_cost_input(&w.warn_cost_inp.value(), "Warn cost ($)") {
        entry.schema.warn_cost_usd = v;
    }
    if let Ok(v) = parse_opt_cost_input(&w.max_cost_inp.value(), "Max cost ($)") {
        entry.schema.max_cost_usd = v;
    }
    if let Ok(v) = parse_opt_tokens_input(&w.warn_tokens_inp.value(), "Warn tokens") {
        entry.schema.warn_tokens = v;
    }
    if let Ok(v) = parse_opt_tokens_input(&w.max_tokens_inp.value(), "Max tokens") {
        entry.schema.max_tokens = v;
    }
    entry.schema.orchestrator_instructions = w.instr_buf.text().trim_end().to_string();
}

#[cfg(test)]
fn persist_current_entry(
    state: &mut EditorState,
    explicit_scope: Option<SchemaScope>,
    cwd: &str,
    config_dir: &Path,
) -> Result<LoadedSchema, String> {
    let cfg = serde_json::json!({"plugins": {"enabled": {"teamwork": false}}});
    persist_current_entry_with_cfg(state, explicit_scope, cwd, config_dir, &cfg)
}

/// True when saving entry `idx` as `slug` would overwrite or hide a schema other than itself.
fn slug_taken(state: &EditorState, idx: usize, plan: &SavePlan, dir: &Path, slug: &str) -> bool {
    let path = dir.join(format!("{slug}.json"));
    let own = state.entries[idx].path.as_deref() == Some(path.as_path());
    let known = plan.slug_override.is_none()
        && state
            .entries
            .iter()
            .enumerate()
            .any(|(i, e)| i != idx && e.slug == slug && e.disk_snapshot.is_some());
    known || (!own && path.symlink_metadata().is_ok())
}

fn persist_current_entry_with_cfg(
    state: &mut EditorState,
    explicit_scope: Option<SchemaScope>,
    cwd: &str,
    config_dir: &Path,
    cfg: &Value,
) -> Result<LoadedSchema, String> {
    let idx = state.selected_schema;
    let entry = state
        .entries
        .get(idx)
        .ok_or_else(|| "No schema selected.".to_string())?
        .clone();

    let mut normalized = normalize_schema_for_save(&entry.schema);
    validate_schema(&normalized)?;

    let normalized_entry = SchemaEntry {
        schema: normalized.clone(),
        ..entry
    };
    let mut plan = resolve_save_plan(&normalized_entry, explicit_scope, cwd)?;
    let dir = match plan.scope {
        SchemaScope::Project => orchestrator_schema::project_schemas_dir(cwd),
        _ => orchestrator_schema::user_schemas_dir(config_dir),
    };
    let slug = plan
        .slug_override
        .clone()
        .unwrap_or_else(|| slugify(&normalized.name));
    if slug_taken(state, idx, &plan, &dir, &slug) {
        let base = normalized.name.clone();
        let mut n = 2usize;
        plan.slug_override = None;
        loop {
            normalized.name = format!("{base} {n}");
            if !slug_taken(state, idx, &plan, &dir, &slugify(&normalized.name)) {
                break;
            }
            n += 1;
        }
    }
    let saved = save_schema(
        &normalized,
        plan.slug_override.as_deref(),
        plan.scope,
        cwd,
        config_dir,
    )?;

    state.apply_saved(idx, saved.clone());
    let fresh = discover_schemas_for_editor(cwd, config_dir, cfg);
    state.reload_preserving_unsaved(fresh, &saved.slug);
    Ok(saved)
}

/// Modal FLTK Schema Manager & Editor dialog (alias preserving explicit `_with_cfg` naming).
pub fn dialog_with_cfg(
    cfg: &Value,
    cwd: &str,
    active_slug: &str,
    config_dir: &Path,
) -> Option<String> {
    dialog(cfg, cwd, active_slug, config_dir)
}

/// Modal FLTK Schema Manager & Editor dialog.
/// Returns `Some(selected_slug)` when the user clicks **Use Schema** (saving dirty/unsaved edits
/// to disk first so the session loads the edited configuration), or `None` on Cancel/Close.
pub fn dialog(cfg: &Value, cwd: &str, active_slug: &str, config_dir: &Path) -> Option<String> {
    let theme = Theme::from_config(cfg);
    let discovered_agents = PluginRegistry::discover(cwd, cfg).all_agents(cwd);

    let lbl_sz = (theme.size - 1).max(11);
    let row_h = (theme.size + 14).max(26);
    let step_y = row_h + 6;
    let win_w = 980;
    let win_h = 680;
    let right_x = 266;
    let right_w = win_w - right_x - 14;
    let sb_w = paint::scrollbar_size(&theme);
    let rx = right_x + 14;
    let rw = right_w - 28 - sb_w;
    let r_end = rx + rw;

    fltk::group::Group::set_current(None::<&fltk::group::Group>);
    let mut win = Window::new(0, 0, win_w, win_h, "Multi-Agent Schemas").center_screen();
    win.make_modal(true);
    win.make_resizable(true);
    win.size_range(840, 560, 0, 0);
    win.set_color(theme.color("panel"));

    let user_dir_disp = shorten_home(&orchestrator_schema::user_schemas_dir(config_dir));
    let proj_dir_disp = if cwd.trim().is_empty() {
        "(no project folder)".to_string()
    } else {
        shorten_home(&orchestrator_schema::project_schemas_dir(cwd))
    };
    let mut hint = Frame::new(14, 10, win_w - 28, 22, None);
    hint.set_label(&esc(&format!(
        "User: {user_dir_disp}   ·   Project: {proj_dir_disp}"
    )));
    hint.set_align(Align::Left | Align::Inside | Align::Clip);
    hint.set_label_size((theme.size - 2).max(10));
    hint.set_label_color(theme.color("dim"));

    #[derive(Clone, Copy)]
    enum Msg {
        SelectSchema,
        NewSchema,
        DuplicateSchema,
        DeleteSchema,
        ToggleConcurrentCap,
        TogglePeer,
        SelectSlot,
        AddSlot,
        RemoveSlot,
        ToggleInherit,
        BackendChanged,
        ModelChanged,
        ToggleSlotLimits,
        SlotPromptPolicyChanged,
        EditSlotPrompt,
        SaveUser,
        SaveProject,
        Cancel,
        UseSchema,
    }
    let (tx, rx_msg) = modal::channel::<Msg>();

    let body_h = win_h - 38 - 54;
    let body_group = Group::new(14, 38, win_w - 28, body_h, None);

    // Left Pane: Schema browser + New / Duplicate / Delete
    let left_w = 240;
    let left_group = Group::new(14, 38, left_w, body_h, None);
    let mut schema_list = HoldBrowser::new(14, 38, left_w, body_h - 36, None);
    schema_list.set_color(theme.color("field"));
    schema_list.set_label_color(theme.color("field_fg"));
    schema_list.set_selection_color(theme.color("sel_bg"));
    schema_list.set_text_size(lbl_sz);
    schema_list.set_frame(FrameType::ThinDownBox);
    schema_list.set_scrollbar_size(sb_w);
    schema_list.emit_to(&tx, Msg::SelectSchema);

    let new_w = paint::button_width("New", &theme, false, 62);
    let dup_w = paint::button_width("Duplicate", &theme, false, 84);
    let del_w = (left_w - new_w - dup_w - 10).max(paint::button_width("Delete", &theme, false, 66));
    let lby = 38 + body_h - 30;
    let mut new_btn = Button::new(14, lby, new_w, 28, "New");
    let mut dup_btn = Button::new(14 + new_w + 5, lby, dup_w, 28, "Duplicate");
    let mut del_btn = Button::new(14 + new_w + 5 + dup_w + 5, lby, del_w, 28, "Delete");
    paint::button(&mut new_btn, &theme, false);
    paint::button(&mut dup_btn, &theme, false);
    paint::button(&mut del_btn, &theme, false);
    new_btn.emit_to(&tx, Msg::NewSchema);
    dup_btn.emit_to(&tx, Msg::DuplicateSchema);
    del_btn.emit_to(&tx, Msg::DeleteSchema);
    left_group.end();
    left_group.resizable(&schema_list);

    // Right Pane: Scrollable Schema Settings + Worker Slots Editor
    let mut right_scroll = Scroll::new(right_x, 38, right_w, body_h, None);
    right_scroll.set_type(ScrollType::Vertical);
    right_scroll.set_frame(FrameType::ThinDownBox);
    right_scroll.set_color(theme.color("bg"));
    right_scroll.set_scrollbar_size(sb_w);

    let col_w = [
        "Name",
        "Description",
        "Max depth",
        "Permission mode",
        "Warn cost ($)",
        "Warn tokens",
        "Slot ID",
        "Purpose",
        "Backend",
        "Model",
        "Slot permission mode",
        "Agent definition",
        "Allowed tools",
        "Blocked tools",
        "Check command",
        "Contacts",
    ]
    .iter()
    .map(|l| paint::label_width(l, lbl_sz))
    .max()
    .unwrap_or(156)
    .max(152);
    let field_x = rx + col_w + 6;
    let field_w = (r_end - field_x).max(200);

    let mut y = 48;
    let _hdr_schema = make_heading(rx, y, rw, 22, "Schema Settings", &theme);
    y += 28;

    let _lbl_name = make_label(rx, y, col_w, row_h, "Name", &theme);
    let name_inp = make_input(field_x, y, field_w, row_h, &theme);
    y += step_y;

    let _lbl_desc = make_label(rx, y, col_w, row_h, "Description", &theme);
    let desc_inp = make_input(field_x, y, field_w, row_h, &theme);
    y += step_y;

    let sess_lbl_w = paint::label_width("Per-session limit", lbl_sz);
    let _lbl_depth = make_label(rx, y, col_w, row_h, "Max depth", &theme);
    let max_depth_spin = make_spinner(field_x, y, 88, row_h, 1.0, 8.0, &theme);
    let sess_lbl_x = field_x + 108;
    let _lbl_sess = make_label(
        sess_lbl_x,
        y,
        sess_lbl_w,
        row_h,
        "Per-session limit",
        &theme,
    );
    let session_limit_spin = make_spinner(
        sess_lbl_x + sess_lbl_w + 6,
        y,
        92,
        row_h,
        1.0,
        100.0,
        &theme,
    );
    y += step_y;

    let conc_cb_w = paint::check_width("Enable concurrent max cap", lbl_sz);
    let mut conc_cap_cb = make_check(rx, y, conc_cb_w, row_h, "Enable concurrent max cap", &theme);
    conc_cap_cb.emit_to(&tx, Msg::ToggleConcurrentCap);
    let conc_cap_spin = make_spinner(rx + conc_cb_w + 10, y, 92, row_h, 1.0, 100.0, &theme);
    y += step_y;

    let peer_label = "Workers can message each other and their parent";
    let peer_w = paint::check_width(peer_label, lbl_sz).min(rw);
    let mut peer_cb = make_check(rx, y, peer_w, row_h, peer_label, &theme);
    peer_cb.emit_to(&tx, Msg::TogglePeer);
    y += step_y;

    // Indented under the box they depend on.
    let chat_tip =
        esc("Posts wake nobody; an @mention does. Each agent reads the posts, which costs tokens.");
    let siblings_label = "Group chat for workers of the same parent";
    let siblings_w = paint::check_width(siblings_label, lbl_sz).min(rw - 20);
    let mut siblings_chat_cb = make_check(rx + 20, y, siblings_w, row_h, siblings_label, &theme);
    siblings_chat_cb.set_tooltip(&chat_tip);
    y += step_y;

    let global_label = "Group chat for all agents";
    let global_w = paint::check_width(global_label, lbl_sz).min(rw - 20);
    let mut global_chat_cb = make_check(rx + 20, y, global_w, row_h, global_label, &theme);
    global_chat_cb.set_tooltip(&chat_tip);
    y += step_y;

    let _lbl_sperm = make_label(rx, y, col_w, row_h, "Permission mode", &theme);
    let schema_perm_choice = make_choice(field_x, y, 250.min(field_w), row_h, &theme);
    y += step_y;

    let mcost_lbl_w =
        paint::label_width("Max cost ($)", lbl_sz).max(paint::label_width("Max tokens", lbl_sz));
    let half_pair_w = ((field_w - mcost_lbl_w - 26) / 2).max(96);
    let _lbl_wcost = make_label(rx, y, col_w, row_h, "Warn cost ($)", &theme);
    let warn_cost_inp = make_input(field_x, y, half_pair_w, row_h, &theme);
    let mcost_x = field_x + half_pair_w + 14;
    let _lbl_mcost = make_label(mcost_x, y, mcost_lbl_w, row_h, "Max cost ($)", &theme);
    let max_cost_inp = make_input(
        mcost_x + mcost_lbl_w + 6,
        y,
        (r_end - (mcost_x + mcost_lbl_w + 6)).max(96),
        row_h,
        &theme,
    );
    y += step_y;

    let _lbl_wtok = make_label(rx, y, col_w, row_h, "Warn tokens", &theme);
    let warn_tokens_inp = make_input(field_x, y, half_pair_w, row_h, &theme);
    let _lbl_mtok = make_label(mcost_x, y, mcost_lbl_w, row_h, "Max tokens", &theme);
    let max_tokens_inp = make_input(
        mcost_x + mcost_lbl_w + 6,
        y,
        (r_end - (mcost_x + mcost_lbl_w + 6)).max(96),
        row_h,
        &theme,
    );
    y += step_y;

    let _lbl_instr = make_label(rx, y, rw, 22, "Orchestrator instructions", &theme);
    y += 24;

    let instr_buf = TextBuffer::default();
    let mut instr_editor = TextEditor::new(rx, y, rw, 86, None);
    instr_editor.set_buffer(instr_buf.clone());
    instr_editor.wrap_mode(WrapMode::AtBounds, 0);
    instr_editor.set_frame(FrameType::ThinDownBox);
    instr_editor.set_color(theme.color("field"));
    instr_editor.set_text_color(theme.color("field_fg"));
    instr_editor.set_cursor_color(theme.color("cursor"));
    instr_editor.set_text_font(Font::Helvetica);
    instr_editor.set_text_size(lbl_sz);
    instr_editor.set_scrollbar_size(sb_w);
    y += 98;

    let rem_slot_w = paint::button_width("- Slot", &theme, false, 78);
    let add_slot_w = paint::button_width("+ Slot", &theme, false, 78);
    let _hdr_slots = make_heading(
        rx,
        y,
        (rw - rem_slot_w - add_slot_w - 16).max(120),
        24,
        "Worker Slots",
        &theme,
    );
    let mut rem_slot_btn = Button::new(r_end - rem_slot_w, y - 1, rem_slot_w, row_h, "- Slot");
    let mut add_slot_btn = Button::new(
        r_end - rem_slot_w - 8 - add_slot_w,
        y - 1,
        add_slot_w,
        row_h,
        "+ Slot",
    );
    paint::button(&mut add_slot_btn, &theme, false);
    paint::button(&mut rem_slot_btn, &theme, false);
    add_slot_btn.emit_to(&tx, Msg::AddSlot);
    rem_slot_btn.emit_to(&tx, Msg::RemoveSlot);
    y += row_h + 6;

    let mut slot_list = HoldBrowser::new(rx, y, rw, 88, None);
    slot_list.set_color(theme.color("field"));
    slot_list.set_label_color(theme.color("field_fg"));
    slot_list.set_selection_color(theme.color("sel_bg"));
    slot_list.set_text_size(lbl_sz);
    slot_list.set_frame(FrameType::ThinDownBox);
    slot_list.set_scrollbar_size(sb_w);
    slot_list.emit_to(&tx, Msg::SelectSlot);
    y += 96;

    let slbl_w = paint::label_width("Label", lbl_sz);
    let sid_w = ((field_w - slbl_w - 22) / 2).max(110);
    let _lbl_sid = make_label(rx, y, col_w, row_h, "Slot ID", &theme);
    let slot_id_inp = make_input(field_x, y, sid_w, row_h, &theme);
    let slbl_x = field_x + sid_w + 12;
    let _lbl_slbl = make_label(slbl_x, y, slbl_w, row_h, "Label", &theme);
    let slot_label_inp = make_input(
        slbl_x + slbl_w + 6,
        y,
        (r_end - (slbl_x + slbl_w + 6)).max(110),
        row_h,
        &theme,
    );
    y += step_y;

    let _lbl_spurp = make_label(rx, y, col_w, row_h, "Purpose", &theme);
    let slot_purpose_inp = make_input(field_x, y, field_w, row_h, &theme);
    y += step_y;

    let inh_w =
        paint::check_width("Inherit parent session backend, model & effort", lbl_sz).min(rw);
    let mut inherit_cb = make_check(
        rx,
        y,
        inh_w,
        row_h,
        "Inherit parent session backend, model & effort",
        &theme,
    );
    inherit_cb.emit_to(&tx, Msg::ToggleInherit);
    y += step_y;

    let eff_lbl_w = paint::label_width("Effort", lbl_sz);
    let back_w = (field_w - eff_lbl_w - 156).max(150);
    let _lbl_backend = make_label(rx, y, col_w, row_h, "Backend", &theme);
    let mut backend_choice = make_choice(field_x, y, back_w, row_h, &theme);
    let backend_opts = available_backends_for_cfg(cfg);
    let mut backend_values = Vec::with_capacity(backend_opts.len());
    for (id, label) in backend_opts {
        backend_choice.add_choice(&escape_menu_label(&label));
        backend_values.push(id);
    }
    backend_choice.emit_to(&tx, Msg::BackendChanged);

    let eff_x = field_x + back_w + 12;
    let _lbl_effort = make_label(eff_x, y, eff_lbl_w, row_h, "Effort", &theme);
    let effort_choice = make_choice(
        eff_x + eff_lbl_w + 6,
        y,
        (r_end - (eff_x + eff_lbl_w + 6)).max(110),
        row_h,
        &theme,
    );
    y += step_y;

    let _lbl_model = make_label(rx, y, col_w, row_h, "Model", &theme);
    let mut model_choice = crate::model_picker::ModelField::new(field_x, y, field_w, row_h, None);
    model_choice.apply_dialog_theme(&theme);
    model_choice.set_tooltip("Model ID (blank or Default for backend default; ↓ to search)");
    {
        let tx_m = tx.clone();
        model_choice.set_on_change(move |_| tx_m.send(Msg::ModelChanged));
    }
    y += step_y;

    // Place per-slot limit & concurrent cap checkboxes on separate rows so spinners never clip labels.
    let slot_lim_w = paint::check_width("Override session limit", lbl_sz);
    let mut slot_limit_cb = make_check(rx, y, slot_lim_w, row_h, "Override session limit", &theme);
    slot_limit_cb.emit_to(&tx, Msg::ToggleSlotLimits);
    let slot_limit_spin = make_spinner(rx + slot_lim_w + 10, y, 92, row_h, 1.0, 100.0, &theme);
    y += step_y;

    let slot_cap_w = paint::check_width("Per-slot concurrent cap", lbl_sz);
    let mut slot_cap_cb = make_check(rx, y, slot_cap_w, row_h, "Per-slot concurrent cap", &theme);
    slot_cap_cb.emit_to(&tx, Msg::ToggleSlotLimits);
    let slot_cap_spin = make_spinner(rx + slot_cap_w + 10, y, 92, row_h, 1.0, 100.0, &theme);
    y += step_y;

    let wt_w = paint::check_width("Isolate in git worktree", lbl_sz);
    let _lbl_slot_perm = make_label(rx, y, col_w, row_h, "Slot permission mode", &theme);
    let perm_w = (field_w - wt_w - 12).max(160);
    let slot_perm_choice = make_choice(field_x, y, perm_w, row_h, &theme);
    let worktree_cb = make_check(
        field_x + perm_w + 12,
        y,
        wt_w,
        row_h,
        "Isolate in git worktree",
        &theme,
    );
    y += step_y;

    let _lbl_agent = make_label(rx, y, col_w, row_h, "Agent definition", &theme);
    let agent_choice = make_choice(field_x, y, field_w, row_h, &theme);
    y += step_y;

    let _lbl_sp_pol = make_label(rx, y, col_w, row_h, "System prompt", &theme);
    let edit_sp_w = paint::button_width("Edit prompt ●", &theme, false, 112);
    let mut slot_sp_policy_choice = make_choice(
        field_x,
        y,
        (field_w - edit_sp_w - 8).max(160),
        row_h,
        &theme,
    );
    for opt in [
        "None (agent default)",
        "Inherit from parent",
        "Custom",
        "Append to parent",
    ] {
        slot_sp_policy_choice.add_choice(opt);
    }
    slot_sp_policy_choice.set_value(0);
    slot_sp_policy_choice.emit_to(&tx, Msg::SlotPromptPolicyChanged);
    let mut slot_sp_edit_btn = Button::new(r_end - edit_sp_w, y, edit_sp_w, row_h, "Edit prompt…");
    paint::button(&mut slot_sp_edit_btn, &theme, false);
    slot_sp_edit_btn.emit_to(&tx, Msg::EditSlotPrompt);
    y += step_y;

    let inh_orch_w = paint::check_width("Inherit orchestrator instructions", lbl_sz).min(rw);
    let mut inherit_orch_cb = make_check(
        rx,
        y,
        inh_orch_w,
        row_h,
        "Inherit orchestrator instructions",
        &theme,
    );
    inherit_orch_cb.set_tooltip(
        "When unchecked, this worker runs as a leaf worker without orchestrator instructions or nested spawning.",
    );
    y += step_y;

    let _lbl_contacts = make_label(rx, y, col_w, row_h, "Contacts", &theme);
    let mut contacts_choice = make_choice(field_x, y, 320.min(field_w), row_h, &theme);
    for (_, label) in CONTACT_CHOICES {
        contacts_choice.add_choice(&escape_menu_label(label));
    }
    contacts_choice.set_value(0);
    contacts_choice.set_tooltip(
        "Whom this worker may message. Wider contacts let a worker with few permissions\n\
         influence one with more.",
    );
    y += step_y;

    let limits_tip = "Comma-separated Claude Code tool names (Read, Bash, mcp__server for a whole MCP server).\n\
        Limits work for Claude and API workers; other agents refuse to start with them.";
    let _lbl_tools = make_label(rx, y, col_w, row_h, "Allowed tools", &theme);
    let mut tools_inp = make_input(field_x, y, field_w, row_h, &theme);
    tools_inp.set_tooltip(&format!("Empty allows all tools.\n{limits_tip}"));
    y += step_y;

    let _lbl_blocked = make_label(rx, y, col_w, row_h, "Blocked tools", &theme);
    let mut blocked_inp = make_input(field_x, y, field_w, row_h, &theme);
    blocked_inp.set_tooltip(limits_tip);
    y += step_y;

    let retries_lbl_w = paint::label_width("Retries", lbl_sz);
    let check_w = field_w - retries_lbl_w - 80;
    let _lbl_check = make_label(rx, y, col_w, row_h, "Check command", &theme);
    let mut check_inp = make_input(field_x, y, check_w, row_h, &theme);
    check_inp.set_tooltip(
        "Runs in the worker's folder when its turn ends; must succeed before the work counts as completed.",
    );
    let retries_x = field_x + check_w + 12;
    let _lbl_retries = make_label(retries_x, y, retries_lbl_w, row_h, "Retries", &theme);
    let mut retries_spin = make_spinner(
        retries_x + retries_lbl_w + 6,
        y,
        62,
        row_h,
        0.0,
        orchestrator_schema::MAX_CHECK_RETRIES as f64,
        &theme,
    );
    retries_spin.set_tooltip("How often a failed check sends the worker back to fix it.");
    y += step_y + 6;

    let _pad = Frame::new(rx, y, 10, 12, None);

    right_scroll.end();
    body_group.end();
    body_group.resizable(&right_scroll);

    // Footer bar (right-to-left measured button widths)
    let footer_y = win_h - 44;
    let footer_group = Group::new(14, footer_y, win_w - 28, 32, None);
    let use_w = paint::button_width("Use Schema", &theme, true, 118);
    let cancel_w = paint::button_width("Cancel", &theme, false, 92);
    let save_proj_w = paint::button_width("Save to Project", &theme, false, 128);
    let save_user_w = paint::button_width("Save to User", &theme, false, 116);
    let use_x = win_w - 14 - use_w;
    let cancel_x = use_x - 8 - cancel_w;
    let save_proj_x = cancel_x - 8 - save_proj_w;
    let save_user_x = save_proj_x - 8 - save_user_w;

    let mut status_frame = Frame::new(14, footer_y, (save_user_x - 22).max(120), 30, None);
    status_frame.set_align(Align::Left | Align::Inside | Align::Clip);
    status_frame.set_label_size((theme.size - 2).max(10));
    status_frame.set_label_color(theme.color("dim"));

    let mut save_user_btn = Button::new(save_user_x, footer_y, save_user_w, 30, "Save to User");
    let mut save_proj_btn = Button::new(save_proj_x, footer_y, save_proj_w, 30, "Save to Project");
    let mut cancel_btn = Button::new(cancel_x, footer_y, cancel_w, 30, "Cancel");
    let mut use_btn = Button::new(use_x, footer_y, use_w, 30, "Use Schema");

    paint::button(&mut save_user_btn, &theme, false);
    paint::button(&mut save_proj_btn, &theme, false);
    paint::button(&mut cancel_btn, &theme, false);
    paint::button(&mut use_btn, &theme, true);

    if cwd.trim().is_empty() {
        save_proj_btn.deactivate();
    }

    save_user_btn.emit_to(&tx, Msg::SaveUser);
    save_proj_btn.emit_to(&tx, Msg::SaveProject);
    cancel_btn.emit_to(&tx, Msg::Cancel);
    use_btn.emit_to(&tx, Msg::UseSchema);
    footer_group.end();
    footer_group.resizable(&status_frame);

    win.end();
    win.resizable(&body_group);

    win.set_callback(|w| w.hide());
    let rx = rx_msg;
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });

    let mut state = EditorState::from_discovered(
        discover_schemas_for_editor(cwd, config_dir, cfg),
        active_slug,
    );
    let mut widgets = DialogWidgets {
        schema_list,
        del_btn,
        name_inp,
        desc_inp,
        max_depth_spin,
        session_limit_spin,
        conc_cap_cb,
        conc_cap_spin,
        peer_cb,
        siblings_chat_cb,
        global_chat_cb,
        schema_perm_choice,
        schema_perm_values: Vec::new(),
        warn_cost_inp,
        max_cost_inp,
        warn_tokens_inp,
        max_tokens_inp,
        instr_buf,
        slot_list,
        rem_slot_btn,
        slot_id_inp,
        slot_label_inp,
        slot_purpose_inp,
        inherit_cb,
        backend_choice,
        backend_values,
        effort_choice,
        effort_values: Vec::new(),
        model_choice,
        slot_limit_cb,
        slot_limit_spin,
        slot_cap_cb,
        slot_cap_spin,
        slot_perm_choice,
        slot_perm_values: Vec::new(),
        worktree_cb,
        agent_choice,
        agent_values: Vec::new(),
        slot_sp_policy_choice,
        slot_sp_edit_btn,
        inherit_orch_cb,
        tools_inp,
        blocked_inp,
        check_inp,
        retries_spin,
        contacts_choice,
        status_frame,
    };

    load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);

    let mut chosen_slug: Option<String> = None;
    win.show();
    while win.shown() {
        app::wait();
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::SelectSchema => {
                    let line = widgets.schema_list.value();
                    if line > 0 {
                        let next_idx = (line - 1) as usize;
                        if next_idx < state.entries.len() && next_idx != state.selected_schema {
                            flush_ui_to_state(&widgets, &mut state);
                            state.selected_schema = next_idx;
                            state.selected_slot = 0;
                            load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            win.redraw();
                        }
                    }
                }
                Msg::NewSchema => {
                    flush_ui_to_state(&widgets, &mut state);
                    state.add_new_schema();
                    load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                    let _ = widgets.name_inp.take_focus();
                    win.redraw();
                }
                Msg::DuplicateSchema => {
                    flush_ui_to_state(&widgets, &mut state);
                    if state.duplicate_current_schema().is_some() {
                        load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        let _ = widgets.name_inp.take_focus();
                        win.redraw();
                    }
                }
                Msg::DeleteSchema => {
                    let Some(entry) = state.current_entry().cloned() else {
                        continue;
                    };
                    if matches!(entry.scope, SchemaScope::Builtin | SchemaScope::Plugin) {
                        continue;
                    }
                    if !entry.persisted {
                        state.entries.remove(state.selected_schema);
                        if state.selected_schema >= state.entries.len() {
                            state.selected_schema = state.entries.len().saturating_sub(1);
                        }
                        state.selected_slot = 0;
                        load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        win.redraw();
                        continue;
                    }
                    let prompt = theme::safe_dialog_text(&format!(
                        "Delete {} schema '{}' ({})?",
                        scope_tag(entry.scope).to_lowercase(),
                        entry.schema.name,
                        entry.slug
                    ));
                    if dialog::choice2_default(&prompt, "Cancel", "Delete", "") == Some(1) {
                        match delete_schema(&entry.slug, entry.scope, cwd, config_dir) {
                            Ok(()) => {
                                state.entries.remove(state.selected_schema);
                                let fresh = discover_schemas_for_editor(cwd, config_dir, cfg);
                                state.reload_preserving_unsaved(fresh, DEFAULT_SCHEMA_SLUG);
                                load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                                widgets.status_frame.set_label("Deleted schema");
                                win.redraw();
                            }
                            Err(e) => {
                                dialog::alert_default(&theme::safe_dialog_text(&e));
                            }
                        }
                    }
                }
                Msg::ToggleConcurrentCap => {
                    sync_enablement(&mut widgets, &state);
                }
                Msg::TogglePeer => {
                    sync_enablement(&mut widgets, &state);
                    win.redraw();
                }
                Msg::SelectSlot => {
                    let line = widgets.slot_list.value();
                    if line > 0 {
                        let next_slot = (line - 1) as usize;
                        let len = state
                            .current_entry()
                            .map(|e| e.schema.workers.len())
                            .unwrap_or(0);
                        if next_slot < len && next_slot != state.selected_slot {
                            flush_slot_from_ui(&widgets, &mut state);
                            state.selected_slot = next_slot;
                            if let Some(entry) = state.current_entry() {
                                repopulate_slot_list(
                                    &mut widgets.slot_list,
                                    entry,
                                    state.selected_slot,
                                );
                            }
                            load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            win.redraw();
                        }
                    }
                }
                Msg::AddSlot => {
                    flush_ui_to_state(&widgets, &mut state);
                    if state.add_slot().is_some() {
                        if let Some(entry) = state.current_entry() {
                            repopulate_slot_list(
                                &mut widgets.slot_list,
                                entry,
                                state.selected_slot,
                            );
                        }
                        load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        let _ = widgets.slot_id_inp.take_focus();
                        win.redraw();
                    }
                }
                Msg::RemoveSlot => {
                    flush_ui_to_state(&widgets, &mut state);
                    match state.remove_current_slot() {
                        Ok(_) => {
                            if let Some(entry) = state.current_entry() {
                                repopulate_slot_list(
                                    &mut widgets.slot_list,
                                    entry,
                                    state.selected_slot,
                                );
                            }
                            load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            win.redraw();
                        }
                        Err(msg) => {
                            dialog::alert_default(&theme::safe_dialog_text(&msg));
                        }
                    }
                }
                Msg::ToggleInherit => {
                    sync_enablement(&mut widgets, &state);
                    flush_ui_to_state(&widgets, &mut state);
                    if let Some(entry) = state.current_entry() {
                        repopulate_slot_list(&mut widgets.slot_list, entry, state.selected_slot);
                    }
                    win.redraw();
                }
                Msg::BackendChanged => {
                    let backend = widgets
                        .backend_values
                        .get(widgets.backend_choice.value() as usize)
                        .map(String::as_str)
                        .unwrap_or("claude");
                    let cur_model = widgets.model_choice.normalized_value();
                    let cur_effort = widgets
                        .effort_values
                        .get(widgets.effort_choice.value() as usize)
                        .cloned()
                        .unwrap_or_default();
                    let cur_model = model_for_backend(cfg, backend, &cur_model);
                    let cur_effort = effort_for_backend(backend, &cur_model, &cur_effort);
                    populate_models_widget(&mut widgets.model_choice, cfg, backend, &cur_model);
                    widgets.effort_values = populate_efforts_widget(
                        &mut widgets.effort_choice,
                        backend,
                        &cur_model,
                        &cur_effort,
                    );
                    flush_ui_to_state(&widgets, &mut state);
                    if let Some(entry) = state.current_entry() {
                        repopulate_slot_list(&mut widgets.slot_list, entry, state.selected_slot);
                    }
                    win.redraw();
                }
                Msg::ModelChanged => {
                    let backend = widgets
                        .backend_values
                        .get(widgets.backend_choice.value() as usize)
                        .map(String::as_str)
                        .unwrap_or("claude");
                    let cur_model = widgets.model_choice.normalized_value();
                    let cur_effort = widgets
                        .effort_values
                        .get(widgets.effort_choice.value() as usize)
                        .cloned()
                        .unwrap_or_default();
                    let cur_effort = effort_for_backend(backend, &cur_model, &cur_effort);
                    widgets.effort_values = populate_efforts_widget(
                        &mut widgets.effort_choice,
                        backend,
                        &cur_model,
                        &cur_effort,
                    );
                    flush_ui_to_state(&widgets, &mut state);
                    if let Some(entry) = state.current_entry() {
                        repopulate_slot_list(&mut widgets.slot_list, entry, state.selected_slot);
                    }
                    win.redraw();
                }
                Msg::ToggleSlotLimits => {
                    sync_enablement(&mut widgets, &state);
                }
                Msg::SlotPromptPolicyChanged => {
                    flush_slot_from_ui(&widgets, &mut state);
                    sync_enablement(&mut widgets, &state);
                }
                Msg::EditSlotPrompt => {
                    flush_slot_from_ui(&widgets, &mut state);
                    let (label, initial) = match state.current_slot_mut() {
                        Some(s) => {
                            let lbl = if s.label.trim().is_empty() {
                                s.id.clone()
                            } else {
                                s.label.clone()
                            };
                            (lbl, s.system_prompt.clone())
                        }
                        None => continue,
                    };
                    if let Some(updated) = edit_worker_prompt_dialog(&label, &initial, &theme) {
                        if let Some(s) = state.current_slot_mut() {
                            s.system_prompt = updated;
                            widgets
                                .slot_sp_edit_btn
                                .set_label(sp_edit_button_label(&s.system_prompt));
                        }
                        widgets.slot_sp_edit_btn.redraw();
                        win.redraw();
                    }
                }
                Msg::SaveUser => {
                    if let Err(e) = validate_guardrail_inputs(&widgets) {
                        dialog::alert_default(&theme::safe_dialog_text(&e));
                        continue;
                    }
                    flush_ui_to_state(&widgets, &mut state);
                    match persist_current_entry_with_cfg(
                        &mut state,
                        Some(SchemaScope::User),
                        cwd,
                        config_dir,
                        cfg,
                    ) {
                        Ok(saved) => {
                            load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            widgets
                                .status_frame
                                .set_label(&esc(&format!("Saved '{}' to User", saved.slug)));
                            win.redraw();
                        }
                        Err(e) => {
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                Msg::SaveProject => {
                    if let Err(e) = validate_guardrail_inputs(&widgets) {
                        dialog::alert_default(&theme::safe_dialog_text(&e));
                        continue;
                    }
                    flush_ui_to_state(&widgets, &mut state);
                    match persist_current_entry_with_cfg(
                        &mut state,
                        Some(SchemaScope::Project),
                        cwd,
                        config_dir,
                        cfg,
                    ) {
                        Ok(saved) => {
                            load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            widgets
                                .status_frame
                                .set_label(&esc(&format!("Saved '{}' to Project", saved.slug)));
                            win.redraw();
                        }
                        Err(e) => {
                            dialog::alert_default(&theme::safe_dialog_text(&e));
                        }
                    }
                }
                Msg::Cancel => {
                    chosen_slug = None;
                    win.hide();
                }
                Msg::UseSchema => {
                    if let Err(e) = validate_guardrail_inputs(&widgets) {
                        dialog::alert_default(&theme::safe_dialog_text(&e));
                        continue;
                    }
                    flush_ui_to_state(&widgets, &mut state);
                    let Some(entry) = state.current_entry().cloned() else {
                        win.hide();
                        continue;
                    };
                    if entry.is_dirty() {
                        match persist_current_entry_with_cfg(&mut state, None, cwd, config_dir, cfg)
                        {
                            Ok(saved) => {
                                chosen_slug = Some(saved.slug);
                                win.hide();
                            }
                            Err(e) => {
                                dialog::alert_default(&theme::safe_dialog_text(&e));
                            }
                        }
                    } else {
                        chosen_slug = Some(entry.slug);
                        win.hide();
                    }
                }
            }
        }
    }

    app::delete_widget(win);
    chosen_slug
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator_schema::{discover_schemas, load_schema, load_schema_with_cfg};
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-orch-ui-test-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn schema_validation_rejects_invalid_and_accepts_valid() {
        let mut s = default_same_model();
        assert!(validate_schema(&s).is_ok());

        s.workers[0].system_prompt = "x".repeat(orchestrator_schema::MAX_INSTRUCTIONS);
        assert!(validate_schema(&s).is_ok());
        s.workers[0].system_prompt.push('x');
        assert!(validate_schema(&s).is_err());
        s.workers[0].system_prompt.clear();

        // Empty name
        s.name = "   ".into();
        assert!(validate_schema(&s).is_err());
        s.name = "Team".into();

        // Depth bounds
        s.max_depth = 0;
        assert!(validate_schema(&s).is_err());
        s.max_depth = 9;
        assert!(validate_schema(&s).is_err());
        s.max_depth = 3;

        // Session limit bounds
        s.session_limit = 0;
        assert!(validate_schema(&s).is_err());
        s.session_limit = 101;
        assert!(validate_schema(&s).is_err());
        s.session_limit = 10;

        // Concurrent cap bounds only checked when enabled
        s.concurrent_cap_enabled = true;
        s.concurrent_cap = 0;
        assert!(validate_schema(&s).is_err());
        s.concurrent_cap_enabled = false;
        assert!(validate_schema(&s).is_ok());
        s.concurrent_cap = 10;

        // Worker validation: empty workers
        let orig_workers = s.workers.clone();
        s.workers.clear();
        assert!(validate_schema(&s).is_err());
        s.workers = orig_workers;

        // Worker empty ID & whitespace ID
        s.workers[0].id = "".into();
        assert!(validate_schema(&s).is_err());
        s.workers[0].id = "my worker".into();
        assert!(validate_schema(&s).is_err());
        s.workers[0].id = "worker".into();

        // Non-inherit worker must specify backend
        s.workers[0].inherit_parent = false;
        s.workers[0].backend = String::new();
        assert!(validate_schema(&s).is_err());
        s.workers[0].backend = "codex".into();
        assert!(validate_schema(&s).is_ok());

        // Duplicate worker slot IDs
        let dup = s.workers[0].clone();
        s.workers.push(dup);
        assert!(validate_schema(&s).is_err());
        s.workers[1].id = "reviewer".into();
        assert!(validate_schema(&s).is_ok());

        s.workers[0].tools = vec!["Bash(git *)".into()];
        assert!(validate_schema(&s).is_err());
        s.workers[0].tools.clear();
        s.workers[0].check_retries = orchestrator_schema::MAX_CHECK_RETRIES + 1;
        assert!(validate_schema(&s).is_err());
    }

    #[test]
    fn slot_tool_limits_and_check_round_trip_through_the_form() {
        let slot = WorkerSlot {
            tools: vec!["Read".into(), "mcp__git".into()],
            disallowed_tools: vec!["Bash".into()],
            check_command: "cargo check".into(),
            check_retries: 0,
            ..default_same_model().workers[0].clone()
        };
        let mut snap = slot_to_form_snapshot(&slot, 10, "claude");
        assert_eq!(snap.tools, "Read, mcp__git");
        let mut out = slot.clone();
        apply_slot_form_snapshot(&mut out, &snap);
        assert_eq!(out, slot);

        snap.tools = " ,Grep,, ".into();
        snap.check_retries = 99;
        apply_slot_form_snapshot(&mut out, &snap);
        assert_eq!(out.tools, ["Grep"]);
        assert_eq!(out.check_retries, orchestrator_schema::MAX_CHECK_RETRIES);
    }

    #[test]
    fn chats_and_contacts_are_off_by_default_and_round_trip() {
        let mut schema = default_same_model();
        assert!(!schema.siblings_chat && !schema.global_chat);
        let slot = schema.workers[0].clone();
        let mut snap = slot_to_form_snapshot(&slot, 10, "claude");
        assert_eq!(snap.contacts, ContactScope::Family);
        assert_eq!(contacts_to_index(snap.contacts), 0);
        assert_eq!(contacts_from_index(-1), ContactScope::Family);

        snap.contacts = contacts_from_index(1);
        let mut out = slot.clone();
        apply_slot_form_snapshot(&mut out, &snap);
        assert_eq!(out.contacts, ContactScope::Everyone);
        assert_eq!(slot_to_form_snapshot(&out, 10, "claude"), snap);

        schema.siblings_chat = true;
        schema.global_chat = true;
        schema.peer_messaging = false;
        schema.workers[0] = out;
        let saved = normalize_schema_for_save(&schema);
        assert!(saved.siblings_chat && saved.global_chat);
        assert_eq!(saved.workers[0].contacts, ContactScope::Everyone);
    }

    #[test]
    fn normalize_schema_cleans_sentinel_values_and_clamps() {
        let mut s = default_same_model();
        s.name = "  My Team  ".into();
        s.max_depth = 99;
        s.session_limit = 0;
        s.concurrent_cap = 250;
        s.workers[0].model = "Default".into();
        s.workers[0].agent_def = Some("None".into());
        s.workers[0].session_limit = Some(0);
        s.workers[0].concurrent_limit = Some(500);

        let n = normalize_schema_for_save(&s);
        assert_eq!(n.name, "My Team");
        assert_eq!(n.max_depth, 8);
        assert_eq!(n.session_limit, 1);
        assert_eq!(n.concurrent_cap, 100);
        assert_eq!(n.workers[0].model, "");
        assert_eq!(n.workers[0].agent_def, None);
        assert_eq!(n.workers[0].session_limit, Some(1));
        assert_eq!(n.workers[0].concurrent_limit, Some(100));
    }

    #[test]
    fn editor_state_new_duplicate_slot_add_remove_and_dirty_tracking() {
        let root = temp_test_dir("state");
        let cfg_dir = root.join("cfg");
        let proj_dir = root.join("proj");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        let cwd = proj_dir.to_str().unwrap();

        let loaded = discover_schemas(cwd, &cfg_dir);
        let mut state = EditorState::from_discovered(loaded, "nonexistent");
        assert_eq!(state.selected_schema, 0);
        assert!(!state.can_delete_current());
        assert!(!state.current_entry().unwrap().is_dirty());

        // Builtin cannot remove its sole slot
        assert!(state.remove_current_slot().is_err());

        // Duplicate builtin creates User draft
        let dup_idx = state.duplicate_current_schema().unwrap();
        assert_eq!(dup_idx, 1);
        assert!(state.can_delete_current());
        assert!(state.current_entry().unwrap().is_dirty());
        assert_eq!(state.current_entry().unwrap().scope, SchemaScope::User);
        assert_ne!(state.current_entry().unwrap().slug, DEFAULT_SCHEMA_SLUG);

        // Add & remove worker slots
        let slot_idx = state.add_slot().unwrap();
        assert_eq!(slot_idx, 1);
        assert_eq!(state.current_entry().unwrap().schema.workers.len(), 2);
        assert_ne!(
            state.current_entry().unwrap().schema.workers[0].id,
            state.current_entry().unwrap().schema.workers[1].id
        );
        state.remove_current_slot().unwrap();
        assert_eq!(state.current_entry().unwrap().schema.workers.len(), 1);
        assert!(state.remove_current_slot().is_err());

        // New schema produces distinct slug
        let new_idx = state.add_new_schema();
        assert_eq!(new_idx, 2);
        assert!(state.current_entry().unwrap().is_dirty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn dirty_edit_persistence_on_use_schema_covers_builtin_user_and_project() {
        let root = temp_test_dir("use-save");
        let cfg_dir = root.join("cfg");
        let proj_dir = root.join("proj");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        let cwd = proj_dir.to_str().unwrap();

        // 1. Editing Built-in directly and clicking Use Schema saves to User scope
        let mut state =
            EditorState::from_discovered(discover_schemas(cwd, &cfg_dir), DEFAULT_SCHEMA_SLUG);
        state
            .current_entry_mut()
            .unwrap()
            .schema
            .concurrent_cap_enabled = false;
        state.current_entry_mut().unwrap().schema.session_limit = 16;
        assert!(state.current_entry().unwrap().is_dirty());

        let saved_builtin = persist_current_entry(&mut state, None, cwd, &cfg_dir).unwrap();
        assert_eq!(saved_builtin.slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(saved_builtin.scope, SchemaScope::User);

        let reloaded = load_schema(DEFAULT_SCHEMA_SLUG, cwd, &cfg_dir).unwrap();
        assert_eq!(reloaded.scope, SchemaScope::User);
        assert!(!reloaded.schema.concurrent_cap_enabled);
        assert_eq!(reloaded.schema.session_limit, 16);

        // 2. Creating a new unsaved schema and clicking Use Schema persists it to User scope
        state.add_new_schema();
        state.current_entry_mut().unwrap().schema.name = "Review Squad".into();
        state.current_entry_mut().unwrap().schema.workers[0].worktree_isolation = true;
        state.current_entry_mut().unwrap().schema.peer_messaging = false;
        let saved_new = persist_current_entry(&mut state, None, cwd, &cfg_dir).unwrap();
        assert_eq!(saved_new.slug, "review-squad");
        assert_eq!(saved_new.scope, SchemaScope::User);
        assert!(
            load_schema("review-squad", cwd, &cfg_dir)
                .unwrap()
                .schema
                .workers[0]
                .worktree_isolation
        );
        assert!(
            !load_schema("review-squad", cwd, &cfg_dir)
                .unwrap()
                .schema
                .peer_messaging
        );

        // 3. Saving to Project and later editing in-place keeps Project scope
        let saved_proj =
            persist_current_entry(&mut state, Some(SchemaScope::Project), cwd, &cfg_dir).unwrap();
        assert_eq!(saved_proj.scope, SchemaScope::Project);
        state.current_entry_mut().unwrap().schema.max_depth = 4;
        assert!(state.current_entry().unwrap().is_dirty());
        let saved_proj_again = persist_current_entry(&mut state, None, cwd, &cfg_dir).unwrap();
        assert_eq!(saved_proj_again.scope, SchemaScope::Project);
        assert_eq!(
            load_schema("review-squad", cwd, &cfg_dir)
                .unwrap()
                .schema
                .max_depth,
            4
        );

        // 4. Empty cwd rejects Project save cleanly
        assert!(resolve_save_plan(
            state.current_entry().unwrap(),
            Some(SchemaScope::Project),
            ""
        )
        .is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reload_keeps_unsaved_edits_to_saved_schemas() {
        let root = temp_test_dir("reload-dirty");
        let cfg_dir = root.join("cfg");
        let mut state = EditorState::from_discovered(discover_schemas("", &cfg_dir), "");
        for name in ["Alpha", "Beta"] {
            state.add_new_schema();
            state.current_entry_mut().unwrap().schema.name = name.into();
            persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();
        }
        let at =
            |st: &EditorState, slug: &str| st.entries.iter().position(|e| e.slug == slug).unwrap();
        // Edit Alpha, then save Beta.
        let alpha = at(&state, "alpha");
        state.entries[alpha].schema.description = "unsaved".into();
        state.entries[0].schema.max_depth = 5;
        state.selected_schema = at(&state, "beta");
        state.current_entry_mut().unwrap().schema.max_depth = 3;
        persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();

        let alpha = &state.entries[at(&state, "alpha")];
        assert_eq!(alpha.schema.description, "unsaved");
        assert!(alpha.is_dirty() && alpha.persisted);
        assert_eq!(state.entries[0].schema.max_depth, 5);
        assert!(state.entries[0].is_dirty());
        assert!(!state.entries[at(&state, "beta")].is_dirty());
        assert_eq!(state.entries.len(), 3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saving_a_new_schema_never_overwrites_another() {
        let root = temp_test_dir("slug-clash");
        let cfg_dir = root.join("cfg");
        let mut state = EditorState::from_discovered(discover_schemas("", &cfg_dir), "");
        state.add_new_schema();
        state.current_entry_mut().unwrap().schema.name = "Team".into();
        persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();
        let first = std::fs::read(cfg_dir.join("schemas/team.json")).unwrap();

        // Same name, and the same name once turned into a file name.
        for (name, slug) in [("Team", "team-2"), ("team!", "team-3")] {
            state.add_new_schema();
            state.current_entry_mut().unwrap().schema.name = name.into();
            let saved = persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();
            assert_eq!(saved.slug, slug);
        }
        // A file written behind our back is safe too.
        std::fs::write(cfg_dir.join("schemas/other.json"), "{}").unwrap();
        state.add_new_schema();
        state.current_entry_mut().unwrap().schema.name = "Other".into();
        let saved = persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();
        assert_eq!(saved.slug, "other-2");
        assert_eq!(
            std::fs::read(cfg_dir.join("schemas/other.json")).unwrap(),
            b"{}"
        );
        assert_eq!(
            std::fs::read(cfg_dir.join("schemas/team.json")).unwrap(),
            first
        );

        // Saving again goes to its own file.
        state.current_entry_mut().unwrap().schema.max_depth = 4;
        let again = persist_current_entry(&mut state, None, "", &cfg_dir).unwrap();
        assert_eq!(again.slug, "other-2");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn changing_backend_drops_models_it_does_not_offer() {
        let cfg = json!({"cached_models": {"claude": ["opus"], "acp": ["m1"]}});
        assert_eq!(model_for_backend(&cfg, "claude", "opus"), "opus");
        assert_eq!(model_for_backend(&cfg, "acp", "opus"), "");
        assert_eq!(model_for_backend(&cfg, "acp", "Default"), "");
        assert_eq!(effort_for_backend("claude", "", "high"), "high");
        assert_eq!(effort_for_backend("claude", "", "bogus"), "");
    }

    #[test]
    fn model_effort_permission_and_agent_choices_preserve_values() {
        let cfg = json!({
            "cached_models": {
                "claude": ["claude-sonnet-4-5", "opus"]
            }
        });
        let models = available_models_for_backend(&cfg, "claude");
        assert_eq!(models[0], "claude-sonnet-4-5");
        assert!(models.contains(&"opus".to_string()));
        assert!(models.contains(&"haiku".to_string()));

        let efforts = available_efforts_for_backend("claude", "opus", "custom-effort");
        assert_eq!(efforts[0], (String::new(), "Default".to_string()));
        assert!(efforts.iter().any(|(v, _)| v == "high"));
        assert!(efforts.iter().any(|(v, _)| v == "max"));
        assert!(efforts.iter().any(|(v, _)| v == "custom-effort"));

        let perms = permission_mode_choices(&PermissionModePolicy::Override("customMode".into()));
        assert_eq!(perms[0].0, "inherit");
        assert!(perms.iter().any(|(v, _)| v == "acceptEdits"));
        assert!(perms.iter().any(|(v, _)| v == "customMode"));

        let agents = vec![AgentDef {
            name: "reviewer".into(),
            qualified_name: "qa:reviewer".into(),
            ..AgentDef::default()
        }];
        let choices = agent_def_choices(&agents, Some("missing:agent"));
        assert_eq!(choices[0], (None, "None".to_string()));
        assert_eq!(
            choices[1],
            (Some("qa:reviewer".into()), "qa:reviewer".into())
        );
        assert_eq!(
            choices[2],
            (
                Some("missing:agent".into()),
                "missing:agent (missing)".into()
            )
        );
    }

    #[test]
    fn default_same_model_roundtrip_does_not_mutate_or_mark_dirty() {
        let root = temp_test_dir("no-false-dirty");
        let cfg_dir = root.join("cfg");
        let proj_dir = root.join("proj");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        let cwd = proj_dir.to_str().unwrap();

        let mut state =
            EditorState::from_discovered(discover_schemas(cwd, &cfg_dir), DEFAULT_SCHEMA_SLUG);
        assert!(!state.current_entry().unwrap().is_dirty());
        assert_eq!(state.current_entry().unwrap().schema.workers[0].backend, "");

        // Simulate load_slot_to_ui filling disabled backend_choice with cfg["backend"] ("claude")
        let schema_limit = state.current_entry().unwrap().schema.session_limit;
        let snap = slot_to_form_snapshot(
            &state.current_entry().unwrap().schema.workers[0],
            schema_limit,
            "claude",
        );
        assert_eq!(snap.backend, "claude");
        assert_eq!(snap.model, "Default");
        assert!(snap.inherit_parent);

        // Simulate flush_slot_from_ui when switching schemas or clicking Use Schema with zero edits
        apply_slot_form_snapshot(state.current_slot_mut().unwrap(), &snap);
        assert_eq!(state.current_entry().unwrap().schema.workers[0].backend, "");
        assert_eq!(state.current_entry().unwrap().schema.workers[0].model, "");
        assert_eq!(state.current_entry().unwrap().schema.workers[0].effort, "");
        assert!(!state.current_entry().unwrap().is_dirty());

        // Also ensure unchecking inherit_parent applies explicit backend/model/effort cleanly
        let mut custom_snap = snap;
        custom_snap.inherit_parent = false;
        custom_snap.backend = "codex".into();
        custom_snap.model = "gpt-5.4".into();
        custom_snap.effort = "high".into();
        apply_slot_form_snapshot(state.current_slot_mut().unwrap(), &custom_snap);
        assert_eq!(
            state.current_entry().unwrap().schema.workers[0].backend,
            "codex"
        );
        assert_eq!(
            state.current_entry().unwrap().schema.workers[0].model,
            "gpt-5.4"
        );
        assert_eq!(
            state.current_entry().unwrap().schema.workers[0].effort,
            "high"
        );
        assert!(state.current_entry().unwrap().is_dirty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_schema_read_only_behavior_and_override_saving() {
        assert_eq!(scope_tag(SchemaScope::Plugin), "Plugin");

        let root = temp_test_dir("plugin-ui");
        let cfg_dir = root.join("cfg");
        let proj_dir = root.join("proj");
        let plugin_dir = proj_dir.join(".feather-code/plugins/team");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("schemas")).unwrap();
        std::fs::write(
            plugin_dir.join(".feather-code/plugin.json"),
            r#"{"name":"team","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("schemas/squad.json"),
            r#"{
                "name": "Squad",
                "session_limit": 12,
                "workers": [{"id": "w1", "inherit_parent": true}]
            }"#,
        )
        .unwrap();

        let cwd = proj_dir.to_str().unwrap();
        let cfg = crate::trust::trusting(&proj_dir);
        let loaded = discover_schemas_for_editor(cwd, &cfg_dir, &cfg);
        let mut state = EditorState::from_discovered(loaded, "squad");
        let cur = state.current_entry().unwrap();
        assert_eq!(cur.scope, SchemaScope::Plugin);
        assert!(!cur.is_dirty());
        assert!(!state.can_delete_current());
        assert!(format_schema_row(cur).contains("[Plugin]"));

        // Direct save to Plugin scope is rejected
        assert!(resolve_save_plan(cur, Some(SchemaScope::Plugin), cwd).is_err());

        // Duplicating Plugin schema creates a User draft
        let dup_idx = state.duplicate_current_schema().unwrap();
        assert_eq!(state.entries[dup_idx].scope, SchemaScope::User);
        assert!(state.can_delete_current());

        // Editing Plugin schema directly saves as User override preserving slug
        state.selected_schema = state
            .entries
            .iter()
            .position(|e| e.slug == "squad")
            .unwrap();
        state.current_entry_mut().unwrap().schema.session_limit = 20;
        assert!(state.current_entry().unwrap().is_dirty());
        let saved = persist_current_entry_with_cfg(&mut state, None, cwd, &cfg_dir, &cfg).unwrap();
        assert_eq!(saved.slug, "squad");
        assert_eq!(saved.scope, SchemaScope::User);
        assert_eq!(
            load_schema_with_cfg("squad", cwd, &cfg_dir, &cfg)
                .unwrap()
                .schema
                .session_limit,
            20
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn guardrail_validation_and_parsing_rules() {
        let mut s = default_same_model();
        s.warn_cost_usd = Some(1.25);
        s.max_cost_usd = Some(5.0);
        s.warn_tokens = Some(10_000);
        s.max_tokens = Some(50_000);
        assert!(validate_schema(&s).is_ok());

        // Warn > Max rejected
        s.warn_cost_usd = Some(6.0);
        assert!(validate_schema(&s).is_err());
        s.warn_cost_usd = Some(0.0);
        assert!(validate_schema(&s).is_err());
        s.warn_cost_usd = Some(f64::NAN);
        assert!(validate_schema(&s).is_err());
        s.warn_cost_usd = Some(1.25);

        s.warn_tokens = Some(60_000);
        assert!(validate_schema(&s).is_err());
        s.warn_tokens = Some(0);
        assert!(validate_schema(&s).is_err());
        s.warn_tokens = Some(10_000);
        assert!(validate_schema(&s).is_ok());

        // Input parsing helpers
        assert_eq!(parse_opt_cost_input("", "Warn").unwrap(), None);
        assert_eq!(parse_opt_cost_input("$2.50", "Warn").unwrap(), Some(2.5));
        assert!(parse_opt_cost_input("-1", "Warn").is_err());
        assert!(parse_opt_cost_input("abc", "Warn").is_err());

        assert_eq!(parse_opt_tokens_input("", "Warn").unwrap(), None);
        assert_eq!(
            parse_opt_tokens_input("25_000", "Warn").unwrap(),
            Some(25_000)
        );
        assert_eq!(
            parse_opt_tokens_input("25,000", "Warn").unwrap(),
            Some(25_000)
        );
        assert!(parse_opt_tokens_input("0", "Warn").is_err());
    }
}
