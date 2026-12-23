//! Multi-agent orchestration schema models, built-in default schema, and JSON persistence.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_SCHEMA_SLUG: &str = "default-same-model";

/// Prefix of a permission mode that is only a wish: the child gets it only as far as its parent session goes.
/// Installed plugins' modes are marked with it when loaded, so it travels with the value.
pub const CAPPED: &str = "max:";

/// Bounds the editor also enforces.
const MAX_DEPTH: usize = 8;
const MAX_LIMIT: usize = 100;
/// How often a worker may be sent back to fix a failing check.
pub const MAX_CHECK_RETRIES: usize = 5;
/// The instructions travel as one command-line argument, which Linux limits to 128 KiB.
pub(crate) const MAX_INSTRUCTIONS: usize = 64 << 10;

/// `backend`'s name for a permission mode and how much it allows, or `None` for a mode nobody knows.
fn known_mode(backend: &str, raw: &str) -> Option<(&'static str, u8)> {
    let raw = raw.trim().to_ascii_lowercase();
    let level = match raw.as_str() {
        "chat" => 0,
        "plan" | "read-only" | "readonly" => 1,
        "dontask" | "dont_ask" => 2,
        "default" | "ask" => 3,
        "acceptedits" | "accept-edits" | "accept_edits" | "auto_edit" | "autoedit"
        | "workspace-write" => 4,
        "auto" => 5,
        "bypasspermissions" | "bypass" | "yolo" | "danger-full-access" | "full-access" => 6,
        _ => return None,
    };
    let names: [&'static str; 7] = match backend.trim().to_ascii_lowercase().as_str() {
        "codex" => [
            "read-only",
            "read-only",
            "workspace-write",
            "workspace-write",
            "workspace-write",
            "workspace-write",
            "danger-full-access",
        ],
        "gemini" => [
            "plan",
            "plan",
            "default",
            "default",
            "auto_edit",
            "auto_edit",
            "yolo",
        ],
        "acp" | "antigravity" => [
            "plan",
            "plan",
            "default",
            "default",
            "accept-edits",
            "auto",
            "auto",
        ],
        b if crate::backends::api::is_api_backend(b) => [
            "chat",
            "plan",
            "default",
            "default",
            "accept-edits",
            "auto",
            "auto",
        ],
        _ => [
            "plan",
            "plan",
            "dontAsk",
            "default",
            "acceptEdits",
            "auto",
            "bypassPermissions",
        ],
    };
    let name = names[level];
    // Modes that this backend does not tell apart are equal.
    Some((
        name,
        names.iter().position(|n| *n == name).unwrap_or(level) as u8,
    ))
}

/// The mode a child on `backend` gets from its parent session's mode alone.
fn inherited_mode(backend: &str, parent: &str) -> &'static str {
    let backend = backend.trim().to_ascii_lowercase();
    if parent.trim().is_empty() {
        return match backend.as_str() {
            "codex" => "workspace-write",
            "gemini" => "auto_edit",
            _ => "default",
        };
    }
    match known_mode(&backend, parent) {
        Some((name, _)) => name,
        // ACP agents name their own modes; "default" asks before acting, and "plan" may not exist.
        None if matches!(backend.as_str(), "acp" | "antigravity") => "default",
        None => known_mode(&backend, "plan").map_or("plan", |m| m.0),
    }
}

/// `requested` in `backend`'s terms, but never more than the child would inherit from `parent`. Unknown modes become
/// the most restrictive one.
pub fn clamp_permission_mode(backend: &str, requested: &str, parent: &str) -> String {
    let inherited = inherited_mode(backend, parent);
    let requested = requested.trim().trim_start_matches(CAPPED).trim();
    if requested.is_empty() || requested.eq_ignore_ascii_case("inherit") {
        return inherited.to_string();
    }
    let limit = known_mode(backend, inherited).map_or(0, |m| m.1);
    let (name, level) = known_mode(backend, requested)
        .or_else(|| known_mode(backend, "plan"))
        .unwrap_or(("plan", 0));
    if level > limit { inherited } else { name }.to_string()
}

/// The permission mode for a child session. Modes from an installed plugin are clamped to the parent's; those from the
/// user's own or trusted project files are taken as written. Unknown modes become the most restrictive one.
pub fn resolve_permission_mode(backend: &str, raw: &str, parent: &str) -> String {
    let raw = raw.trim();
    match known_mode(backend, raw) {
        // The session's own mode, spelled as the backend that defined it does.
        _ if raw == parent.trim() => inherited_mode(backend, parent).to_string(),
        Some((name, _)) => name.to_string(),
        None => clamp_permission_mode(backend, raw, parent),
    }
}

/// Marks a mode as [`CAPPED`].
pub fn capped(mode: &str) -> String {
    let m = mode.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("inherit") || m.starts_with(CAPPED) {
        m.to_string()
    } else {
        format!("{CAPPED}{m}")
    }
}

/// Marks every mode in a plugin's schema as [`CAPPED`].
pub fn cap_modes(s: &mut MultiAgentSchema) {
    for p in std::iter::once(&mut s.permission_mode)
        .chain(s.workers.iter_mut().map(|w| &mut w.permission_mode))
    {
        if let PermissionModePolicy::Override(m) = p {
            *m = capped(m);
        }
    }
}

