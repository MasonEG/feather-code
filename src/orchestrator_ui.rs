//! Modal FLTK Schema Manager & Editor dialog for multi-agent orchestration schemas.

use crate::agent_catalog::{
    self, available_backends_for_cfg, available_efforts_for_backend, available_models_for_backend,
    AgentChoice, AgentSource,
};
use crate::agents::AgentDef;
use crate::form_layout::{Cell, Form, Width};
use crate::modal::{self, EmitTo};
use crate::orchestrator_schema::{
    self, default_schema, delete_schema, discover_schemas_for_editor, save_schema, slugify,
    validate_slug, ContactScope, LoadedSchema, MultiAgentSchema, PermissionModePolicy, SchemaScope,
    SystemPromptPolicy, WorkerSlot, DEFAULT_SCHEMA_SLUG,
};
use crate::paint;
use crate::plugins::PluginRegistry;
use crate::theme::Theme;
use crate::util::escape_menu_label;
use crate::util::shorten_home;
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    enums::{Align, Event, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::Choice,
    misc::Spinner,
    prelude::*,
    text::{TextBuffer, TextEditor, WrapMode},
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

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
];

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
    /// The line of the selected role's catalog that the form shows.
    pub selected_choice: usize,
    /// The connection of the chat that the editor was opened from: what "same connection" means for its models.
    pub chat_backend: String,
}

