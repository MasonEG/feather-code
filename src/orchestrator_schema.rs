//! Multi-agent orchestration schema models, built-in default schema, and JSON persistence.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_SCHEMA_SLUG: &str = "default-same-model";

fn default_max_depth() -> usize {
    2
}

fn default_true() -> bool {
    true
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
        }
    }
}

impl WorkerSlot {
    /// Effective per-session spawn limit for this slot, falling back to `schema_session_limit`.
    pub fn effective_session_limit(&self, schema_session_limit: usize) -> usize {
        self.session_limit.unwrap_or(schema_session_limit).max(1)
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
        warn_cost_usd: None,
        max_cost_usd: None,
        warn_tokens: None,
        max_tokens: None,
        workers: vec![WorkerSlot {
            id: "worker".to_string(),
            label: "Same Model Worker".to_string(),
            inherit_parent: true,
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            purpose: "General-purpose worker inheriting parent session settings.".to_string(),
            session_limit: None,
            concurrent_limit: None,
            permission_mode: PermissionModePolicy::Inherit,
            worktree_isolation: false,
            agent_def: None,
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

fn read_schema_file(path: &Path) -> Option<MultiAgentSchema> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice::<MultiAgentSchema>(&bytes) {
        Ok(schema) => Some(schema),
        Err(e) => {
            eprintln!(
                "warning: skipping malformed schema {}: {e}",
                path.display()
            );
            None
        }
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
        if validate_slug(&slug).is_err() {
            continue;
        }
        if let Some(schema) = read_schema_file(&path) {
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

/// Discover all available schemas with precedence: Project > User > Plugin > Built-in.
/// Returns `default-same-model` first, followed by other schemas sorted by slug.
pub fn discover_schemas(cwd: &str, config_dir: &Path) -> Vec<LoadedSchema> {
    discover_schemas_with_cfg(cwd, config_dir, &serde_json::Value::Null)
}

/// Discover all available schemas using `cfg` for plugin discovery & enablement.
/// Precedence: Project > User > Plugin > Built-in.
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
        if validate_slug(&ps.slug).is_ok() {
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
    if !cwd.trim().is_empty() {
        scan_schemas_dir(&project_schemas_dir(cwd), SchemaScope::Project, &mut map);
    }

    let mut out = Vec::with_capacity(map.len());
    if let Some(default_entry) = map.remove(DEFAULT_SCHEMA_SLUG) {
        out.push(default_entry);
    }
    out.extend(map.into_values());
    out
}

/// Load a single schema by slug with precedence: Project > User > Plugin > Built-in.
pub fn load_schema(slug: &str, cwd: &str, config_dir: &Path) -> Option<LoadedSchema> {
    load_schema_with_cfg(slug, cwd, config_dir, &serde_json::Value::Null)
}

/// Load a single schema by slug using `cfg` for plugin discovery & enablement.
/// Precedence: Project > User > Plugin > Built-in.
pub fn load_schema_with_cfg(
    slug: &str,
    cwd: &str,
    config_dir: &Path,
    cfg: &serde_json::Value,
) -> Option<LoadedSchema> {
    validate_slug(slug).ok()?;

    if !cwd.trim().is_empty() {
        let proj_path = project_schemas_dir(cwd).join(format!("{slug}.json"));
        if proj_path.is_file() {
            if let Some(schema) = read_schema_file(&proj_path) {
                return Some(LoadedSchema {
                    slug: slug.to_string(),
                    scope: SchemaScope::Project,
                    path: Some(proj_path),
                    schema,
                });
            }
        }
    }

    let user_path = user_schemas_dir(config_dir).join(format!("{slug}.json"));
    if user_path.is_file() {
        if let Some(schema) = read_schema_file(&user_path) {
            return Some(LoadedSchema {
                slug: slug.to_string(),
                scope: SchemaScope::User,
                path: Some(user_path),
                schema,
            });
        }
    }

    let reg = crate::plugins::PluginRegistry::discover(cwd, cfg);
    if let Some(ps) = reg.schemas().into_iter().rfind(|ps| ps.slug == slug) {
        return Some(LoadedSchema {
            slug: ps.slug.clone(),
            scope: SchemaScope::Plugin,
            path: Some(ps.path.clone()),
            schema: ps.schema.clone(),
        });
    }

    if slug == DEFAULT_SCHEMA_SLUG {
        return Some(LoadedSchema {
            slug: DEFAULT_SCHEMA_SLUG.to_string(),
            scope: SchemaScope::Builtin,
            path: None,
            schema: default_same_model(),
        });
    }

    None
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

    let path = dir.join(format!("{slug}.json"));
    let mut bytes = serde_json::to_vec_pretty(schema).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    crate::sys::write_atomic(&path, &bytes)?;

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
    std::fs::remove_file(&path).map_err(|e| format!("Failed to delete {}: {e}", path.display()))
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
        for raw in [json!("inherit"), json!("INHERIT"), json!(""), json!("   "), json!(null)] {
            let p: PermissionModePolicy = serde_json::from_value(raw).unwrap();
            assert_eq!(p, PermissionModePolicy::Inherit);
            assert_eq!(p.as_opt_str(), None);
        }

        // Deserialization override -> Override
        let p: PermissionModePolicy = serde_json::from_value(json!("bypassPermissions")).unwrap();
        assert_eq!(p, PermissionModePolicy::Override("bypassPermissions".into()));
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
        assert_eq!(parsed.workers[0].effective_session_limit(parsed.session_limit), 10);
        assert_eq!(parsed.workers[0].permission_mode, PermissionModePolicy::Inherit);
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
                },
                WorkerSlot {
                    id: "reviewer".into(),
                    label: "Reviewer".into(),
                    inherit_parent: true,
                    backend: String::new(),
                    model: String::new(),
                    effort: String::new(),
                    purpose: "Reviews diffs".into(),
                    session_limit: None,
                    concurrent_limit: None,
                    permission_mode: PermissionModePolicy::Inherit,
                    worktree_isolation: false,
                    agent_def: None,
                },
            ],
        };

        let encoded = serde_json::to_string_pretty(&schema).unwrap();
        let decoded: MultiAgentSchema = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, schema);
        assert_eq!(decoded.workers[0].effective_session_limit(decoded.session_limit), 8);
        assert_eq!(decoded.workers[1].effective_session_limit(decoded.session_limit), 15);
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
        let saved_proj =
            save_schema(&proj_schema, Some("team-alpha"), SchemaScope::Project, cwd, &cfg_dir)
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
        std::fs::write(cfg_dir.join("schemas").join("broken.json"), b"{not valid json").unwrap();

        let all = discover_schemas(cwd, &cfg_dir);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].slug, DEFAULT_SCHEMA_SLUG);
        assert_eq!(all[1].slug, "team-alpha");
        assert_eq!(all[1].scope, SchemaScope::Project);