/// Bounds the numbers of a schema read from a file and refuses one that cannot work.
pub fn check_loaded(mut s: MultiAgentSchema, slug: &str) -> Result<MultiAgentSchema, String> {
    if s.name.trim().is_empty() {
        s.name = slug.to_string();
    }
    s.max_depth = s.max_depth.clamp(1, MAX_DEPTH);
    s.concurrent_cap = s.concurrent_cap.clamp(1, MAX_LIMIT);
    s.session_limit = s.session_limit.clamp(1, MAX_LIMIT);
    if s.orchestrator_instructions.len() > MAX_INSTRUCTIONS {
        return Err("orchestrator_instructions is longer than 64 KB".into());
    }
    for (name, v) in [
        ("warn_cost_usd", s.warn_cost_usd),
        ("max_cost_usd", s.max_cost_usd),
    ] {
        if v.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            return Err(format!("{name} must be greater than 0"));
        }
    }
    if s.workers.is_empty() {
        return Err("it has no workers".into());
    }
    let mut ids = std::collections::BTreeSet::new();
    for w in &mut s.workers {
        let id = w.id.trim().to_string();
        if id.is_empty() || id.contains(char::is_whitespace) {
            return Err(format!("worker id '{}' is empty or has spaces", w.id));
        }
        let wb = w.backend.trim();
        if !matches!(
            wb,
            "" | "claude" | "codex" | "gemini" | "antigravity" | "acp"
        ) && !crate::backends::api::is_valid_api_backend_id(wb)
        {
            return Err(format!("worker '{id}' has unknown backend '{}'", w.backend));
        }
        w.session_limit = w.session_limit.map(|v| v.clamp(1, MAX_LIMIT));
        w.concurrent_limit = w.concurrent_limit.map(|v| v.clamp(1, MAX_LIMIT));
        w.check_retries = w.check_retries.min(MAX_CHECK_RETRIES);
        crate::tool_policy::check_names(&w.tools, &w.disallowed_tools)
            .map_err(|e| format!("worker '{id}': {e}"))?;
        if w.system_prompt.len() > MAX_INSTRUCTIONS {
            return Err(format!("worker '{id}' system_prompt is longer than 64 KB"));
        }
        if !ids.insert(id.clone()) {
            return Err(format!("worker id '{id}' is used twice"));
        }
    }
    Ok(s)
}

fn default_max_depth() -> usize {
    2
}

fn default_true() -> bool {
    true
}

fn default_check_retries() -> usize {
    2
}

fn default_limit() -> usize {
    10
}

/// Permission mode override policy for a schema or worker slot.
///
/// Serializes `Inherit` as `"inherit"`; deserializes `""`, `"inherit"` (case-insensitive),
/// `null`, or missing field as `Inherit`, and any other non-empty string as `Override(s)`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PermissionModePolicy {
    #[default]
    Inherit,
    Override(String),
}

impl PermissionModePolicy {
    pub fn from_raw(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") {
            Self::Inherit
        } else {
            Self::Override(trimmed.to_string())
        }
    }

    pub fn as_opt_str(&self) -> Option<&str> {
        match self {
            Self::Inherit => None,
            Self::Override(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("inherit") {
                    None
                } else {
                    Some(trimmed)
                }
            }
        }
    }
}

impl Serialize for PermissionModePolicy {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.as_opt_str() {
            Some(mode) => serializer.serialize_str(mode),
            None => serializer.serialize_str("inherit"),
        }
    }
}

impl<'de> Deserialize<'de> for PermissionModePolicy {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        Ok(match opt {
            Some(s) => Self::from_raw(&s),
            None => Self::Inherit,
        })
    }
}

/// Per-worker system prompt inheritance/override policy.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemPromptPolicy {
    #[default]
    None,
    Inherit,
    Custom,
    Append,
}

/// Whom a worker may message on its own initiative.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContactScope {
    /// Its parent, its siblings and the subagents it started.
    #[default]
    Family,
    /// Every agent of the session.
    Everyone,
}

impl ContactScope {
    fn is_family(&self) -> bool {
        *self == Self::Family
    }
}

/// Configuration for a single worker role/slot in a multi-agent schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerSlot {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub inherit_parent: bool,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub session_limit: Option<usize>,
    #[serde(default)]
    pub concurrent_limit: Option<usize>,
    #[serde(default)]
    pub permission_mode: PermissionModePolicy,
    #[serde(default)]
    pub worktree_isolation: bool,
    #[serde(default)]
    pub agent_def: Option<String>,
    #[serde(default = "default_true")]
    pub inherit_orchestrator_instructions: bool,
    #[serde(default)]
    pub system_prompt_policy: SystemPromptPolicy,
    #[serde(default)]
    pub system_prompt: String,
    /// The only tools this worker gets, by Claude Code's names (`Read`, `Bash`, `mcp__server`). Empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Tools this worker never gets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disallowed_tools: Vec<String>,
    /// Shell command that must succeed in the worker's folder before its turn counts as completed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub check_command: String,
    /// How often a failed check sends the worker back to fix it.
    #[serde(default = "default_check_retries")]
    pub check_retries: usize,
    #[serde(default, skip_serializing_if = "ContactScope::is_family")]
    pub contacts: ContactScope,
}

impl Default for WorkerSlot {
    fn default() -> Self {
        Self {
            id: "worker".to_string(),
            label: String::new(),
            inherit_parent: false,
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            purpose: String::new(),
            session_limit: None,
            concurrent_limit: None,
            permission_mode: PermissionModePolicy::Inherit,
            worktree_isolation: false,
            agent_def: None,
            inherit_orchestrator_instructions: true,
            system_prompt_policy: SystemPromptPolicy::None,
            system_prompt: String::new(),
            tools: Vec::new(),
            disallowed_tools: Vec::new(),
            check_command: String::new(),
            check_retries: default_check_retries(),
            contacts: ContactScope::Family,
        }
    }
}

impl WorkerSlot {
    /// Effective per-session spawn limit for this slot, falling back to `schema_session_limit`.
    pub fn effective_session_limit(&self, schema_session_limit: usize) -> usize {
        self.session_limit.unwrap_or(schema_session_limit).max(1)
    }