impl EditorState {
    pub fn from_discovered(
        loaded: Vec<LoadedSchema>,
        active_slug: &str,
        chat_backend: &str,
    ) -> Self {
        let mut entries: Vec<SchemaEntry> =
            loaded.into_iter().map(SchemaEntry::from_loaded).collect();
        if entries.is_empty() {
            entries.push(SchemaEntry::from_loaded(LoadedSchema {
                slug: DEFAULT_SCHEMA_SLUG.to_string(),
                scope: SchemaScope::Builtin,
                path: None,
                schema: default_schema(),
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
            selected_choice: 0,
            chat_backend: chat_backend.to_string(),
        }
    }

    /// What the form shows for the selected role.
    fn slot_snapshot(&self) -> Option<SlotFormSnapshot> {
        let schema = &self.current_entry()?.schema;
        Some(slot_to_form_snapshot(
            schema.workers.get(self.selected_slot)?,
            self.selected_choice,
            schema.session_limit.clamp(1, 100),
            &self.chat_backend,
        ))
    }

    /// Why the selected role cannot get this id. Checked before it is stored, since the spawn lists refer to ids.
    pub fn role_id_problem(&self, id: &str) -> Option<String> {
        let id = id.trim();
        if id.is_empty() {
            return Some("The role ID cannot be empty.".into());
        }
        if id.contains(char::is_whitespace) {
            return Some(format!("Role ID '{id}' cannot contain spaces."));
        }
        self.current_entry()?
            .schema
            .workers
            .iter()
            .enumerate()
            .any(|(i, w)| i != self.selected_slot && w.id == id)
            .then(|| format!("Another role already has the ID '{id}'."))
    }

    /// Switches where the selected role's agent comes from. A new catalog starts with what the role ran on before.
    pub fn set_source(&mut self, source: AgentSource, default_backend: &str) {
        self.selected_choice = 0;
        let Some(slot) = self.current_slot_mut() else {
            return;
        };
        let was = std::mem::replace(&mut slot.source, source);
        if source == AgentSource::Catalog && slot.catalog.is_empty() {
            slot.catalog.push(if was == AgentSource::Fixed {
                AgentChoice {
                    backend: slot.backend.clone(),
                    model: slot.model.clone(),
                    effort: slot.effort.clone(),
                }
            } else {
                AgentChoice {
                    backend: default_backend.to_string(),
                    ..Default::default()
                }
            });
        }
        if source == AgentSource::Fixed && slot.backend.trim().is_empty() {
            slot.backend = default_backend.to_string();
        }
    }

    pub fn add_choice(&mut self, default_backend: &str) {
        let Some(slot) = self.current_slot_mut() else {
            return;
        };
        // Most often the next line is about a connection that is not there yet.
        let backend = agent_catalog::BACKENDS
            .iter()
            .map(|(id, _)| *id)
            .find(|id| !slot.catalog.iter().any(|c| c.backend == *id))
            .unwrap_or(default_backend)
            .to_string();
        slot.catalog.push(AgentChoice {
            backend,
            ..Default::default()
        });
        self.selected_choice = slot.catalog.len() - 1;
    }

    /// Removes the selected line. The last one stays: a catalog has to offer something.
    pub fn remove_choice(&mut self) {
        let idx = self.selected_choice;
        let Some(slot) = self.current_slot_mut() else {
            return;
        };
        if slot.catalog.len() > 1 && idx < slot.catalog.len() {
            slot.catalog.remove(idx);
            self.selected_choice = idx.min(slot.catalog.len() - 1);
        }
    }

    /// Moves the selected line to the top, which makes it the default.
    pub fn make_choice_default(&mut self) {
        let idx = self.selected_choice;
        let Some(slot) = self.current_slot_mut() else {
            return;
        };
        if idx < slot.catalog.len() {
            slot.catalog[..=idx].rotate_right(1);
            self.selected_choice = 0;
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
            workers: vec![WorkerSlot {
                label: "Worker".to_string(),
                purpose: "General-purpose worker.".to_string(),
                ..WorkerSlot::default()
            }],
            ..MultiAgentSchema::default()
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
        self.selected_choice = 0;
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
        self.selected_choice = 0;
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
            ..WorkerSlot::default()
        });
        self.selected_slot = entry.schema.workers.len() - 1;
        self.selected_choice = 0;
        Some(self.selected_slot)
    }

    pub fn remove_current_slot(&mut self) -> Result<usize, String> {
        let slot_idx = self.selected_slot;
        let Some(entry) = self.current_entry_mut() else {
            return Err("No schema selected.".to_string());
        };
        if entry.schema.workers.len() <= 1 {
            return Err("A schema must keep at least one role.".to_string());
        }
        if slot_idx < entry.schema.workers.len() {
            entry.schema.remove_role(slot_idx);
        }
        let new_len = entry.schema.workers.len();
        if self.selected_slot >= new_len {
            self.selected_slot = new_len.saturating_sub(1);
        }
        self.selected_choice = 0;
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
                schema: default_schema(),
            }));
        }
        let pos = next.iter().position(|e| e.slug == select_slug).unwrap_or(0);
        self.entries = next;
        self.selected_schema = pos;
        self.selected_choice = 0;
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
        // Leftovers of another choice under "Runs on" would only confuse whoever reads the file.
        match w.source {
            AgentSource::Fixed => w.catalog.clear(),
            AgentSource::SameConnection => {
                w.backend.clear();
                w.catalog.clear();
            }
            AgentSource::SameAgent | AgentSource::AnyConnection | AgentSource::Catalog => {
                w.backend.clear();
                w.model.clear();
                w.effort.clear();
                if w.source != AgentSource::Catalog {
                    w.catalog.clear();
                }
            }
        }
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
        return Err("Schema must define at least one role.".to_string());
    }

    let mut seen_ids = HashSet::new();
    for (idx, w) in schema.workers.iter().enumerate() {
        let id = w.id.trim();
        if id.is_empty() {
            return Err(format!("Role #{} ID cannot be empty.", idx + 1));
        }
        if id.contains(char::is_whitespace) {
            return Err(format!("Role ID '{id}' cannot contain whitespace."));
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(format!("Duplicate role ID '{id}'."));
        }
        if let Some(lim) = w.session_limit {
            if lim == 0 || lim > 100 {
                return Err(format!(
                    "Role '{id}' session limit must be between 1 and 100."
                ));
            }
        }
        if let Some(cap) = w.concurrent_limit {
            if cap == 0 || cap > 100 {
                return Err(format!(
                    "Role '{id}' concurrent cap must be between 1 and 100."
                ));
            }
        }
        if w.system_prompt.len() > orchestrator_schema::MAX_INSTRUCTIONS {
            return Err(format!("Role '{id}' system prompt cannot exceed 64 KB."));
        }
        crate::tool_policy::check_names(&w.tools, &w.disallowed_tools)
            .map_err(|e| format!("Role '{id}': {e}."))?;
        if w.check_retries > orchestrator_schema::MAX_CHECK_RETRIES {
            return Err(format!(
                "Role '{id}' check retries cannot exceed {}.",
                orchestrator_schema::MAX_CHECK_RETRIES
            ));
        }
        if w.source == AgentSource::Fixed && w.backend.trim().is_empty() {
            return Err(format!("Role '{id}' needs a connection."));
        }
        if w.source == AgentSource::Catalog && w.catalog.is_empty() {
            return Err(format!(
                "Role '{id}' needs at least one agent to choose from."
            ));
        }
    }
    if let Some(problem) = schema.unreachable_roles() {
        return Err(format!("{problem}."));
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

pub fn spawn_list_text(list: Option<&[String]>) -> String {
    match list {
        None => "any role".into(),
        Some([]) => "no one".into(),
        Some(ids) => ids.join(", "),
    }
}

pub fn format_slot_row(slot: &WorkerSlot, idx: usize, cfg: &Value) -> String {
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
    let mut row = format!("{id} — {label} ({})", agent_catalog::summary(slot, cfg));
    if slot.can_spawn.as_ref().is_none_or(|l| !l.is_empty()) {
        row.push_str(&format!(
            "  → {}",
            spawn_list_text(slot.can_spawn.as_deref())
        ));
    }
    esc(&row)
}

/// The "Runs on" choice, in menu order, with what it means for the agent that starts the role.
const SOURCES: [(AgentSource, &str, &str); 5] = [
    (
        AgentSource::SameConnection,
        "Same connection as its spawner",
        "The spawner chooses any model of its own connection. Model and Effort below apply if it does not choose; Default means the spawner's own.",
    ),
    (
        AgentSource::Catalog,
        "Choice from a list",
        "The spawner chooses one of these; the first is the default. Leave Model on Default to allow every model of that connection.",
    ),
    (
        AgentSource::AnyConnection,
        "Any connection",
        "The spawner chooses any connection that is set up on this computer, and any model of it. The default is its own.",
    ),
    (
        AgentSource::Fixed,
        "One fixed agent",
        "Always this connection, model and effort. The spawner has no choice.",
    ),
    (
        AgentSource::SameAgent,
        "Same agent as its spawner",
        "Always the spawner's own connection, model and effort.",
    ),
];

fn source_to_index(source: AgentSource) -> i32 {
    SOURCES.iter().position(|(s, ..)| *s == source).unwrap_or(0) as i32
}

fn source_from_index(idx: i32) -> AgentSource {
    usize::try_from(idx)
        .ok()
        .and_then(|i| SOURCES.get(i))
        .map_or(AgentSource::SameConnection, |(s, ..)| *s)
}

// ---------------------------------------------------------------------------
// FLTK Widgets & Helpers
// ---------------------------------------------------------------------------

fn make_line(x: i32, y: i32, w: i32, h: i32, text: &str) -> Frame {
    let mut f = Frame::new(x, y, w, h, None);
    f.set_label(&esc(text));
    f
}

fn make_label(x: i32, y: i32, w: i32, h: i32, text: &str, theme: &Theme) -> Frame {
    let mut f = make_line(x, y, w, h, text);
    paint::caption(&mut f, theme);
    f
}

fn make_heading(x: i32, y: i32, w: i32, h: i32, text: &str, theme: &Theme) -> Frame {
    let mut f = make_line(x, y, w, h, text);
    paint::heading(&mut f, theme);
    f
}

fn make_input(x: i32, y: i32, w: i32, h: i32, theme: &Theme) -> Input {
    let mut inp = Input::new(x, y, w, h, None);
    paint::input(&mut inp, theme);
    inp
}

fn make_spinner(x: i32, y: i32, w: i32, h: i32, min: f64, max: f64, theme: &Theme) -> Spinner {
    let mut sp = Spinner::new(x, y, w, h, None);
    sp.set_range(min, max);
    sp.set_step(1.0);
    paint::spinner(&mut sp, theme);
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
    paint::check(&mut cb, theme);
    cb
}

/// The rows of the form that come and go or change height.
#[derive(Clone, Copy, PartialEq)]
enum FormRow {
    Roles,
    Catalog,
    Connection,
    Model,
}

struct DialogWidgets {
    form: std::rc::Rc<std::cell::RefCell<Form<FormRow>>>,
    role_heading: Frame,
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
    main_spawn_btn: Button,
    team_hint: Frame,
    source_choice: Choice,
    source_hint: Frame,
    catalog_list: HoldBrowser,
    add_choice_btn: Button,
    rem_choice_btn: Button,
    first_choice_btn: Button,
    can_spawn_btn: Button,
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

fn repopulate_slot_list(list: &mut HoldBrowser, state: &EditorState, cfg: &Value) {
    list.clear();
    let Some(entry) = state.current_entry() else {
        return;
    };
    for (idx, slot) in entry.schema.workers.iter().enumerate() {
        list.add(&format_slot_row(slot, idx, cfg));
    }
    if !entry.schema.workers.is_empty() {
        let pos = state.selected_slot.min(entry.schema.workers.len() - 1);
        list.select((pos + 1) as i32);
    }
}

fn repopulate_catalog(list: &mut HoldBrowser, slot: &WorkerSlot, selected: usize, cfg: &Value) {
    list.clear();
    if slot.source != AgentSource::Catalog {
        return;
    }
    for c in &slot.catalog {
        // The summary of a catalog with one line is that line.
        let one = WorkerSlot {
            source: AgentSource::Catalog,
            catalog: vec![c.clone()],
            ..Default::default()
        };
        list.add(&esc(&agent_catalog::summary(&one, cfg)));
    }
    if !slot.catalog.is_empty() {
        list.select((selected.min(slot.catalog.len() - 1) + 1) as i32);
    }
}

/// Everything that sums up the team: the list of roles, who starts whom, and what cannot work.
fn sync_team(w: &mut DialogWidgets, state: &EditorState, cfg: &Value) {
    repopulate_slot_list(&mut w.slot_list, state, cfg);
    let Some(entry) = state.current_entry() else {
        return;
    };
    if let Some(slot) = entry.schema.workers.get(state.selected_slot) {
        repopulate_catalog(&mut w.catalog_list, slot, state.selected_choice, cfg);
    }
    let show = |b: &mut Button, list: &Option<Vec<String>>| {
        let text = match list {
            None => "Any role".to_string(),
            Some(l) if l.is_empty() => "No one".to_string(),
            Some(l) => l.join(", "),
        };
        b.set_tooltip(&esc(&text));
        b.set_label(&esc(&text));
        b.redraw();
    };
    show(&mut w.main_spawn_btn, &entry.schema.main_can_spawn);
    if let Some(slot) = entry.schema.workers.get(state.selected_slot) {
        show(&mut w.can_spawn_btn, &slot.can_spawn);
    }
    let hint = entry.schema.unreachable_roles().map_or_else(
        || "→ shows which roles a role may start.".to_string(),
        |p| format!("{p}. This cannot be saved yet."),
    );
    w.team_hint.set_label(&esc(&hint));
    let role = entry.schema.workers.get(state.selected_slot);
    let heading = role.map_or_else(|| "Role".into(), |r| format!("Role: {}", r.id));
    w.role_heading.set_label(&esc(&heading));
    let mut form = w.form.borrow_mut();
    let shown = entry.schema.workers.len().clamp(3, 8) as i32;
    form.set_height(
        FormRow::Roles,
        shown * w.slot_list.text_size() * 17 / 10 + 8,
    );
    form.place();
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

    let set = |on: bool, b: &mut Button| {
        if on {
            b.activate();
        } else {
            b.deactivate();
        }
        b.redraw();
    };
    let source = source_from_index(w.source_choice.value());
    let lines = state
        .current_entry()
        .and_then(|e| e.schema.workers.get(state.selected_slot))
        .map_or(0, |s| s.catalog.len());
    let catalog = source == AgentSource::Catalog;
    set(catalog, &mut w.add_choice_btn);
    set(catalog && lines > 1, &mut w.rem_choice_btn);
    set(
        catalog && state.selected_choice > 0,
        &mut w.first_choice_btn,
    );
    // What does not apply to this source is left out rather than greyed.
    {
        let mut form = w.form.borrow_mut();
        form.set_visible(FormRow::Catalog, catalog);
        let fixed = source == AgentSource::Fixed;
        form.set_visible(FormRow::Connection, catalog || fixed);
        let any = matches!(source, AgentSource::SameAgent | AgentSource::AnyConnection);
        form.set_visible(FormRow::Model, !any);
        form.place();
    }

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
    pub source: AgentSource,
    /// The line of the catalog that `backend`, `model` and `effort` are about, if the source is one.
    pub choice: usize,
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
    choice: usize,
    schema_session_limit: usize,
    default_backend: &str,
) -> SlotFormSnapshot {
    let or_default = |b: &str| {
        let b = b.trim();
        if b.is_empty() { default_backend } else { b }
            .trim()
            .to_string()
    };
    let choice = choice.min(slot.catalog.len().saturating_sub(1));
    let (backend, model, effort) = match slot.source {
        AgentSource::Catalog => slot.catalog.get(choice).map_or_else(
            || (or_default(""), "", ""),
            |c| (or_default(&c.backend), c.model.trim(), c.effort.trim()),
        ),
        AgentSource::Fixed => (
            or_default(&slot.backend),
            slot.model.trim(),
            slot.effort.trim(),
        ),
        AgentSource::SameConnection => (or_default(""), slot.model.trim(), slot.effort.trim()),
        AgentSource::SameAgent | AgentSource::AnyConnection => (or_default(""), "", ""),
    };
    let (model, effort) = (
        if model.is_empty() { "Default" } else { model }.to_string(),
        effort.to_string(),
    );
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
        source: slot.source,
        choice,
        backend,
        model,
        effort,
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
    slot.source = snap.source;

    // Fields that the source does not use are disabled and show something else; they must not count as edits.
    let model = snap.model.trim();
    let model = if model.eq_ignore_ascii_case("default") {
        ""
    } else {
        model
    };
    let effort = snap.effort.trim();
    match snap.source {
        AgentSource::Fixed => {
            slot.backend = snap.backend.trim().to_string();
            slot.model = model.to_string();
            slot.effort = effort.to_string();
        }
        AgentSource::SameConnection => {
            slot.model = model.to_string();
            slot.effort = effort.to_string();
        }
        AgentSource::Catalog => {
            if let Some(c) = slot.catalog.get_mut(snap.choice) {
                c.backend = snap.backend.trim().to_string();
                c.model = model.to_string();
                c.effort = effort.to_string();
            }
        }
        AgentSource::SameAgent | AgentSource::AnyConnection => {}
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
    let title = format!("Worker System Prompt — {slot_label}");
    let row = paint::row_height(theme);
    let (w, h) = (
        (theme.size * 36).max(640),
        460.min(paint::screen_size().1 - 80),
    );
    let mut win = paint::dialog(w, h, &title, theme);
    win.make_resizable(true);
    win.size_range(420, 280, 0, 0);

    let line_h = theme.size + 8;
    let text = "Custom replaces the parent prompt. Append adds instructions below it.";
    let mut hint = make_line(18, 12, w - 36, line_h, text);
    paint::hint(&mut hint, theme);

    let mut buf = TextBuffer::default();
    buf.can_undo(true);
    buf.set_text(initial);

    let btn_y = h - 18 - row;
    let edit_y = 12 + line_h + 8;
    let mut editor = TextEditor::new(18, edit_y, w - 36, btn_y - 14 - edit_y, None);
    editor.set_buffer(buf.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, theme, false);
    win.resizable(&editor);

    let clear_w = paint::button_width("Clear", theme, false, 88);
    let cancel_w = paint::button_width("Cancel", theme, false, 88);
    let save_w = paint::button_width("Save", theme, true, 88);
    let save_x = w - 18 - save_w;
    // In a group of their own, or they would be stretched along with the editor.
    let bar = Group::new(18, btn_y, w - 36, row, None);
    let spacer = Frame::new(18 + clear_w, btn_y, 1, row, None);
    let mut btn_clear = Button::new(18, btn_y, clear_w, row, "Clear");
    let mut btn_cancel = Button::new(save_x - 8 - cancel_w, btn_y, cancel_w, row, "Cancel");
    let mut btn_save = Button::new(save_x, btn_y, save_w, row, "Save");
    paint::button(&mut btn_clear, theme, false);
    paint::button(&mut btn_cancel, theme, false);
    paint::button(&mut btn_save, theme, true);
    bar.end();
    bar.resizable(&spacer);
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

/// Which roles an agent may start: `Some(None)` for all of them, the outer `None` if the dialog was cancelled.
fn choose_roles_dialog(
    who: &str,
    roles: &[(String, String)],
    current: Option<&[String]>,
    theme: &Theme,
) -> Option<Option<Vec<String>>> {
    let row = paint::row_height(theme);
    let size = paint::control_size(theme);
    let line_h = theme.size + 8;
    let names: Vec<String> = roles
        .iter()
        .map(|(id, label)| {
            if label.trim().is_empty() || label == id {
                id.clone()
            } else {
                format!("{id} — {}", label.trim())
            }
        })
        .collect();
    let all_label = "Any role, also ones added later";
    let widest = names
        .iter()
        .map(|n| paint::check_width(n, size) + 20)
        .chain([paint::check_width(all_label, size)])
        .max()
        .unwrap_or(0);
    let w = (widest + 36 + paint::scrollbar_size(theme)).clamp(340, 640);
    let shown = (roles.len() as i32).min(10);
    let h = 14 + line_h + 8 + row + 4 + shown * row + 16 + row + 18;
    let mut win = paint::dialog(w, h, "May start", theme);

    let mut y = 14;
    let _title = make_heading(18, y, w - 36, line_h, &format!("{who} may start"), theme);
    y += line_h + 8;
    let mut all_cb = make_check(18, y, w - 36, row, all_label, theme);
    all_cb.set_value(current.is_none());
    y += row + 4;
    let mut scroll = Scroll::new(18, y, w - 36, shown * row, None);
    scroll.set_type(ScrollType::Vertical);
    paint::scroll(&mut scroll, theme, false);
    let mut checks = Vec::with_capacity(roles.len());
    for (i, name) in names.iter().enumerate() {
        let cw = w - 56 - paint::scrollbar_size(theme);
        let mut cb = make_check(38, y + i as i32 * row, cw, row, name, theme);
        cb.set_value(current.is_none_or(|ids| ids.contains(&roles[i].0)));
        if current.is_none() {
            cb.deactivate();
        }
        checks.push(cb);
    }
    scroll.end();
    {
        let mut checks = checks.clone();
        all_cb.set_callback(move |b| {
            for cb in &mut checks {
                if b.value() {
                    cb.set_value(true);
                    cb.deactivate();
                } else {
                    cb.activate();
                }
                cb.redraw();
            }
        });
    }

    let ok_w = paint::button_width("OK", theme, true, 88);
    let cancel_w = paint::button_width("Cancel", theme, false, 88);
    let btn_y = h - 18 - row;
    let mut cancel = Button::new(w - 18 - ok_w - 8 - cancel_w, btn_y, cancel_w, row, "Cancel");
    let mut ok = Button::new(w - 18 - ok_w, btn_y, ok_w, row, "OK");
    paint::button(&mut cancel, theme, false);
    paint::button(&mut ok, theme, true);
    win.end();

    let accepted = std::rc::Rc::new(std::cell::Cell::new(false));
    cancel.set_callback(|b| {
        if let Some(mut w) = b.window() {
            w.hide();
        }
    });
    {
        let accepted = accepted.clone();
        ok.set_callback(move |b| {
            accepted.set(true);
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
    }
    win.set_callback(|w| w.hide());
    win.handle(|w, ev| {
        if ev == Event::KeyDown && app::event_key() == Key::Escape {
            w.hide();
            return true;
        }
        false
    });
    win.show();
    while win.shown() {
        app::wait();
    }
    let chosen = accepted.get().then(|| {
        (!all_cb.value()).then(|| {
            roles
                .iter()
                .zip(&checks)
                .filter(|(_, cb)| cb.value())
                .map(|((id, _), _)| id.clone())
                .collect()
        })
    });
    app::delete_widget(win);
    chosen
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
    let slot = entry.schema.workers.get(state.selected_slot);
    if let Some((slot, snap)) = slot.zip(state.slot_snapshot()) {
        w.slot_id_inp.set_value(&snap.id);
        w.slot_label_inp.set_value(&snap.label);
        w.slot_purpose_inp.set_value(&snap.purpose);
        let _ = w.slot_purpose_inp.set_position(0);
        let source = source_to_index(snap.source);
        w.source_choice.set_value(source);
        w.source_hint.set_label(&esc(SOURCES[source as usize].2));
        w.source_hint.redraw();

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

        let model = crate::model_picker::normalize_model_value(&snap.model);
        populate_models_widget(&mut w.model_choice, cfg, &snap.backend, &model);
        w.effort_values =
            populate_efforts_widget(&mut w.effort_choice, &snap.backend, &model, &snap.effort);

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
    sync_team(w, state, cfg);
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
        let _ = w.desc_inp.set_position(0);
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
    // The menu already shows the new source when it was just changed, but the fields are still about the old one.
    let source = match state.current_slot_mut() {
        Some(s) => s.source,
        None => return,
    };
    let choice = state.selected_choice;
    let new_id = w.slot_id_inp.value().trim().to_string();
    let id_ok = state.role_id_problem(&new_id).is_none();
    if id_ok {
        let slot_idx = state.selected_slot;
        if let Some(entry) = state.current_entry_mut() {
            let old = std::mem::replace(&mut entry.schema.workers[slot_idx].id, new_id);
            let new = entry.schema.workers[slot_idx].id.clone();
            if old != new {
                entry.schema.rename_role(&old, &new);
            }
        }
    }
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
        id: slot.id.clone(),
        label: w.slot_label_inp.value(),
        purpose: w.slot_purpose_inp.value(),
        source,
        choice,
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
    chat_backend: &str,
    config_dir: &Path,
) -> Option<String> {
    dialog(cfg, cwd, active_slug, chat_backend, config_dir)
}

/// Modal FLTK Schema Manager & Editor dialog.
/// Returns `Some(selected_slug)` when the user clicks **Use Schema** (saving dirty/unsaved edits
/// to disk first so the session loads the edited configuration), or `None` on Cancel/Close.
pub fn dialog(
    cfg: &Value,
    cwd: &str,
    active_slug: &str,
    chat_backend: &str,
    config_dir: &Path,
) -> Option<String> {
    let theme = Theme::from_config(cfg);
    let agents_trusted = crate::agents_ui::project_counts(cfg, cwd);
    let mut discovered_agents = PluginRegistry::discover(cwd, cfg).all_agents(cwd);

    let lbl_sz = paint::control_size(&theme);
    let row_h = paint::row_height(&theme);
    let line_h = theme.size + 8;
    let spin_w = (theme.size * 5).max(92);
    let (screen_w, screen_h) = paint::screen_size();
    let win_w = (screen_w * 7 / 8).min(theme.size * 110);
    let win_h = (screen_h * 7 / 8).min(theme.size * 80);
    let left_buttons =
        ["New", "Duplicate", "Delete"].map(|l| paint::button_width(l, &theme, false, 62));
    let [new_w, dup_w, del_w] = left_buttons;
    let discovered = discover_schemas_for_editor(cwd, config_dir, cfg);
    let widest = discovered
        .iter()
        .map(|l| {
            let row = format_schema_row(&SchemaEntry::from_loaded(l.clone()));
            paint::label_width(&row, lbl_sz) + 12
        })
        .max()
        .unwrap_or(0);
    let left_w = (new_w + dup_w + del_w + 16).max(widest.min(theme.size * 22));
    let right_x = 18 + left_w + 14;
    let right_w = win_w - right_x - 18;
    let body_y = 12 + line_h + 8;
    let footer_y = win_h - 18 - row_h;
    let body_h = footer_y - 14 - body_y;

    let mut win = paint::dialog(win_w, win_h, "Multi-Agent Schemas", &theme);
    win.make_resizable(true);

    let user_dir_disp = shorten_home(&orchestrator_schema::user_schemas_dir(config_dir));
    let proj_dir_disp = if cwd.trim().is_empty() {
        "(no project folder)".to_string()
    } else {
        shorten_home(&orchestrator_schema::project_schemas_dir(cwd))
    };
    let folders = format!("User: {user_dir_disp}   ·   Project: {proj_dir_disp}");
    let mut hint = make_line(18, 12, win_w - 36, line_h, &folders);
    paint::hint(&mut hint, &theme);
    hint.set_align(Align::Left | Align::Inside | Align::Clip);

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
        SourceChanged,
        SelectChoice,
        AddChoice,
        RemoveChoice,
        FirstChoice,
        MainMayStart,
        RoleMayStart,
        DepthChanged,
        EffortChanged,
        BackendChanged,
        ModelChanged,
        ToggleSlotLimits,
        SlotPromptPolicyChanged,
        EditSlotPrompt,
        ManageAgents,
        SaveUser,
        SaveProject,
        Cancel,
        UseSchema,
    }
    let (tx, rx_msg) = modal::channel::<Msg>();

    let body_group = Group::new(18, body_y, win_w - 36, body_h, None);

    // Left Pane: Schema browser + New / Duplicate / Delete
    let left_group = Group::new(18, body_y, left_w, body_h, None);
    let list_h = body_h - row_h - 8;
    let mut schema_list = HoldBrowser::new(18, body_y, left_w, list_h, None);
    paint::list_or(&mut schema_list, &theme, "No schemas yet");
    schema_list.emit_to(&tx, Msg::SelectSchema);

    let lby = body_y + body_h - row_h;
    let mut new_btn = Button::new(18, lby, new_w, row_h, "New");
    let mut dup_btn = Button::new(18 + new_w + 8, lby, dup_w, row_h, "Duplicate");
    let mut del_btn = Button::new(18 + new_w + dup_w + 16, lby, del_w, row_h, "Delete");
    paint::button(&mut new_btn, &theme, false);
    paint::button(&mut dup_btn, &theme, false);
    paint::button(&mut del_btn, &theme, false);
    new_btn.emit_to(&tx, Msg::NewSchema);
    dup_btn.emit_to(&tx, Msg::DuplicateSchema);
    del_btn.emit_to(&tx, Msg::DeleteSchema);
    left_group.end();
    left_group.resizable(&schema_list);

    // Right Pane: Scrollable Schema Settings + Worker Slots Editor
    let mut right_scroll = Scroll::new(right_x, body_y, right_w, body_h, None);
    right_scroll.set_type(ScrollType::Vertical);
    paint::scroll(&mut right_scroll, &theme, true);

    let caption_w = [
        "Main chat may start",
        "Description",
        "Permission mode",
        "Per-session limit",
        "Warn cost ($)",
        "Agent definition",
        "System prompt",
        "Check command",
    ]
    .iter()
    .map(|l| paint::label_width(l, lbl_sz))
    .max()
    .unwrap_or(156)
        + 8;
    // `Form::place` gives everything its real position and width.
    let caption = |text: &str| make_label(0, 0, caption_w, row_h, text, &theme);
    let heading = |text: &str| make_heading(0, 0, 100, row_h, text, &theme);
    let input = || make_input(0, 0, 100, row_h, &theme);
    let choice = || make_choice(0, 0, 100, row_h, &theme);
    let spinner = |min: f64, max: f64| make_spinner(0, 0, spin_w, row_h, min, max, &theme);
    let check = |text: &str| make_check(0, 0, 100, row_h, text, &theme);
    let button = |text: &str, msg: Msg| {
        let mut b = Button::new(0, 0, 100, row_h, None);
        b.set_label(text);
        paint::button(&mut b, &theme, false);
        b.emit_to(&tx, msg);
        b
    };
    let fill = |min: i32| Width::Fill(min);
    let caption_cell =
        |f: &Frame, text: &str| Cell::new(f, Width::Fixed(paint::label_width(text, lbl_sz)));
    let check_cell =
        |c: &CheckButton, text: &str| Cell::new(c, Width::Fixed(paint::check_width(text, lbl_sz)));
    let button_cell = |b: &Button, text: &str| {
        Cell::new(
            b,
            Width::Fixed(paint::button_width(text, &theme, false, 78)),
        )
    };
    let spin_cell = |s: &Spinner| Cell::new(s, Width::Fixed(spin_w));
    let mut form = Form::new(&right_scroll, caption_w, &theme);

    // The schema and its team.
    form.section(false);
    form.heading(vec![Cell::new(&heading("Schema"), fill(100))]);
    let name_inp = input();
    form.field(&caption("Name"), vec![Cell::new(&name_inp, fill(200))]);
    let desc_inp = input();
    form.field(
        &caption("Description"),
        vec![Cell::new(&desc_inp, fill(200))],
    );

    let add_slot_btn = button("Add role", Msg::AddSlot);
    let rem_slot_btn = button("Remove", Msg::RemoveSlot);
    form.heading(vec![
        Cell::new(&heading("Team"), fill(100)),
        button_cell(&add_slot_btn, "Add role"),
        button_cell(&rem_slot_btn, "Remove"),
    ]);
    let main_spawn_btn = button("", Msg::MainMayStart);
    let mut max_depth_spin = spinner(1.0, 8.0);
    max_depth_spin.set_tooltip(
        "1: the main chat starts agents, which start none.\n2: those may start agents too, and so on.",
    );
    max_depth_spin.emit_to(&tx, Msg::DepthChanged);
    form.field(
        &caption("Main chat may start"),
        vec![
            Cell::new(&main_spawn_btn, fill(120)),
            caption_cell(&caption("Max depth"), "Max depth"),
            spin_cell(&max_depth_spin),
        ],
    );
    let mut slot_list = HoldBrowser::new(0, 0, 100, row_h * 4, None);
    paint::list_or(&mut slot_list, &theme, "No roles yet");
    slot_list.emit_to(&tx, Msg::SelectSlot);
    form.line(0, vec![Cell::new(&slot_list, fill(200))])
        .tall(row_h * 4)
        .key(FormRow::Roles);
    let mut team_hint = make_line(0, 0, 100, line_h, "");
    paint::hint(&mut team_hint, &theme);
    form.hint(&team_hint, false);

    // The selected role.
    form.section(true);
    let role_heading = heading("Role");
    form.heading(vec![Cell::new(&role_heading, fill(100))]);
    let slot_id_inp = input();
    let slot_label_inp = input();
    form.field(
        &caption("Role ID"),
        vec![
            Cell::new(&slot_id_inp, fill(110)),
            caption_cell(&caption("Label"), "Label"),
            Cell::new(&slot_label_inp, fill(110)),
        ],
    );
    let slot_purpose_inp = input();
    form.field(
        &caption("Purpose"),
        vec![Cell::new(&slot_purpose_inp, fill(200))],
    );
    let can_spawn_btn = button("", Msg::RoleMayStart);
    form.field(
        &caption("May start"),
        vec![Cell::new(&can_spawn_btn, fill(120))],
    );

    let mut source_choice = choice();
    for (_, label, _) in SOURCES {
        source_choice.add_choice(&escape_menu_label(label));
    }
    source_choice.emit_to(&tx, Msg::SourceChanged);
    form.field(
        &caption("Runs on"),
        vec![Cell::new(&source_choice, fill(200))],
    );
    let mut source_hint = make_line(0, 0, 100, line_h, "");
    paint::hint(&mut source_hint, &theme);
    form.hint(&source_hint, true);

    let mut catalog_list = HoldBrowser::new(0, 0, 100, row_h * 3 + 8, None);
    paint::list_or(&mut catalog_list, &theme, "No agents listed yet");
    catalog_list.emit_to(&tx, Msg::SelectChoice);
    let add_choice_btn = button("Add", Msg::AddChoice);
    let rem_choice_btn = button("Remove", Msg::RemoveChoice);
    let first_choice_btn = button("Make default", Msg::FirstChoice);
    form.field(
        &caption("List"),
        vec![
            Cell::new(&catalog_list, fill(150)),
            Cell::stack(
                &[&add_choice_btn, &rem_choice_btn, &first_choice_btn],
                paint::button_width("Make default", &theme, false, 78),
            ),
        ],
    )
    .tall(row_h * 3 + 8)
    .key(FormRow::Catalog);

    let mut backend_choice = choice();
    let backend_opts = available_backends_for_cfg(cfg);
    let mut backend_values = Vec::with_capacity(backend_opts.len());
    for (id, label) in backend_opts {
        backend_choice.add_choice(&escape_menu_label(&label));
        backend_values.push(id);
    }
    backend_choice.emit_to(&tx, Msg::BackendChanged);
    form.field(
        &caption("Connection"),
        vec![Cell::new(&backend_choice, fill(150))],
    )
    .key(FormRow::Connection);

    let mut model_choice = crate::model_picker::ModelField::new(0, 0, 200, row_h, None);
    model_choice.apply_dialog_theme(&theme);
    model_choice.set_tooltip("Default leaves the model open: see the note under Runs on.\nA model in the agent definition comes before the spawner's own.\nType a model ID, or press ↓ to search.");
    {
        let tx_m = tx.clone();
        model_choice.set_on_change(move |_| tx_m.send(Msg::ModelChanged));
    }
    let mut effort_choice = choice();
    effort_choice.emit_to(&tx, Msg::EffortChanged);
    form.field(
        &caption("Model"),
        vec![
            Cell::model(&model_choice, 170),
            caption_cell(&caption("Effort"), "Effort"),
            Cell::new(&effort_choice, Width::Fixed((theme.size * 8).max(120))),
        ],
    )
    .key(FormRow::Model);

    form.heading(vec![Cell::new(
        &heading("Role limits and permissions"),
        fill(100),
    )]);
    let slot_perm_choice = choice();
    form.field(
        &caption("Permission mode"),
        vec![Cell::new(&slot_perm_choice, fill(160))],
    );
    let mut worktree_cb = check("Isolate in git worktree");
    worktree_cb.set_tooltip(
        "Always works in a worktree, and cannot start outside a git repository.\nAn agent definition can ask for one as well. That applies only inside a repository.",
    );
    form.line(0, vec![Cell::new(&worktree_cb, fill(200))]);
    let text = "Override session limit";
    let mut slot_limit_cb = check(text);
    slot_limit_cb.emit_to(&tx, Msg::ToggleSlotLimits);
    let slot_limit_spin = spinner(1.0, 100.0);
    form.line(
        0,
        vec![
            check_cell(&slot_limit_cb, text),
            spin_cell(&slot_limit_spin),
        ],
    );
    let text = "Limit how many run at once";
    let mut slot_cap_cb = check(text);
    slot_cap_cb.emit_to(&tx, Msg::ToggleSlotLimits);
    let slot_cap_spin = spinner(1.0, 100.0);
    form.line(
        0,
        vec![check_cell(&slot_cap_cb, text), spin_cell(&slot_cap_spin)],
    );
    let mut contacts_choice = choice();
    for (_, label) in CONTACT_CHOICES {
        contacts_choice.add_choice(&escape_menu_label(label));
    }
    contacts_choice.set_value(0);
    contacts_choice.set_tooltip(
        "Whom this worker may message. Wider contacts let a worker with few permissions\n\
         influence one with more.",
    );
    form.field(
        &caption("Contacts"),
        vec![Cell::new(&contacts_choice, fill(200))],
    );

    form.heading(vec![Cell::new(
        &heading("Role prompt, tools and check"),
        fill(100),
    )]);
    let agent_choice = choice();
    let mut agents_btn = button("Manage…", Msg::ManageAgents);
    agents_btn.set_tooltip("View, create and edit agent definitions");
    form.field(
        &caption("Agent definition"),
        vec![
            Cell::new(&agent_choice, fill(150)),
            button_cell(&agents_btn, "Manage…"),
        ],
    );
    let mut slot_sp_policy_choice = choice();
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
    let slot_sp_edit_btn = button("Edit prompt…", Msg::EditSlotPrompt);
    form.field(
        &caption("System prompt"),
        vec![
            Cell::new(&slot_sp_policy_choice, fill(160)),
            button_cell(&slot_sp_edit_btn, "Edit prompt ●"),
        ],
    );
    let mut inherit_orch_cb = check("Gets the instructions for agents that start others");
    inherit_orch_cb
        .set_tooltip("Passes on the schema's instructions. Needs a role that may start others.");
    form.line(0, vec![Cell::new(&inherit_orch_cb, fill(200))]);

    let limits_tip = "Comma-separated Claude Code tool names (Read, Bash, mcp__server for a whole MCP server).\n\
        Limits work for Claude and API workers; other agents refuse to start with them.";
    let mut tools_inp = input();
    tools_inp.set_tooltip(&format!("Empty allows all tools.\n{limits_tip}"));
    form.field(
        &caption("Allowed tools"),
        vec![Cell::new(&tools_inp, fill(200))],
    );
    let mut blocked_inp = input();
    blocked_inp.set_tooltip(limits_tip);
    form.field(
        &caption("Blocked tools"),
        vec![Cell::new(&blocked_inp, fill(200))],
    );
    let mut check_inp = input();
    check_inp.set_tooltip(
        "Runs in the worker's folder when its turn ends; must succeed before the work counts as completed.",
    );
    let mut retries_spin = spinner(0.0, orchestrator_schema::MAX_CHECK_RETRIES as f64);
    retries_spin.set_tooltip("How often a failed check sends the worker back to fix it.");
    form.field(
        &caption("Check command"),
        vec![
            Cell::new(&check_inp, fill(120)),
            caption_cell(&caption("Retries"), "Retries"),
            spin_cell(&retries_spin),
        ],
    );

    // What holds for the whole schema.
    form.section(false);
    form.heading(vec![Cell::new(
        &heading("Limits for the whole team"),
        fill(100),
    )]);
    let session_limit_spin = spinner(1.0, 100.0);
    form.field(
        &caption("Per-session limit"),
        vec![spin_cell(&session_limit_spin)],
    );
    let text = "Enable concurrent max cap";
    let mut conc_cap_cb = check(text);
    conc_cap_cb.emit_to(&tx, Msg::ToggleConcurrentCap);
    let conc_cap_spin = spinner(1.0, 100.0);
    form.line(
        0,
        vec![check_cell(&conc_cap_cb, text), spin_cell(&conc_cap_spin)],
    );

    form.heading(vec![Cell::new(&heading("Messages"), fill(100))]);
    let mut peer_cb = check("Workers can message each other and their parent");
    peer_cb.emit_to(&tx, Msg::TogglePeer);
    form.line(0, vec![Cell::new(&peer_cb, fill(200))]);
    // Indented under the box they depend on.
    let chat_tip =
        esc("Posts wake nobody; an @mention does. Each agent reads the posts, which costs tokens.");
    let mut siblings_chat_cb = check("Group chat for workers of the same parent");
    siblings_chat_cb.set_tooltip(&chat_tip);
    form.line(20, vec![Cell::new(&siblings_chat_cb, fill(200))]);
    let mut global_chat_cb = check("Group chat for all agents");
    global_chat_cb.set_tooltip(&chat_tip);
    form.line(20, vec![Cell::new(&global_chat_cb, fill(200))]);

    form.heading(vec![Cell::new(
        &heading("Permissions and budget"),
        fill(100),
    )]);
    let schema_perm_choice = choice();
    form.field(
        &caption("Permission mode"),
        vec![Cell::new(&schema_perm_choice, fill(160))],
    );
    let max_w =
        paint::label_width("Max cost ($)", lbl_sz).max(paint::label_width("Max tokens", lbl_sz));
    let warn_cost_inp = input();
    let max_cost_inp = input();
    form.field(
        &caption("Warn cost ($)"),
        vec![
            Cell::new(&warn_cost_inp, fill(96)),
            Cell::new(&caption("Max cost ($)"), Width::Fixed(max_w)),
            Cell::new(&max_cost_inp, fill(96)),
        ],
    );
    let warn_tokens_inp = input();
    let max_tokens_inp = input();
    form.field(
        &caption("Warn tokens"),
        vec![
            Cell::new(&warn_tokens_inp, fill(96)),
            Cell::new(&caption("Max tokens"), Width::Fixed(max_w)),
            Cell::new(&max_tokens_inp, fill(96)),
        ],
    );

    form.heading(vec![Cell::new(
        &heading("Instructions for agents that start others"),
        fill(100),
    )]);
    let instr_buf = TextBuffer::default();
    let mut instr_editor = TextEditor::new(0, 0, 100, row_h * 4, None);
    instr_editor.set_buffer(instr_buf.clone());
    instr_editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut instr_editor, &theme, false);
    form.line(0, vec![Cell::new(&instr_editor, fill(200))])
        .takes_rest(row_h * 4);

    right_scroll.end();
    body_group.end();
    body_group.resizable(&right_scroll);
    let form_min_w = form.min_width();
    let form = std::rc::Rc::new(std::cell::RefCell::new(form));
    {
        let form = form.clone();
        right_scroll.resize_callback(move |_, _, _, _, _| {
            if let Ok(mut form) = form.try_borrow_mut() {
                form.place();
            }
        });
    }

    // Footer bar (right-to-left measured button widths)
    let footer_group = Group::new(18, footer_y, win_w - 36, row_h, None);
    let use_w = paint::button_width("Use Schema", &theme, true, 118);
    let cancel_w = paint::button_width("Cancel", &theme, false, 92);
    let save_proj_w = paint::button_width("Save to Project", &theme, false, 128);
    let save_user_w = paint::button_width("Save to User", &theme, false, 116);
    let use_x = win_w - 18 - use_w;
    let cancel_x = use_x - 8 - cancel_w;
    let save_proj_x = cancel_x - 8 - save_proj_w;
    let save_user_x = save_proj_x - 8 - save_user_w;

    let status_w = (save_user_x - 26).max(120);
    let mut status_frame = make_line(18, footer_y, status_w, row_h, "");
    paint::hint(&mut status_frame, &theme);

    let mut save_user_btn = Button::new(save_user_x, footer_y, save_user_w, row_h, "Save to User");
    let mut save_proj_btn =
        Button::new(save_proj_x, footer_y, save_proj_w, row_h, "Save to Project");
    let mut cancel_btn = Button::new(cancel_x, footer_y, cancel_w, row_h, "Cancel");
    let mut use_btn = Button::new(use_x, footer_y, use_w, row_h, "Use Schema");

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
    let min_w = (right_x + form_min_w + 18).max(18 + win_w - save_user_x + 160);
    win.size_range(min_w.min(win_w), (row_h * 14).min(win_h), 0, 0);

    win.emit_to(&tx, Msg::Cancel);
    let rx = rx_msg;
    {
        let tx = tx.clone();
        win.handle(move |_, ev| {
            if ev == Event::KeyDown && app::event_key() == Key::Escape {
                tx.send(Msg::Cancel);
                return true;
            }
            false
        });
    }

    let mut state = EditorState::from_discovered(discovered, active_slug, chat_backend);
    let mut widgets = DialogWidgets {
        form,
        role_heading,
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
        main_spawn_btn,
        team_hint,
        source_choice,
        source_hint,
        catalog_list,
        add_choice_btn,
        rem_choice_btn,
        first_choice_btn,
        can_spawn_btn,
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
                            state.selected_choice = 0;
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
                        state.selected_choice = 0;
                        load_state_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        win.redraw();
                        continue;
                    }
                    let prompt = format!(
                        "Delete {} schema '{}' ({})?",
                        scope_tag(entry.scope).to_lowercase(),
                        entry.schema.name,
                        entry.slug
                    );
                    if crate::prompt::confirm(&prompt, "Cancel", "Delete") {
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
                                crate::prompt::alert(&e);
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
                            state.selected_choice = 0;
                            load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            win.redraw();
                        }
                    }
                }
                Msg::AddSlot => {
                    flush_ui_to_state(&widgets, &mut state);
                    if state.add_slot().is_some() {
                        load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        let _ = widgets.slot_id_inp.take_focus();
                        win.redraw();
                    }
                }
                Msg::RemoveSlot => {
                    flush_ui_to_state(&widgets, &mut state);
                    match state.remove_current_slot() {
                        Ok(_) => {
                            load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                            win.redraw();
                        }
                        Err(msg) => {
                            crate::prompt::alert(&msg);
                        }
                    }
                }
                Msg::SourceChanged => {
                    let source = source_from_index(widgets.source_choice.value());
                    flush_ui_to_state(&widgets, &mut state);
                    state.set_source(source, chat_backend);
                    load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                    win.redraw();
                }
                Msg::SelectChoice => {
                    let line = widgets.catalog_list.value();
                    if line > 0 && (line - 1) as usize != state.selected_choice {
                        flush_ui_to_state(&widgets, &mut state);
                        state.selected_choice = (line - 1) as usize;
                        load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                        win.redraw();
                    }
                }
                Msg::AddChoice | Msg::RemoveChoice | Msg::FirstChoice => {
                    flush_ui_to_state(&widgets, &mut state);
                    match msg {
                        Msg::AddChoice => state.add_choice(chat_backend),
                        Msg::RemoveChoice => state.remove_choice(),
                        _ => state.make_choice_default(),
                    }
                    load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                    win.redraw();
                }
                Msg::MainMayStart | Msg::RoleMayStart => {
                    flush_ui_to_state(&widgets, &mut state);
                    let slot_idx = state.selected_slot;
                    let Some(entry) = state.current_entry_mut() else {
                        continue;
                    };
                    let main = matches!(msg, Msg::MainMayStart);
                    let roles: Vec<(String, String)> = entry
                        .schema
                        .workers
                        .iter()
                        .map(|w| (w.id.clone(), w.label.clone()))
                        .collect();
                    let (who, list) = if main {
                        (
                            "The main chat".to_string(),
                            &mut entry.schema.main_can_spawn,
                        )
                    } else {
                        let slot = &mut entry.schema.workers[slot_idx];
                        (slot.id.clone(), &mut slot.can_spawn)
                    };
                    if let Some(chosen) = choose_roles_dialog(&who, &roles, list.as_deref(), &theme)
                    {
                        *list = chosen;
                        sync_team(&mut widgets, &state, cfg);
                        win.redraw();
                    }
                }
                Msg::DepthChanged | Msg::EffortChanged => {
                    flush_ui_to_state(&widgets, &mut state);
                    sync_team(&mut widgets, &state, cfg);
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
                    sync_team(&mut widgets, &state, cfg);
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
                    sync_team(&mut widgets, &state, cfg);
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
                Msg::ManageAgents => {
                    flush_ui_to_state(&widgets, &mut state);
                    let current = state
                        .current_slot_mut()
                        .and_then(|s| s.agent_def.clone())
                        .unwrap_or_default();
                    let label = Some("Use for this role");
                    let out = crate::agents_ui::dialog(
                        cfg,
                        cwd,
                        config_dir,
                        agents_trusted,
                        &current,
                        label,
                    );
                    discovered_agents = out.agents;
                    if let (Some(name), Some(slot)) = (out.chosen, state.current_slot_mut()) {
                        slot.agent_def = Some(name);
                    }
                    load_slot_to_ui(&mut widgets, &state, cfg, &discovered_agents);
                    win.redraw();
                }
                Msg::SaveUser => {
                    let bad_id = state.role_id_problem(&widgets.slot_id_inp.value());
                    if let Err(e) = bad_id.map_or_else(|| validate_guardrail_inputs(&widgets), Err)
                    {
                        crate::prompt::alert(&e);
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
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::SaveProject => {
                    let bad_id = state.role_id_problem(&widgets.slot_id_inp.value());
                    if let Err(e) = bad_id.map_or_else(|| validate_guardrail_inputs(&widgets), Err)
                    {
                        crate::prompt::alert(&e);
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
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::Cancel => {
                    flush_ui_to_state(&widgets, &mut state);
                    let unsaved: Vec<String> = state
                        .entries
                        .iter()
                        .filter(|e| e.is_dirty())
                        .map(|e| format!("'{}'", e.schema.name))
                        .collect();
                    if !unsaved.is_empty() {
                        let ask = format!("Discard the changes to {}?", unsaved.join(", "));
                        if !crate::prompt::confirm(&ask, "Keep editing", "Discard") {
                            continue;
                        }
                    }
                    chosen_slug = None;
                    win.hide();
                }
                Msg::UseSchema => {
                    let bad_id = state.role_id_problem(&widgets.slot_id_inp.value());
                    if let Err(e) = bad_id.map_or_else(|| validate_guardrail_inputs(&widgets), Err)
                    {
                        crate::prompt::alert(&e);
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
                                crate::prompt::alert(&e);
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
        let mut s = default_schema();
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
        s.workers[0].source = AgentSource::Fixed;
        s.workers[0].backend = String::new();
        assert!(validate_schema(&s).is_err());
        s.workers[0].backend = "codex".into();
        assert!(validate_schema(&s).is_ok());

        // Duplicate role IDs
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
            ..default_schema().workers[0].clone()
        };
        let mut snap = slot_to_form_snapshot(&slot, 0, 10, "claude");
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
        let mut schema = default_schema();
        assert!(!schema.siblings_chat && !schema.global_chat);
        let slot = schema.workers[0].clone();
        let mut snap = slot_to_form_snapshot(&slot, 0, 10, "claude");
        assert_eq!(snap.contacts, ContactScope::Family);
        assert_eq!(contacts_to_index(snap.contacts), 0);
        assert_eq!(contacts_from_index(-1), ContactScope::Family);

        snap.contacts = contacts_from_index(1);
        let mut out = slot.clone();
        apply_slot_form_snapshot(&mut out, &snap);
        assert_eq!(out.contacts, ContactScope::Everyone);
        assert_eq!(slot_to_form_snapshot(&out, 0, 10, "claude"), snap);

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
        let mut s = default_schema();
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
        let mut state = EditorState::from_discovered(loaded, "nonexistent", "claude");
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
        let mut state = EditorState::from_discovered(
            discover_schemas(cwd, &cfg_dir),
            DEFAULT_SCHEMA_SLUG,
            "claude",
        );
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
        let mut state = EditorState::from_discovered(discover_schemas("", &cfg_dir), "", "claude");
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
        let mut state = EditorState::from_discovered(discover_schemas("", &cfg_dir), "", "claude");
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
    fn default_schema_roundtrip_does_not_mutate_or_mark_dirty() {
        let root = temp_test_dir("no-false-dirty");
        let cfg_dir = root.join("cfg");
        let proj_dir = root.join("proj");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&proj_dir).unwrap();
        let cwd = proj_dir.to_str().unwrap();

        let mut state = EditorState::from_discovered(
            discover_schemas(cwd, &cfg_dir),
            DEFAULT_SCHEMA_SLUG,
            "claude",
        );
        assert!(!state.current_entry().unwrap().is_dirty());
        assert_eq!(state.current_entry().unwrap().schema.workers[0].backend, "");

        // Simulate load_slot_to_ui filling disabled backend_choice with the chat's connection
        let schema_limit = state.current_entry().unwrap().schema.session_limit;
        let snap = slot_to_form_snapshot(
            &state.current_entry().unwrap().schema.workers[0],
            0,
            schema_limit,
            "claude",
        );
        assert_eq!(snap.backend, "claude");
        assert_eq!(snap.model, "Default");
        assert_eq!(snap.source, AgentSource::SameConnection);

        // Simulate flush_slot_from_ui when switching schemas or clicking Use Schema with zero edits
        apply_slot_form_snapshot(state.current_slot_mut().unwrap(), &snap);
        assert_eq!(state.current_entry().unwrap().schema.workers[0].backend, "");
        assert_eq!(state.current_entry().unwrap().schema.workers[0].model, "");
        assert_eq!(state.current_entry().unwrap().schema.workers[0].effort, "");
        assert!(!state.current_entry().unwrap().is_dirty());

        // A fixed agent applies its connection, model and effort
        let mut custom_snap = snap;
        custom_snap.source = AgentSource::Fixed;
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
        let mut state = EditorState::from_discovered(loaded, "squad", "claude");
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
        let mut s = default_schema();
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

    #[test]
    fn switching_the_source_and_editing_the_list_keep_the_role_consistent() {
        let mut state = EditorState::from_discovered(Vec::new(), "", "claude");
        state.add_new_schema();
        state.set_source(AgentSource::Fixed, "claude");
        assert_eq!(state.current_slot_mut().unwrap().backend, "claude");
        state.current_slot_mut().unwrap().backend = "codex".into();
        state.current_slot_mut().unwrap().model = "gpt-x".into();

        // The list starts with what was there.
        state.set_source(AgentSource::Catalog, "claude");
        state.remove_choice(); // The last line stays.
        state.add_choice("claude");
        assert_eq!(state.selected_choice, 1);
        let slot = state.current_slot_mut().unwrap().clone();
        assert_eq!(slot.catalog[0].model, "gpt-x");
        let mut snap = slot_to_form_snapshot(&slot, 1, 10, "claude");
        snap.backend = "antigravity".into();
        let mut out = slot.clone();
        apply_slot_form_snapshot(&mut out, &snap);
        assert_eq!(out.catalog[0], slot.catalog[0]);
        assert_eq!(out.catalog[1].backend, "antigravity");
        *state.current_slot_mut().unwrap() = out;
        state.make_choice_default();
        let entry = state.current_entry().unwrap().clone();
        assert_eq!(entry.schema.workers[0].catalog[0].backend, "antigravity");
        state.selected_choice = 1;
        state.duplicate_current_schema();
        assert_eq!(state.selected_choice, 0);

        let saved = normalize_schema_for_save(&entry.schema);
        assert!(validate_schema(&saved).is_ok());
        assert_eq!(saved.workers[0].backend, "");
        assert_eq!(saved.workers[0].catalog.len(), 2);

        assert!(state.role_id_problem("worker").is_none());
        state.add_slot();
        assert!(state.role_id_problem("worker").is_some());
        assert!(state.role_id_problem("two words").is_some());
    }

    #[test]
    fn same_connection_means_the_one_of_the_chat() {
        let cfg = json!({"backend": "codex", "cached_models": {"antigravity": ["ag-pro"]}});
        let state = EditorState::from_discovered(Vec::new(), "", "antigravity");
        let snap = state.slot_snapshot().unwrap();
        assert_eq!(snap.source, AgentSource::SameConnection);
        assert_eq!(
            available_models_for_backend(&cfg, &snap.backend),
            ["ag-pro"]
        );
    }

    #[test]
    fn every_source_is_in_the_menu() {
        for source in [
            AgentSource::SameConnection,
            AgentSource::SameAgent,
            AgentSource::Fixed,
            AgentSource::Catalog,
            AgentSource::AnyConnection,
        ] {
            assert_eq!(source_from_index(source_to_index(source)), source);
        }
        assert_eq!(source_from_index(-1), AgentSource::SameConnection);
    }
}