        // Traversal slugs are rejected by save_schema, load_schema, delete_schema
        assert!(save_schema(&user_schema, Some("../escape"), SchemaScope::User, cwd, &cfg_dir).is_err());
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
        save_schema(&user_schema, Some("team-alpha"), SchemaScope::User, cwd, &cfg_dir).unwrap();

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
        let enabled_cfg = json!({});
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
        let disabled_cfg = json!({"plugins": {"enabled": {"demo-pack": false}}});
        assert!(load_schema_with_cfg("squad", cwd, &cfg_dir, &disabled_cfg).is_none());

        // User overrides Plugin
        let mut user_override = default_same_model();
        user_override.name = "User Squad".into();
        save_schema(&user_override, Some("squad"), SchemaScope::User, cwd, &cfg_dir).unwrap();
        let loaded_user = load_schema_with_cfg("squad", cwd, &cfg_dir, &enabled_cfg).unwrap();
        assert_eq!(loaded_user.scope, SchemaScope::User);
        assert_eq!(loaded_user.schema.name, "User Squad");

        // Project overrides User and Plugin
        let mut proj_override = default_same_model();
        proj_override.name = "Project Squad".into();
        save_schema(&proj_override, Some("squad"), SchemaScope::Project, cwd, &cfg_dir).unwrap();
        let loaded_proj = load_schema_with_cfg("squad", cwd, &cfg_dir, &enabled_cfg).unwrap();
        assert_eq!(loaded_proj.scope, SchemaScope::Project);
        assert_eq!(loaded_proj.schema.name, "Project Squad");

        // Save/Delete rejected for Plugin scope
        assert!(save_schema(&user_override, None, SchemaScope::Plugin, cwd, &cfg_dir).is_err());
        assert!(delete_schema("squad", SchemaScope::Plugin, cwd, &cfg_dir).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