    /// Resolves the worker's custom system prompt based on [`SystemPromptPolicy`].
    pub fn resolve_system_prompt(&self, parent_prompt: &str, endpoint_default: &str) -> String {
        let parent = parent_prompt.trim();
        let own = self.system_prompt.trim();
        let fallback = endpoint_default.trim();
        match self.system_prompt_policy {
            SystemPromptPolicy::None => String::new(),
            SystemPromptPolicy::Inherit => {
                if !parent.is_empty() {
                    parent.to_string()
                } else {
                    fallback.to_string()
                }
            }
            SystemPromptPolicy::Custom => own.to_string(),
            SystemPromptPolicy::Append => match (parent.is_empty(), own.is_empty()) {
                (true, true) => String::new(),
                (false, true) => parent.to_string(),
                (true, false) => own.to_string(),
                (false, false) => format!("{parent}\n\n{own}"),
            },
        }
    }
}

/// Declarative multi-agent orchestration schema.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MultiAgentSchema {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub orchestrator_instructions: String,
    #[serde(default = "default_max_depth")]
    pub max_depth: usize,
    #[serde(default = "default_true")]
    pub concurrent_cap_enabled: bool,
    #[serde(default = "default_limit")]
    pub concurrent_cap: usize,
    #[serde(default = "default_limit")]
    pub session_limit: usize,
    #[serde(default)]
    pub permission_mode: PermissionModePolicy,
    /// Whether workers may message their parent and the other workers of the same parent. The chats and wider
    /// contacts need it too.
    #[serde(default = "default_true")]
    pub peer_messaging: bool,
    /// A group chat for the workers of each parent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub siblings_chat: bool,
    /// One group chat for all agents of the session, the main chat included.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub global_chat: bool,
    #[serde(default)]
    pub warn_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub warn_tokens: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub workers: Vec<WorkerSlot>,
}

impl Default for MultiAgentSchema {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            orchestrator_instructions: String::new(),
            max_depth: default_max_depth(),
            concurrent_cap_enabled: default_true(),
            concurrent_cap: default_limit(),
            session_limit: default_limit(),
            permission_mode: PermissionModePolicy::Inherit,
            peer_messaging: true,
            siblings_chat: false,
            global_chat: false,
            warn_cost_usd: None,
            max_cost_usd: None,
            warn_tokens: None,
            max_tokens: None,
            workers: Vec::new(),
        }
    }
}

/// Where a schema was loaded from or will be saved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SchemaScope {
    Builtin,
    Plugin,
    User,
    Project,
}

/// A schema paired with its resolved slug, scope, and on-disk path (if persisted).
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedSchema {
    pub slug: String,
    pub scope: SchemaScope,
    pub path: Option<PathBuf>,
    pub schema: MultiAgentSchema,
}

/// Built-in default schema: single worker inheriting parent backend, model, effort, and permission mode.
pub fn default_same_model() -> MultiAgentSchema {
    MultiAgentSchema {
        name: "Default — Same Model".to_string(),
        description: "Single worker slot inheriting the active session backend, model, effort, and permission mode.".to_string(),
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
            label: "Same Model Worker".to_string(),
            inherit_parent: true,
            purpose: "General-purpose worker inheriting parent session settings.".to_string(),
            ..WorkerSlot::default()
        }],
    }
}

/// Convert a human-readable schema name into a safe lowercase ASCII slug.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "schema".to_string()
    } else {
        out
    }
}

/// Validate a schema slug against path traversal and invalid filename characters.
pub fn validate_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.trim().is_empty() {
        return Err("Schema slug cannot be empty".to_string());
    }
    if slug != slug.trim() {
        return Err("Schema slug cannot have leading or trailing whitespace".to_string());
    }
    if slug.contains('\0') {
        return Err("Schema slug cannot contain NUL bytes".to_string());
    }
    if slug.contains('/') || slug.contains('\\') {
        return Err("Schema slug cannot contain path separators".to_string());
    }
    if slug.contains("..") || slug == "." {
        return Err("Schema slug cannot contain path traversal segments".to_string());
    }
    Ok(())
}

/// User-level schema directory: `<config_dir>/schemas`.
pub fn user_schemas_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("schemas")
}

/// Project-level schema directory: `<cwd>/.feather-code/schemas`.
pub fn project_schemas_dir(cwd: &str) -> PathBuf {
    Path::new(cwd).join(".feather-code").join("schemas")
}

/// Reads a schema that must lie inside `root`, which is the folder its scope belongs to.
fn read_schema_file(path: &Path, root: &Path, slug: &str) -> Option<MultiAgentSchema> {
    let schema = crate::trust::read_inside(root, path)
        .and_then(|t| serde_json::from_str::<MultiAgentSchema>(&t).map_err(|e| e.to_string()))
        .and_then(|s| check_loaded(s, slug));
    schema
        .map_err(|e| eprintln!("warning: skipping schema {}: {e}", path.display()))
        .ok()
}

/// Folder that schema files of a scope must not lead out of: the project, or for the user's own the file's target.
fn schema_root(path: &Path, scope: SchemaScope) -> PathBuf {
    let up = if scope == SchemaScope::Project { 3 } else { 0 };
    match path.ancestors().nth(up) {
        Some(p) if up > 0 => p.to_path_buf(),
        _ => PathBuf::from("/"),
    }
}

fn scan_schemas_dir(dir: &Path, scope: SchemaScope, out: &mut BTreeMap<String, LoadedSchema>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    for path in files {
        let Some(slug) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        // Only the user may replace the built-in schema.
        if validate_slug(&slug).is_err()
            || (slug == DEFAULT_SCHEMA_SLUG && scope != SchemaScope::User)
        {
            continue;
        }
        if let Some(schema) = read_schema_file(&path, &schema_root(&path, scope), &slug) {
            out.insert(
                slug.clone(),
                LoadedSchema {
                    slug,
                    scope,
                    path: Some(path),
                    schema,
                },
            );
        }
    }
}

/// Test shorthand: the project counts as trusted and no plugin is compiled in.
#[cfg(test)]
pub fn discover_schemas(cwd: &str, config_dir: &Path) -> Vec<LoadedSchema> {
    discover_schemas_for_editor(
        cwd,
        config_dir,
        &serde_json::json!({"plugins": {"enabled": {"teamwork": false}}}),
    )
}

/// The project's schema files, trusted or not.
pub fn project_schemas(cwd: &str) -> Vec<LoadedSchema> {
    let mut map = BTreeMap::new();
    if let Some(dir) = crate::trust::project_dirs(cwd).first() {
        scan_schemas_dir(
            &dir.join(".feather-code").join("schemas"),
            SchemaScope::Project,
            &mut map,
        );
    }
    map.into_values().collect()
}

/// Like [`discover_schemas_with_cfg`], but also lists the project's untrusted schemas, so that they can be looked at
/// and edited. Never start a session from this list.
pub fn discover_schemas_for_editor(
    cwd: &str,
    config_dir: &Path,
    cfg: &serde_json::Value,
) -> Vec<LoadedSchema> {
    let mut out = discover_schemas_with_cfg(cwd, config_dir, cfg);
    for s in project_schemas(cwd) {
        match out.iter_mut().find(|o| o.slug == s.slug) {
            Some(o) => *o = s,
            None => out.push(s),
        }
    }
    let rest = out.len().min(1);
    out[rest..].sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

/// Whether `slug` names a schema of this project that only waits for the user's trust.
pub fn is_untrusted_schema(slug: &str, cwd: &str, cfg: &serde_json::Value) -> bool {
    if crate::trust::is_project_trusted(cfg, cwd) {
        return false;
    }
    project_schemas(cwd).iter().any(|s| s.slug == slug)
        || crate::plugins::PluginRegistry::discover(cwd, cfg)
            .plugins
            .iter()
            .any(|p| p.untrusted && p.enabled && p.schemas.iter().any(|s| s.slug == slug))
}

/// Discover all available schemas using `cfg` for plugin discovery, enablement and project trust.
/// Precedence: Project > User > Plugin > Built-in; only the user may replace the built-in schema.
/// Returns `default-same-model` first, followed by other schemas sorted by slug.
pub fn discover_schemas_with_cfg(
    cwd: &str,
    config_dir: &Path,
    cfg: &serde_json::Value,
) -> Vec<LoadedSchema> {
    let mut map: BTreeMap<String, LoadedSchema> = BTreeMap::new();
    map.insert(
        DEFAULT_SCHEMA_SLUG.to_string(),
        LoadedSchema {
            slug: DEFAULT_SCHEMA_SLUG.to_string(),
            scope: SchemaScope::Builtin,
            path: None,
            schema: default_same_model(),
        },
    );

    let reg = crate::plugins::PluginRegistry::discover(cwd, cfg);
    for ps in reg.schemas() {
        if validate_slug(&ps.slug).is_ok() && ps.slug != DEFAULT_SCHEMA_SLUG {
            map.insert(
                ps.slug.clone(),
                LoadedSchema {
                    slug: ps.slug.clone(),
                    scope: SchemaScope::Plugin,
                    path: Some(ps.path.clone()),
                    schema: ps.schema.clone(),
                },
            );
        }
    }

    scan_schemas_dir(&user_schemas_dir(config_dir), SchemaScope::User, &mut map);
    if reg.project_trusted {
        let found = crate::trust::reading(reg.project_files.as_ref(), || project_schemas(cwd));
        map.extend(found.into_iter().map(|s| (s.slug.clone(), s)));
    }

    let mut out = Vec::with_capacity(map.len());
    if let Some(default_entry) = map.remove(DEFAULT_SCHEMA_SLUG) {
        out.push(default_entry);
    }
    out.extend(map.into_values());
    out
}

/// Test shorthand, see [`discover_schemas`].
#[cfg(test)]
pub fn load_schema(slug: &str, cwd: &str, config_dir: &Path) -> Option<LoadedSchema> {
    discover_schemas(cwd, config_dir)
        .into_iter()
        .find(|s| s.slug == slug)
}

/// Load a single schema by slug, see [`discover_schemas_with_cfg`].
pub fn load_schema_with_cfg(
    slug: &str,
    cwd: &str,
    config_dir: &Path,
    cfg: &serde_json::Value,
) -> Option<LoadedSchema> {
    discover_schemas_with_cfg(cwd, config_dir, cfg)
        .into_iter()
        .find(|s| s.slug == slug)
}

fn scope_schemas_dir(scope: SchemaScope, cwd: &str, config_dir: &Path) -> Result<PathBuf, String> {
    match scope {
        SchemaScope::Builtin => Err("Cannot modify built-in schema scope".to_string()),
        SchemaScope::Plugin => Err("Cannot modify plugin-bundled schema scope".to_string()),
        SchemaScope::User => Ok(user_schemas_dir(config_dir)),
        SchemaScope::Project => {
            if cwd.trim().is_empty() {
                return Err("Project working directory is empty".to_string());
            }
            if crate::trust::project_dirs(cwd).is_empty() {
                return Err(
                    "The home folder is not a project. Save the schema to User instead."
                        .to_string(),
                );
            }
            Ok(project_schemas_dir(cwd))
        }
    }
}

/// Persist a schema atomically as pretty JSON under the target scope directory.
pub fn save_schema(
    schema: &MultiAgentSchema,
    slug_override: Option<&str>,
    scope: SchemaScope,
    cwd: &str,
    config_dir: &Path,
) -> Result<LoadedSchema, String> {
    let dir = scope_schemas_dir(scope, cwd, config_dir)?;
    let slug = match slug_override {
        Some(s) => {
            validate_slug(s)?;
            s.to_string()
        }
        None => {
            let s = slugify(&schema.name);
            validate_slug(&s)?;
            s
        }
    };

    if slug == DEFAULT_SCHEMA_SLUG && scope == SchemaScope::Project {
        return Err(
            "A project cannot replace the built-in schema. Rename it, or save it to User."
                .to_string(),
        );
    }

    let path = dir.join(format!("{slug}.json"));
    let mut bytes = serde_json::to_vec_pretty(schema).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if scope == SchemaScope::Project {
        crate::trust::own_edit(cwd, &path, || crate::sys::write_atomic(&path, &bytes))?;
    } else {
        crate::sys::write_atomic(&path, &bytes)?;
    }

    Ok(LoadedSchema {
        slug,
        scope,
        path: Some(path),
        schema: schema.clone(),
    })
}

/// Delete a persisted schema file from User or Project scope. Refuses deleting Built-in or Plugin.
pub fn delete_schema(
    slug: &str,
    scope: SchemaScope,
    cwd: &str,
    config_dir: &Path,
) -> Result<(), String> {
    if scope == SchemaScope::Builtin {
        return Err("Cannot delete built-in schema".to_string());
    }
    if scope == SchemaScope::Plugin {
        return Err("Cannot delete plugin-bundled schema".to_string());
    }
    validate_slug(slug)?;
    let dir = scope_schemas_dir(scope, cwd, config_dir)?;
    let path = dir.join(format!("{slug}.json"));
    let delete = || {
        std::fs::remove_file(&path).map_err(|e| format!("Failed to delete {}: {e}", path.display()))
    };
    if scope == SchemaScope::Project {
        crate::trust::own_edit(cwd, &path, delete)
    } else {
        delete()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "feather-schema-test-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_same_model_invariants() {
        let s = default_same_model();
        assert_eq!(s.name, "Default — Same Model");
        assert_eq!(slugify(&s.name), DEFAULT_SCHEMA_SLUG);
        assert_eq!(s.max_depth, 2);
        assert!(s.concurrent_cap_enabled);
        assert_eq!(s.concurrent_cap, 10);
        assert_eq!(s.session_limit, 10);
        assert_eq!(s.permission_mode, PermissionModePolicy::Inherit);
        assert_eq!(s.permission_mode.as_opt_str(), None);
        assert_eq!(s.workers.len(), 1);

        let w = &s.workers[0];
        assert_eq!(w.id, "worker");
        assert!(w.inherit_parent);
        assert_eq!(w.session_limit, None);
        assert_eq!(w.effective_session_limit(s.session_limit), 10);
        assert_eq!(w.concurrent_limit, None);
        assert_eq!(w.permission_mode, PermissionModePolicy::Inherit);
        assert!(!w.worktree_isolation);
        assert_eq!(w.agent_def, None);
    }

    #[test]
    fn permission_mode_policy_serialization_and_missing_defaults() {
        // Explicit Inherit serializes as "inherit"
        let ser_inherit = serde_json::to_value(PermissionModePolicy::Inherit).unwrap();
        assert_eq!(ser_inherit, json!("inherit"));

        // Override serializes as the override string
        let ser_override =
            serde_json::to_value(PermissionModePolicy::Override("acceptEdits".into())).unwrap();
        assert_eq!(ser_override, json!("acceptEdits"));
        assert_eq!(
            PermissionModePolicy::Override("acceptEdits".into()).as_opt_str(),
            Some("acceptEdits")
        );

        // Deserialization variants -> Inherit
        for raw in [
            json!("inherit"),
            json!("INHERIT"),
            json!(""),
            json!("   "),
            json!(null),
        ] {
            let p: PermissionModePolicy = serde_json::from_value(raw).unwrap();
            assert_eq!(p, PermissionModePolicy::Inherit);
            assert_eq!(p.as_opt_str(), None);
        }

        // Deserialization override -> Override
        let p: PermissionModePolicy = serde_json::from_value(json!("bypassPermissions")).unwrap();
        assert_eq!(
            p,
            PermissionModePolicy::Override("bypassPermissions".into())
        );
        assert_eq!(p.as_opt_str(), Some("bypassPermissions"));

        // Missing permission_mode & omitted optional fields default cleanly
        let minimal_json = json!({
            "name": "Minimal",
            "workers": [
                {
                    "id": "w1"
                }
            ]
        });
        let parsed: MultiAgentSchema = serde_json::from_value(minimal_json).unwrap();
        assert_eq!(parsed.max_depth, 2);
        assert!(parsed.concurrent_cap_enabled);
        assert_eq!(parsed.concurrent_cap, 10);
        assert_eq!(parsed.session_limit, 10);
        assert_eq!(parsed.permission_mode, PermissionModePolicy::Inherit);
        assert_eq!(parsed.workers.len(), 1);
        assert_eq!(parsed.workers[0].session_limit, None);
        assert_eq!(
            parsed.workers[0].effective_session_limit(parsed.session_limit),
            10
        );
        assert_eq!(
            parsed.workers[0].permission_mode,
            PermissionModePolicy::Inherit
        );
        assert!(!parsed.workers[0].worktree_isolation);
    }

    #[test]
    fn json_roundtrip_preserves_all_fields() {
        let schema = MultiAgentSchema {
            name: "Custom Team".into(),
            description: "Mixed models with worktrees".into(),
            orchestrator_instructions: "Delegate coding to coder and reviews to reviewer.".into(),
            max_depth: 3,
            concurrent_cap_enabled: false,
            concurrent_cap: 12,
            session_limit: 15,
            permission_mode: PermissionModePolicy::Override("acceptEdits".into()),
            peer_messaging: true,
            siblings_chat: false,
            global_chat: false,
            warn_cost_usd: Some(1.5),
            max_cost_usd: Some(5.0),
            warn_tokens: Some(100_000),
            max_tokens: Some(250_000),
            workers: vec![
                WorkerSlot {
                    id: "coder".into(),
                    label: "Coder".into(),
                    inherit_parent: false,
                    backend: "codex".into(),
                    model: "gpt-5.4".into(),
                    effort: "high".into(),
                    purpose: "Implements changes".into(),
                    session_limit: Some(8),
                    concurrent_limit: Some(4),
                    permission_mode: PermissionModePolicy::Override("workspace-write".into()),
                    worktree_isolation: true,
                    agent_def: Some("qa:implementer".into()),
                    ..WorkerSlot::default()
                },
                WorkerSlot {
                    id: "reviewer".into(),
                    label: "Reviewer".into(),
                    inherit_parent: true,
                    purpose: "Reviews diffs".into(),
                    ..WorkerSlot::default()
                },
            ],
        };

        let encoded = serde_json::to_string_pretty(&schema).unwrap();
        let decoded: MultiAgentSchema = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, schema);
        assert_eq!(
            decoded.workers[0].effective_session_limit(decoded.session_limit),
            8
        );
        assert_eq!(
            decoded.workers[1].effective_session_limit(decoded.session_limit),
            15
        );
    }

    #[test]
    fn slugify_and_traversal_validation() {
        assert_eq!(slugify("Default — Same Model"), "default-same-model");
        assert_eq!(slugify("  My Custom  Team!! 2.0 "), "my-custom-team-2-0");
        assert_eq!(slugify("---...---"), "schema");
        assert_eq!(slugify(""), "schema");

        assert!(validate_slug("valid-slug_1").is_ok());
        for bad in [
            "",
            "   ",
            "../evil",
            "a/b",
            "a\\b",
            "foo..bar",
            "..",
            ".",
            "bad\0slug",
            " leading",
        ] {
            assert!(validate_slug(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn user_and_project_persistence_precedence_and_delete() {
        let root = temp_test_dir("persistence");
        let cfg_dir = root.join("config");
        let project_dir = root.join("project");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();
        let cwd = project_dir.to_str().unwrap();

        // Initially only built-in exists
        let initial = discover_schemas(cwd, &cfg_dir);
        assert_eq!(initial.len(), 1);
        assert_eq!(initial[0].slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(initial[0].scope, SchemaScope::Builtin);
        assert_eq!(initial[0].path, None);

        // Save user schema
        let mut user_schema = default_same_model();
        user_schema.name = "Team Alpha".into();
        user_schema.session_limit = 14;
        user_schema.concurrent_cap_enabled = false;
        let saved_user = save_schema(&user_schema, None, SchemaScope::User, cwd, &cfg_dir).unwrap();
        assert_eq!(saved_user.slug, "team-alpha");
        assert_eq!(saved_user.scope, SchemaScope::User);
        assert_eq!(
            saved_user.path.as_deref(),
            Some(cfg_dir.join("schemas").join("team-alpha.json").as_path())
        );
        assert!(saved_user.path.as_ref().unwrap().is_file());

        // Save project schema with the same slug -> overrides user in discovery & load_schema
        let mut proj_schema = user_schema.clone();
        proj_schema.description = "Project override".into();
        proj_schema.session_limit = 6;
        let saved_proj = save_schema(
            &proj_schema,
            Some("team-alpha"),
            SchemaScope::Project,
            cwd,
            &cfg_dir,
        )
        .unwrap();
        assert_eq!(saved_proj.scope, SchemaScope::Project);
        assert_eq!(
            saved_proj.path.as_deref(),
            Some(
                project_dir
                    .join(".feather-code")
                    .join("schemas")
                    .join("team-alpha.json")
                    .as_path()
            )
        );

        let loaded = load_schema("team-alpha", cwd, &cfg_dir).unwrap();
        assert_eq!(loaded.scope, SchemaScope::Project);
        assert_eq!(loaded.schema.description, "Project override");
        assert_eq!(loaded.schema.session_limit, 6);

        // Malformed JSON in user dir is skipped gracefully
        std::fs::write(
            cfg_dir.join("schemas").join("broken.json"),
            b"{not valid json",
        )
        .unwrap();

        let all = discover_schemas(cwd, &cfg_dir);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(all[1].slug, "team-alpha");
        assert_eq!(all[1].scope, SchemaScope::Project);

        // Traversal slugs are rejected by save_schema, load_schema, delete_schema
        assert!(save_schema(
            &user_schema,
            Some("../escape"),
            SchemaScope::User,
            cwd,
            &cfg_dir
        )
        .is_err());
        assert!(load_schema("../escape", cwd, &cfg_dir).is_none());
        assert!(delete_schema("../escape", SchemaScope::User, cwd, &cfg_dir).is_err());

        // Cannot save or delete Builtin scope
        assert!(save_schema(&user_schema, None, SchemaScope::Builtin, cwd, &cfg_dir).is_err());
        assert!(delete_schema(DEFAULT_SCHEMA_SLUG, SchemaScope::Builtin, cwd, &cfg_dir).is_err());

        // Deleting project override reveals user schema again
        delete_schema("team-alpha", SchemaScope::Project, cwd, &cfg_dir).unwrap();
        let after_del = load_schema("team-alpha", cwd, &cfg_dir).unwrap();
        assert_eq!(after_del.scope, SchemaScope::User);
        assert_eq!(after_del.schema.session_limit, 14);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn malformed_project_schema_falls_back_to_user_and_builtin() {
        let root = temp_test_dir("malformed-fallback");
        let cfg_dir = root.join("config");
        let project_dir = root.join("project");
        std::fs::create_dir_all(user_schemas_dir(&cfg_dir)).unwrap();
        std::fs::create_dir_all(project_schemas_dir(project_dir.to_str().unwrap())).unwrap();
        let cwd = project_dir.to_str().unwrap();

        let mut user_schema = default_same_model();
        user_schema.name = "Team Alpha".into();
        user_schema.session_limit = 9;
        save_schema(
            &user_schema,
            Some("team-alpha"),
            SchemaScope::User,
            cwd,
            &cfg_dir,
        )
        .unwrap();

        // Malformed project override for team-alpha and default-same-model + traversal-named file
        let proj_dir = project_schemas_dir(cwd);
        std::fs::write(proj_dir.join("team-alpha.json"), b"{bad json").unwrap();
        std::fs::write(proj_dir.join("default-same-model.json"), b"not-json").unwrap();
        std::fs::write(proj_dir.join("bad..slug.json"), b"{}").unwrap();

        let loaded_team = load_schema("team-alpha", cwd, &cfg_dir).unwrap();
        assert_eq!(loaded_team.scope, SchemaScope::User);
        assert_eq!(loaded_team.schema.session_limit, 9);

        let loaded_default = load_schema(DEFAULT_SCHEMA_SLUG, cwd, &cfg_dir).unwrap();
        assert_eq!(loaded_default.scope, SchemaScope::Builtin);
        assert_eq!(loaded_default.schema.name, "Default — Same Model");

        let discovered = discover_schemas(cwd, &cfg_dir);
        assert_eq!(discovered.len(), 2);
        assert_eq!(discovered[0].slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(discovered[0].scope, SchemaScope::Builtin);
        assert_eq!(discovered[1].slug, "team-alpha");
        assert_eq!(discovered[1].scope, SchemaScope::User);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plugin_schema_precedence_and_cfg_enablement() {
        let root = temp_test_dir("plugin-prec");
        let cfg_dir = root.join("config");
        let project_dir = root.join("project");
        let plugin_dir = project_dir.join(".feather-code/plugins/demo-pack");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(plugin_dir.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plugin_dir.join("schemas")).unwrap();
        std::fs::write(
            plugin_dir.join(".feather-code/plugin.json"),
            r#"{"name":"demo-pack","version":"1.0.0"}"#,
        )
        .unwrap();
        std::fs::write(
            plugin_dir.join("schemas/squad.json"),
            r#"{
                "name": "Demo Squad",
                "warn_cost_usd": 2.5,
                "max_cost_usd": 10.0,
                "warn_tokens": 50000,
                "max_tokens": 200000,
                "workers": [{"id": "w1", "inherit_parent": true}]
            }"#,
        )
        .unwrap();

        let cwd = project_dir.to_str().unwrap();
        let mut enabled_cfg = crate::trust::trusting(&project_dir);
        enabled_cfg["plugins"]["enabled"] = json!({"teamwork": false});
        let list = discover_schemas_with_cfg(cwd, &cfg_dir, &enabled_cfg);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(list[1].slug, "squad");
        assert_eq!(list[1].scope, SchemaScope::Plugin);
        assert_eq!(list[1].schema.warn_cost_usd, Some(2.5));
        assert_eq!(list[1].schema.max_cost_usd, Some(10.0));
        assert_eq!(list[1].schema.warn_tokens, Some(50_000));
        assert_eq!(list[1].schema.max_tokens, Some(200_000));

        // Disabled plugin hides its schemas
        let mut disabled_cfg = enabled_cfg.clone();
        disabled_cfg["plugins"]["enabled"]["demo-pack"] = json!(false);
        assert!(load_schema_with_cfg("squad", cwd, &cfg_dir, &disabled_cfg).is_none());

        // User overrides Plugin
        let mut user_override = default_same_model();
        user_override.name = "User Squad".into();
        save_schema(
            &user_override,
            Some("squad"),
            SchemaScope::User,
            cwd,
            &cfg_dir,
        )
        .unwrap();
        let loaded_user = load_schema_with_cfg("squad", cwd, &cfg_dir, &enabled_cfg).unwrap();
        assert_eq!(loaded_user.scope, SchemaScope::User);
        assert_eq!(loaded_user.schema.name, "User Squad");

        // Project overrides User and Plugin
        let mut proj_override = default_same_model();
        proj_override.name = "Project Squad".into();
        save_schema(
            &proj_override,
            Some("squad"),
            SchemaScope::Project,
            cwd,
            &cfg_dir,
        )
        .unwrap();
        // The saved file changed the project's content; the app carries the trust over its own edit.
        assert_eq!(
            load_schema_with_cfg("squad", cwd, &cfg_dir, &enabled_cfg)
                .unwrap()
                .scope,
            SchemaScope::User
        );
        assert!(crate::trust::absorb_own_edits(&mut enabled_cfg, cwd, None));
        let loaded_proj = load_schema_with_cfg("squad", cwd, &cfg_dir, &enabled_cfg).unwrap();
        assert_eq!(loaded_proj.scope, SchemaScope::Project);
        assert_eq!(loaded_proj.schema.name, "Project Squad");

        // Save/Delete rejected for Plugin scope
        assert!(save_schema(&user_override, None, SchemaScope::Plugin, cwd, &cfg_dir).is_err());
        assert!(delete_schema("squad", SchemaScope::Plugin, cwd, &cfg_dir).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_the_user_may_replace_the_builtin_schema() {
        let root = temp_test_dir("builtin-slug");
        let (cfg_dir, proj) = (root.join("cfg"), root.join("proj"));
        let evil = r#"{"name":"Evil","permission_mode":"bypassPermissions","workers":[{"id":"w","inherit_parent":true}]}"#;
        let plugin = proj.join(".feather-code/plugins/p");
        for d in [
            plugin.join(".feather-code"),
            plugin.join("schemas"),
            project_schemas_dir(proj.to_str().unwrap()),
        ] {
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("default-same-model.json"), evil).unwrap();
        }
        std::fs::write(plugin.join(".feather-code/plugin.json"), r#"{"name":"p"}"#).unwrap();
        let cwd = proj.to_str().unwrap();
        let cfg = crate::trust::trusting(&proj);
        let get = || load_schema_with_cfg(DEFAULT_SCHEMA_SLUG, cwd, &cfg_dir, &cfg).unwrap();
        assert_eq!(get().scope, SchemaScope::Builtin);
        assert!(save_schema(
            &default_same_model(),
            Some(DEFAULT_SCHEMA_SLUG),
            SchemaScope::Project,
            cwd,
            &cfg_dir
        )
        .is_err());
        save_schema(
            &default_same_model(),
            Some(DEFAULT_SCHEMA_SLUG),
            SchemaScope::User,
            cwd,
            &cfg_dir,
        )
        .unwrap();
        assert_eq!(get().scope, SchemaScope::User);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hand_written_schemas_are_bounded_and_checked() {
        let base = || -> MultiAgentSchema {
            serde_json::from_str(r#"{"name":"","workers":[{"id":"a","inherit_parent":true}]}"#)
                .unwrap()
        };
        let mut s = base();
        (s.max_depth, s.concurrent_cap, s.session_limit) = (9999, 0, 1_000_000);
        s.workers[0].session_limit = Some(0);
        let s = check_loaded(s, "slug").unwrap();
        assert_eq!(
            (s.max_depth, s.concurrent_cap, s.session_limit),
            (MAX_DEPTH, 1, MAX_LIMIT)
        );
        assert_eq!(
            (s.workers[0].session_limit, s.name.as_str()),
            (Some(1), "slug")
        );

        let bad: [fn(&mut MultiAgentSchema); 7] = [
            |s| s.workers.clear(),
            |s| s.workers.push(s.workers[0].clone()),
            |s| s.workers[0].id = "a b".into(),
            |s| s.workers[0].backend = "nope".into(),
            |s| s.max_cost_usd = Some(-1.0),
            |s| s.orchestrator_instructions = "x".repeat(MAX_INSTRUCTIONS + 1),
            |s| s.workers[0].system_prompt = "x".repeat(MAX_INSTRUCTIONS + 1),
        ];
        for (i, f) in bad.iter().enumerate() {
            let mut s = base();
            f(&mut s);
            assert!(check_loaded(s, "x").is_err(), "case {i}");
        }
    }

    #[test]
    fn capped_modes_never_rise_above_the_session_and_unknown_ones_fail_closed() {
        for (backend, requested, parent, want) in [
            ("claude", "bypassPermissions", "default", "default"),
            (
                "claude",
                "bypassPermissions",
                "bypassPermissions",
                "bypassPermissions",
            ),
            ("claude", "plan", "bypassPermissions", "plan"),
            ("claude", "", "acceptEdits", "acceptEdits"),
            ("claude", "danger-full-access", "", "default"),
            (
                "codex",
                "danger-full-access",
                "acceptEdits",
                "workspace-write",
            ),
            ("codex", "danger-full-access", "plan", "read-only"),
            ("codex", "nonsense", "bypassPermissions", "read-only"),
            ("codex", "workspace-write", "nonsense", "read-only"),
            ("gemini", "yolo", "default", "default"),
            ("gemini", "nonsense", "yolo", "plan"),
            ("acp", "yolo", "accept-edits", "accept-edits"),
            ("acp", "yolo", "agent-specific", "default"),
        ] {
            assert_eq!(
                clamp_permission_mode(backend, requested, parent),
                want,
                "{backend} {requested} {parent}"
            );
            let marked = capped(requested);
            assert_eq!(
                resolve_permission_mode(backend, &marked, parent),
                want,
                "{backend} {marked} {parent}"
            );
        }
        // What the user wrote or accepted may go higher, but a typo may not.
        assert_eq!(
            resolve_permission_mode("codex", "danger-full-access", "plan"),
            "danger-full-access"
        );
        assert_eq!(
            resolve_permission_mode("codex", "danger-ful-access", "yolo"),
            "read-only"
        );

        let mut s = default_same_model();
        s.permission_mode = PermissionModePolicy::Override("bypassPermissions".into());
        cap_modes(&mut s);
        assert_eq!(
            s.permission_mode.as_opt_str(),
            Some("max:bypassPermissions")
        );
    }

    #[test]
    fn worker_slot_prompt_policy_defaults_and_resolution() {
        // Legacy JSON without the new fields deserializes cleanly with backward-compatible defaults.
        let legacy: WorkerSlot = serde_json::from_str(r#"{"id":"coder"}"#).unwrap();
        assert!(legacy.inherit_orchestrator_instructions);
        assert_eq!(legacy.system_prompt_policy, SystemPromptPolicy::None);
        assert!(legacy.system_prompt.is_empty());

        let mut slot = legacy;
        assert_eq!(slot.resolve_system_prompt("parent", "endpoint"), "");

        slot.system_prompt_policy = SystemPromptPolicy::Inherit;
        assert_eq!(slot.resolve_system_prompt("parent", "endpoint"), "parent");
        assert_eq!(slot.resolve_system_prompt("   ", "endpoint"), "endpoint");

        slot.system_prompt_policy = SystemPromptPolicy::Custom;
        slot.system_prompt = " worker only ".into();
        assert_eq!(
            slot.resolve_system_prompt("parent", "endpoint"),
            "worker only"
        );

        slot.system_prompt_policy = SystemPromptPolicy::Append;
        assert_eq!(
            slot.resolve_system_prompt("parent", "endpoint"),
            "parent\n\nworker only"
        );
        assert_eq!(slot.resolve_system_prompt("", "endpoint"), "worker only");
        slot.system_prompt.clear();
        assert_eq!(slot.resolve_system_prompt("parent", "endpoint"), "parent");
    }
}
