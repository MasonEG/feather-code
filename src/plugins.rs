//! Native plugin system for feather-code: discovery, validation, prompt expansion,
//! skill catalog generation, configuration helpers, and backend plugin importing.

use crate::agents::{
    parse_agent_file, parse_bool, parse_frontmatter, parse_list, scan_standalone_defs, AgentDef,
};
use crate::backends::home;
use crate::orchestrator_schema::{validate_slug, MultiAgentSchema};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where a plugin was discovered from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginScope {
    Project,
    #[default]
    User,
    Custom,
}

impl PluginScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginScope::Project => "project",
            PluginScope::User => "user",
            PluginScope::Custom => "custom",
        }
    }
}

/// Deserialize a field that may be a JSON string or an object (e.g. `{"name": "...", "url": "..."}`).
fn deserialize_string_or_object<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::String(s)) => s,
        Some(Value::Object(map)) => {
            if let Some(name) = map.get("name").and_then(Value::as_str) {
                if let Some(email) = map.get("email").and_then(Value::as_str) {
                    if !email.is_empty() {
                        return Ok(format!("{name} <{email}>"));
                    }
                }
                name.to_string()
            } else if let Some(url) = map.get("url").and_then(Value::as_str) {
                url.to_string()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    })
}

/// Manifest stored at `<plugin>/.feather-code/plugin.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginManifest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub author: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default, deserialize_with = "deserialize_string_or_object")]
    pub repository: String,
    #[serde(default)]
    pub skills: Option<Value>,
    #[serde(default)]
    pub commands: Option<Value>,
    #[serde(default)]
    pub agents: Option<Value>,
    #[serde(default)]
    pub hooks: Option<Value>,
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: Option<Value>,
    #[serde(default)]
    pub schemas: Option<Value>,
}

/// A multi-agent orchestration schema bundled with a plugin (`schemas/*.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PluginSchemaDef {
    pub plugin_id: String,
    pub slug: String,
    pub path: PathBuf,
    pub schema: MultiAgentSchema,
}

/// A parsed plugin skill (`skills/<name>/SKILL.md`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SkillDef {
    pub plugin_id: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub allowed_tools: Vec<String>,
    pub model: String,
    pub user_invocable: bool,
    pub disable_model_invocation: bool,
    pub context: String,
    pub agent: String,
    pub body: String,
    pub path: PathBuf,
    pub dir: PathBuf,
}

/// A parsed plugin slash command (`commands/*.md`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CommandDef {
    pub plugin_id: String,
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub argument_hint: String,
    pub allowed_tools: Vec<String>,
    pub model: String,
    pub disable_model_invocation: bool,
    pub body: String,
    pub path: PathBuf,
}

/// A single shell/command hook action.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookCommand {
    #[serde(default = "default_hook_kind", rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub command: String,
    #[serde(default = "default_hook_timeout")]
    pub timeout_secs: u64,
}

fn default_hook_kind() -> String {
    "command".to_string()
}

fn default_hook_timeout() -> u64 {
    30
}

impl Default for HookCommand {
    fn default() -> Self {
        Self {
            kind: default_hook_kind(),
            command: String::new(),
            timeout_secs: default_hook_timeout(),
        }
    }
}

/// A lifecycle hook matcher group belonging to a plugin.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookEntry {
    pub plugin_id: String,
    pub plugin_root: PathBuf,
    pub scope: PluginScope,
    pub event: String,
    pub matcher: String,
    pub hooks: Vec<HookCommand>,
}

/// An MCP server entry contributed by a plugin.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginMcpServer {
    pub plugin_id: String,
    pub name: String,
    pub source: String,
    pub config: Value,
    pub local: bool,
}

/// A loaded plugin and all of its components.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Plugin {
    pub id: String,
    pub manifest: PluginManifest,
    pub root: PathBuf,
    pub scope: PluginScope,
    pub enabled: bool,
    pub skills: Vec<SkillDef>,
    pub commands: Vec<CommandDef>,
    pub agents: Vec<AgentDef>,
    pub hooks: Vec<HookEntry>,
    pub mcp_servers: Vec<PluginMcpServer>,
    #[serde(default)]
    pub schemas: Vec<PluginSchemaDef>,
    pub warnings: Vec<String>,
}

/// Result of resolving a slash command or user-invocable skill.
#[derive(Clone, Copy, Debug)]
pub enum SlashTarget<'a> {
    Command(&'a CommandDef),
    Skill(&'a SkillDef),
}

/// Result of expanding a leading `/command` or `/skill` prompt.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExpandedPrompt {
    pub text: String,
    pub display_note: String,
    pub model_hint: Option<String>,
}

/// Registry of discovered plugins across user, custom, and project scopes.
#[derive(Clone, Debug, Default)]
pub struct PluginRegistry {
    pub plugins: Vec<Plugin>,
}

/// A plugin/skill/extension discovered in another backend's directory that can be imported.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportCandidate {
    pub backend: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub source_path: PathBuf,
    pub kind: String,
    pub summary: String,
    pub already_installed: bool,
}

/// User-level plugins directory (`$XDG_CONFIG_HOME/feather-code/plugins` or `~/.config/feather-code/plugins`).
pub fn user_plugins_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
        .join("feather-code")
        .join("plugins")
}

/// Load a single native plugin from `root` (expecting `.feather-code/plugin.json`).
pub fn load_plugin(root: &Path, scope: PluginScope, enabled: bool) -> Result<Plugin, String> {
    let manifest_path = root.join(".feather-code").join("plugin.json");
    let raw = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read {}: {e}", manifest_path.display()))?;
    let manifest: PluginManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid {}: {e}", manifest_path.display()))?;

    let fallback_name = root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "plugin".to_string());
    let raw_id = if manifest.name.trim().is_empty() {
        fallback_name
    } else {
        manifest.name.trim().to_string()
    };
    let id = sanitize_id(&raw_id);
    if id.is_empty() {
        return Err(format!("plugin at {} has empty id", root.display()));
    }

    let canon_root = root.canonicalize().unwrap_or_else(|_| normalize_lexical(root));
    let mut plugin = Plugin {
        id: id.clone(),
        manifest: manifest.clone(),
        root: canon_root.clone(),
        scope,
        enabled,
        skills: Vec::new(),
        commands: Vec::new(),
        agents: Vec::new(),
        hooks: Vec::new(),
        mcp_servers: Vec::new(),
        schemas: Vec::new(),
        warnings: Vec::new(),
    };

    // 1. Skills
    let mut skill_roots = Vec::new();
    let default_skills = canon_root.join("skills");
    if default_skills.exists() {
        skill_roots.push(default_skills);
    }
    for rel in extract_path_list(manifest.skills.as_ref()) {
        match resolve_inside_root(&canon_root, &rel) {
            Ok(p) => skill_roots.push(p),
            Err(w) => plugin.warnings.push(format!("skills path skipped: {w}")),
        }
    }
    let mut seen_skills = BTreeSet::new();
    for sp in skill_roots {
        load_skills_from(&sp, &id, &canon_root, &mut seen_skills, &mut plugin.skills);
    }

    // 2. Commands
    let mut cmd_roots = Vec::new();
    let default_cmds = canon_root.join("commands");
    if default_cmds.exists() {
        cmd_roots.push(default_cmds);
    }
    for rel in extract_path_list(manifest.commands.as_ref()) {
        match resolve_inside_root(&canon_root, &rel) {
            Ok(p) => cmd_roots.push(p),
            Err(w) => plugin.warnings.push(format!("commands path skipped: {w}")),
        }
    }
    let mut seen_cmds = BTreeSet::new();
    for cp in cmd_roots {
        load_commands_from(&cp, &id, &canon_root, &mut seen_cmds, &mut plugin.commands);
    }

    // 3. Agents
    let mut agent_roots = Vec::new();
    let default_agents = canon_root.join("agents");
    if default_agents.exists() {
        agent_roots.push(default_agents);
    }
    for rel in extract_path_list(manifest.agents.as_ref()) {
        match resolve_inside_root(&canon_root, &rel) {
            Ok(p) => agent_roots.push(p),
            Err(w) => plugin.warnings.push(format!("agents path skipped: {w}")),
        }
    }
    let mut seen_agents = BTreeSet::new();
    for ap in agent_roots {
        load_agents_from(&ap, &id, &canon_root, &mut seen_agents, &mut plugin.agents);
    }

    // 4. Hooks
    let mut seen_hooks = BTreeSet::new();
    let default_hooks = canon_root.join("hooks").join("hooks.json");
    if default_hooks.is_file() {
        let key = default_hooks
            .canonicalize()
            .unwrap_or_else(|_| default_hooks.clone());
        if seen_hooks.insert(key) {
            load_hooks_file(
                &default_hooks,
                &id,
                &canon_root,
                scope,
                &mut plugin.hooks,
                &mut plugin.warnings,
            );
        }
    }
    if let Some(hval) = manifest.hooks.as_ref() {
        if hval.is_object() {
            parse_hooks_value(hval, &id, &canon_root, scope, &mut plugin.hooks);
        } else {
            for rel in extract_path_list(Some(hval)) {
                match resolve_inside_root(&canon_root, &rel) {
                    Ok(p) => {
                        let key = p.canonicalize().unwrap_or_else(|_| p.clone());
                        if seen_hooks.insert(key) {
                            load_hooks_file(
                                &p,
                                &id,
                                &canon_root,
                                scope,
                                &mut plugin.hooks,
                                &mut plugin.warnings,
                            );
                        }
                    }
                    Err(w) => plugin.warnings.push(format!("hooks path skipped: {w}")),
                }
            }
        }
    }

    // 5. MCP Servers
    let default_mcp = canon_root.join(".mcp.json");
    if default_mcp.is_file() {
        load_mcp_file(
            &default_mcp,
            &id,
            &canon_root,
            &mut plugin.mcp_servers,
            &mut plugin.warnings,
        );
    }
    if let Some(mval) = manifest.mcp_servers.as_ref() {
        if mval.is_object() {
            parse_mcp_value(mval, &id, &canon_root, &mut plugin.mcp_servers);
        } else {
            for rel in extract_path_list(Some(mval)) {
                match resolve_inside_root(&canon_root, &rel) {
                    Ok(p) => load_mcp_file(
                        &p,
                        &id,
                        &canon_root,
                        &mut plugin.mcp_servers,
                        &mut plugin.warnings,
                    ),
                    Err(w) => plugin.warnings.push(format!("mcpServers path skipped: {w}")),
                }
            }
        }
    }

    // 6. Bundled Schemas
    let mut schema_roots = Vec::new();
    let default_schemas = canon_root.join("schemas");
    if default_schemas.exists() {
        schema_roots.push(default_schemas);
    }
    for rel in extract_path_list(manifest.schemas.as_ref()) {
        match resolve_inside_root(&canon_root, &rel) {
            Ok(p) => schema_roots.push(p),
            Err(w) => plugin.warnings.push(format!("schemas path skipped: {w}")),
        }
    }
    let mut seen_schema_paths = BTreeSet::new();
    let mut seen_schema_slugs = BTreeSet::new();
    for sp in schema_roots {
        load_schemas_from(
            &sp,
            &id,
            &canon_root,
            &mut seen_schema_paths,
            &mut seen_schema_slugs,
            &mut plugin.schemas,
            &mut plugin.warnings,
        );
    }

    Ok(plugin)
}

impl PluginRegistry {
    /// Discover plugins across user, custom (`cfg["plugins"]["dirs"]`), and project scopes.
    /// Precedence (later overrides earlier by `plugin.id`):
    /// 1. `user_plugins_dir()` (`PluginScope::User`)
    /// 2. `cfg["plugins"]["dirs"]` (`PluginScope::Custom`)
    /// 3. `<dir>/.feather-code/plugins` walking from `cwd` up to (excluding) `$HOME` (`PluginScope::Project`, nearest wins)
    pub fn discover(cwd: &str, cfg: &Value) -> Self {
        let mut by_id: BTreeMap<String, Plugin> = BTreeMap::new();

        // 1. User plugins
        scan_plugins_container(&user_plugins_dir(), PluginScope::User, cfg, &mut by_id);

        // 2. Custom plugin dirs from config
        if let Some(dirs) = cfg
            .get("plugins")
            .and_then(|p| p.get("dirs"))
            .and_then(Value::as_array)
        {
            for item in dirs {
                if let Some(raw) = item.as_str() {
                    let expanded = expand_tilde(raw);
                    if expanded.join(".feather-code").join("plugin.json").is_file() {
                        load_into_map(&expanded, PluginScope::Custom, cfg, &mut by_id);
                    } else {
                        scan_plugins_container(&expanded, PluginScope::Custom, cfg, &mut by_id);
                    }
                }
            }
        }

        // 3. Project plugins walking up from cwd to (excluding) $HOME (nearest wins)
        let h = home();
        let mut ancestors: Vec<PathBuf> = Vec::new();
        let mut cur = Some(Path::new(cwd));
        while let Some(p) = cur {
            if p == h || p.as_os_str().is_empty() {
                break;
            }
            ancestors.push(p.to_path_buf());
            cur = p.parent();
        }
        for p in ancestors.iter().rev() {
            scan_plugins_container(
                &p.join(".feather-code").join("plugins"),
                PluginScope::Project,
                cfg,
                &mut by_id,
            );
            if p.join(".feather-code").join("plugin.json").is_file() {
                load_into_map(p, PluginScope::Project, cfg, &mut by_id);
            }
        }

        Self {
            plugins: by_id.into_values().collect(),
        }
    }

    /// All enabled plugins.
    pub fn enabled_plugins(&self) -> Vec<&Plugin> {
        self.plugins.iter().filter(|p| p.enabled).collect()
    }

    /// All commands from enabled plugins.
    pub fn commands(&self) -> Vec<&CommandDef> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.commands.iter())
            .collect()
    }

    /// All skills from enabled plugins.
    pub fn skills(&self) -> Vec<&SkillDef> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.skills.iter())
            .collect()
    }

    /// Skills from enabled plugins that users can invoke directly via `/skill`.
    pub fn user_invocable_skills(&self) -> Vec<&SkillDef> {
        self.skills()
            .into_iter()
            .filter(|s| s.user_invocable)
            .collect()
    }

    /// Skills from enabled plugins that the model may invoke automatically.
    pub fn model_invocable_skills(&self) -> Vec<&SkillDef> {
        self.skills()
            .into_iter()
            .filter(|s| !s.disable_model_invocation)
            .collect()
    }

    /// All agents from enabled plugins.
    pub fn agents(&self) -> Vec<&AgentDef> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.agents.iter())
            .collect()
    }

    /// Merge standalone user/project agents and enabled plugin agents with
    /// project > user > plugin precedence.
    pub fn all_agents(&self, cwd: &str) -> Vec<AgentDef> {
        let mut by_key: BTreeMap<String, AgentDef> = BTreeMap::new();
        for a in self.agents() {
            let key = if a.qualified_name.is_empty() {
                a.name.clone()
            } else {
                a.qualified_name.clone()
            };
            by_key.insert(key, a.clone());
        }
        // `scan_standalone_defs` already resolves project > user precedence.
        for a in scan_standalone_defs(cwd) {
            let key = if a.qualified_name.is_empty() {
                a.name.clone()
            } else {
                a.qualified_name.clone()
            };
            by_key.insert(key, a);
        }
        by_key.into_values().collect()
    }

    /// Find an agent by qualified name or short name, preferring project > user > plugin.
    pub fn find_agent(&self, cwd: &str, name: &str) -> Option<AgentDef> {
        let target = name.trim();
        if target.is_empty() {
            return None;
        }
        let all = self.all_agents(cwd);
        let rank = |a: &AgentDef| -> u8 {
            match a.source.as_str() {
                "project" => 0,
                "user" => 1,
                _ => 2,
            }
        };

        // 1. Exact qualified_name match
        let mut exact: Vec<&AgentDef> = all
            .iter()
            .filter(|a| a.qualified_name == target)
            .collect();
        exact.sort_by_key(|a| rank(a));
        if let Some(a) = exact.first() {
            return Some((*a).clone());
        }

        // 2. Short name match
        let mut short: Vec<&AgentDef> = all.iter().filter(|a| a.name == target).collect();
        short.sort_by_key(|a| rank(a));
        short.first().map(|a| (*a).clone())
    }

    /// Resolve a slash command or user-invocable skill by qualified name (`plugin:name`)
    /// or unambiguous short name (`name`).
    pub fn find_slash(&self, name: &str) -> Option<SlashTarget<'_>> {
        let token = name.trim().strip_prefix('/').unwrap_or(name.trim());
        if token.is_empty() {
            return None;
        }

        // 1. Exact qualified_name match (commands first, then user-invocable skills)
        for cmd in self.commands() {
            if cmd.qualified_name == token {
                return Some(SlashTarget::Command(cmd));
            }
        }
        for skill in self.user_invocable_skills() {
            if skill.qualified_name == token {
                return Some(SlashTarget::Skill(skill));
            }
        }

        // 2. Unambiguous short name match across commands and user-invocable skills
        let mut matches: Vec<SlashTarget<'_>> = Vec::new();
        for cmd in self.commands() {
            if cmd.name == token {
                matches.push(SlashTarget::Command(cmd));
            }
        }
        for skill in self.user_invocable_skills() {
            if skill.name == token {
                matches.push(SlashTarget::Skill(skill));
            }
        }
        if matches.len() == 1 {
            return Some(matches[0]);
        }
        None
    }

    /// Hooks from enabled plugins matching `event`.
    pub fn hooks_for(&self, event: &str) -> Vec<HookEntry> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.hooks.iter())
            .filter(|h| h.event == event)
            .cloned()
            .collect()
    }

    /// All MCP servers contributed by enabled plugins.
    pub fn mcp_servers(&self) -> Vec<&PluginMcpServer> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.mcp_servers.iter())
            .collect()
    }

    /// All multi-agent schemas contributed by enabled plugins.
    pub fn schemas(&self) -> Vec<&PluginSchemaDef> {
        self.enabled_plugins()
            .into_iter()
            .flat_map(|p| p.schemas.iter())
            .collect()
    }

    /// Whether any enabled project-scoped plugin defines hooks.
    pub fn has_enabled_project_hooks(&self) -> bool {
        self.enabled_plugins()
            .into_iter()
            .any(|p| p.scope == PluginScope::Project && !p.hooks.is_empty())
    }

    /// Expand a leading `/token [args...]` prompt if it matches an enabled command or skill.
    pub fn expand_slash_prompt(&self, raw: &str) -> Option<ExpandedPrompt> {
        let trimmed = raw.trim_start();
        let after_slash = trimmed.strip_prefix('/')?;
        let mut split_idx = after_slash.len();
        for (i, ch) in after_slash.char_indices() {
            if ch.is_whitespace() {
                split_idx = i;
                break;
            }
        }
        let token = &after_slash[..split_idx];
        if token.is_empty() {
            return None;
        }
        let args_str = after_slash[split_idx..].trim();

        let target = self.find_slash(token)?;
        let (plugin_id, qualified_name, body, model) = match target {
            SlashTarget::Command(c) => (
                c.plugin_id.as_str(),
                c.qualified_name.as_str(),
                c.body.as_str(),
                c.model.as_str(),
            ),
            SlashTarget::Skill(s) => (
                s.plugin_id.as_str(),
                s.qualified_name.as_str(),
                s.body.as_str(),
                s.model.as_str(),
            ),
        };

        let plugin_root = self
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.root.as_path());

        let positional: Vec<String> = if args_str.is_empty() {
            Vec::new()
        } else {
            shell_words::split(args_str)
                .unwrap_or_else(|_| args_str.split_whitespace().map(String::from).collect())
        };

        let has_arguments = body.contains("$ARGUMENTS");
        let (mut text, used_positional) = substitute_positional_args(body, &positional);
        if has_arguments {
            text = text.replace("$ARGUMENTS", args_str);
        }
        if let Some(root) = plugin_root {
            text = expand_plugin_vars(&text, root);
        }
        if !has_arguments && !used_positional && !args_str.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("User arguments: ");
            text.push_str(args_str);
        }

        Some(ExpandedPrompt {
            text,
            display_note: format!("/{qualified_name}"),
            model_hint: if model.trim().is_empty() {
                None
            } else {
                Some(model.trim().to_string())
            },
        })
    }

    /// Format a compact `<available_skills>` summary of enabled model-invocable skills
    /// for turn-1 context injection across backends.
    pub fn format_skill_catalog(&self) -> Option<String> {
        let skills = self.model_invocable_skills();
        if skills.is_empty() {
            return None;
        }
        let mut out = String::from(
            "<available_skills>\nThe following plugin skills are available. Read the skill's SKILL.md when relevant:\n",
        );
        for s in skills {
            let desc = s.description.replace('\n', " ");
            out.push_str(&format!(
                "- {}: {} (file: {})\n",
                s.qualified_name,
                desc.trim(),
                s.path.display()
            ));
        }
        out.push_str("</available_skills>");
        Some(out)
    }
}

// ---------------------------------------------------------------------------
// Config helpers
// ---------------------------------------------------------------------------

/// Whether plugin `id` is enabled in `cfg` (defaults to `true`).
pub fn is_plugin_enabled(cfg: &Value, id: &str) -> bool {
    if let Some(b) = cfg
        .get("plugins")
        .and_then(|p| p.get("enabled"))
        .and_then(|m| m.get(id))
        .and_then(Value::as_bool)
    {
        return b;
    }
    if let Some(arr) = cfg
        .get("plugins")
        .and_then(|p| p.get("disabled"))
        .and_then(Value::as_array)
    {
        if arr.iter().any(|v| v.as_str() == Some(id)) {
            return false;
        }
    }
    true
}

/// Enable or disable plugin `id` in `cfg`.
pub fn set_plugin_enabled(cfg: &mut Value, id: &str, enabled: bool) {
    let plugins = ensure_plugins_object(cfg);
    if let Some(arr) = plugins.get_mut("disabled").and_then(Value::as_array_mut) {
        arr.retain(|v| v.as_str() != Some(id));
    }
    let enabled_map = plugins
        .entry("enabled")
        .or_insert_with(|| Value::Object(Map::new()));
    if !enabled_map.is_object() {
        *enabled_map = Value::Object(Map::new());
    }
    if let Some(obj) = enabled_map.as_object_mut() {
        obj.insert(id.to_string(), Value::Bool(enabled));
    }
}

/// Add a custom plugin directory to `cfg["plugins"]["dirs"]`.
pub fn add_plugin_dir(cfg: &mut Value, path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("plugin directory path is empty".to_string());
    }
    let expanded = expand_tilde(trimmed);
    if !expanded.is_dir() {
        return Err(format!("not a directory: {}", expanded.display()));
    }
    let normalized = expanded
        .canonicalize()
        .unwrap_or(expanded)
        .to_string_lossy()
        .into_owned();

    let plugins = ensure_plugins_object(cfg);
    let dirs = plugins
        .entry("dirs")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !dirs.is_array() {
        *dirs = Value::Array(Vec::new());
    }
    if let Some(arr) = dirs.as_array_mut() {
        if !arr.iter().any(|v| v.as_str() == Some(normalized.as_str())) {
            arr.push(Value::String(normalized.clone()));
        }
    }
    Ok(normalized)
}

/// Remove a custom plugin directory from `cfg["plugins"]["dirs"]`.
pub fn remove_plugin_dir(cfg: &mut Value, path: &str) {
    let trimmed = path.trim();
    let expanded = expand_tilde(trimmed);
    let canon = expanded.canonicalize().ok();
    if let Some(arr) = cfg
        .get_mut("plugins")
        .and_then(Value::as_object_mut)
        .and_then(|p| p.get_mut("dirs"))
        .and_then(Value::as_array_mut)
    {
        arr.retain(|v| {
            let Some(s) = v.as_str() else {
                return true;
            };
            if s == trimmed || s == expanded.to_string_lossy() {
                return false;
            }
            if let Some(ref c) = canon {
                if let Ok(sc) = expand_tilde(s).canonicalize() {
                    if &sc == c {
                        return false;
                    }
                }
            }
            true
        });
    }
}

/// Whether project directory `cwd` is trusted to run project-scoped plugin hooks.
pub fn is_project_trusted(cfg: &Value, cwd: &str) -> bool {
    let norm = normalize_cwd(cwd);
    cfg.get("plugins")
        .and_then(|p| p.get("trusted_projects"))
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|s| s == cwd || normalize_cwd(s) == norm)
        })
}

/// Mark project directory `cwd` as trusted in `cfg`.
pub fn trust_project(cfg: &mut Value, cwd: &str) {
    let norm = normalize_cwd(cwd);
    let plugins = ensure_plugins_object(cfg);
    let list = plugins
        .entry("trusted_projects")
        .or_insert_with(|| Value::Array(Vec::new()));
    if !list.is_array() {
        *list = Value::Array(Vec::new());
    }
    if let Some(arr) = list.as_array_mut() {
        if !arr
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s == norm || normalize_cwd(s) == norm)
        {
            arr.push(Value::String(norm));
        }
    }
}

// ---------------------------------------------------------------------------
// Backend Plugin Importer
// ---------------------------------------------------------------------------

/// Scan external backend directories for importable plugins, skills, and extensions.
///
/// `backend_filter`: `Some("claude" | "antigravity" | "gemini" | "codex")` or `None` for all.
pub fn scan_importable(backend_filter: Option<&str>) -> Vec<ImportCandidate> {
    let h = home();
    let installed_dir = user_plugins_dir();
    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    let want = |b: &str| backend_filter.is_none_or(|f| f == b);

    // 1. Claude Code plugins & user kit
    if want("claude") {
        let mut claude_dirs = Vec::new();
        collect_claude_plugin_dirs(&h.join(".claude/plugins/synced"), 2, &mut claude_dirs);
        collect_claude_plugin_dirs(&h.join(".claude/plugins/cache"), 3, &mut claude_dirs);
        claude_dirs.sort();
        for dir in claude_dirs {
            if let Some(cand) = candidate_from_claude_plugin(&dir, &installed_dir) {
                let key = (cand.backend.clone(), sanitize_id(&cand.name));
                if seen.insert(key) {
                    out.push(cand);
                }
            }
        }

        // Virtual user bundle if ~/.claude/{skills,commands,agents} contain files
        let claude_root = h.join(".claude");
        let n_skills = count_skills_in(&claude_root.join("skills"));
        let n_cmds = count_md_files(&claude_root.join("commands"));
        let n_agents = count_md_files(&claude_root.join("agents"));
        if n_skills + n_cmds + n_agents > 0 {
            let name = "claude-user-kit".to_string();
            let already_installed = installed_dir
                .join(sanitize_id(&name))
                .join(".feather-code")
                .join("plugin.json")
                .is_file();
            let mut parts = Vec::new();
            if n_skills > 0 {
                parts.push(format!("{n_skills} skills"));
            }
            if n_cmds > 0 {
                parts.push(format!("{n_cmds} commands"));
            }
            if n_agents > 0 {
                parts.push(format!("{n_agents} agents"));
            }
            if seen.insert(("claude".to_string(), name.clone())) {
                out.push(ImportCandidate {
                    backend: "claude".to_string(),
                    name,
                    version: "1.0.0".to_string(),
                    description: "User skills, commands, and agents from ~/.claude".to_string(),
                    source_path: claude_root,
                    kind: "user-bundle".to_string(),
                    summary: parts.join(", "),
                    already_installed,
                });
            }
        }
    }

    // 2. Antigravity plugins & skills
    if want("antigravity") {
        scan_generic_plugins_dir(
            "antigravity",
            &h.join(".gemini/antigravity/plugins"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
        scan_single_skills_dir(
            "antigravity",
            &h.join(".gemini/antigravity/skills"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
    }

    // 3. Gemini CLI extensions
    if want("gemini") {
        let ext_dir = h.join(".gemini/extensions");
        if let Ok(rd) = std::fs::read_dir(&ext_dir) {
            let mut dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let fallback = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if fallback.is_empty() {
                    continue;
                }
                let ext_json = std::fs::read_to_string(dir.join("gemini-extension.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok());
                let name = ext_json
                    .as_ref()
                    .and_then(|v| v.get("name").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or(fallback);
                let version = ext_json
                    .as_ref()
                    .and_then(|v| v.get("version").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let description = ext_json
                    .as_ref()
                    .and_then(|v| v.get("description").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let already_installed = installed_dir
                    .join(sanitize_id(&name))
                    .join(".feather-code")
                    .join("plugin.json")
                    .is_file();
                let summary = summarize_plugin_dir(&dir);
                if seen.insert(("gemini".to_string(), sanitize_id(&name))) {
                    out.push(ImportCandidate {
                        backend: "gemini".to_string(),
                        name,
                        version,
                        description,
                        source_path: dir,
                        kind: "extension".to_string(),
                        summary,
                        already_installed,
                    });
                }
            }
        }
    }

    // 4. Codex plugins & skills
    if want("codex") {
        scan_generic_plugins_dir(
            "codex",
            &h.join(".codex/plugins"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
        scan_single_skills_dir(
            "codex",
            &h.join(".codex/skills"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
    }

    out
}

/// Import an `ImportCandidate` into `user_plugins_dir()`.
pub fn import_candidate(cand: &ImportCandidate) -> Result<PathBuf, String> {
    import_candidate_into(cand, &user_plugins_dir())
}

/// Import an `ImportCandidate` into an explicit destination plugins directory.
pub fn import_candidate_into(
    cand: &ImportCandidate,
    dest_plugins_dir: &Path,
) -> Result<PathBuf, String> {
    let id = sanitize_id(&cand.name);
    if id.is_empty() {
        return Err("candidate has empty name".to_string());
    }
    let target = dest_plugins_dir.join(&id);
    let meta_dir = target.join(".feather-code");
    std::fs::create_dir_all(&meta_dir)
        .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;

    // Build .feather-code/plugin.json from source manifest or synthesized metadata
    let manifest_val = build_imported_manifest(cand, &id);
    let manifest_json = serde_json::to_string_pretty(&manifest_val)
        .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
    std::fs::write(meta_dir.join("plugin.json"), manifest_json)
        .map_err(|e| format!("failed to write plugin.json: {e}"))?;

    if cand.kind == "skill" {
        // Single-skill import: copy into skills/<id>/
        let dest_skill = target.join("skills").join(&id);
        copy_dir_recursive(&cand.source_path, &dest_skill)?;
    } else {
        // Copy standard component directories & .mcp.json if present
        for sub in ["skills", "commands", "agents", "hooks", "schemas"] {
            let src = cand.source_path.join(sub);
            if src.is_dir() {
                copy_dir_recursive(&src, &target.join(sub))?;
            }
        }
        let src_mcp = cand.source_path.join(".mcp.json");
        if src_mcp.is_file() {
            std::fs::copy(&src_mcp, target.join(".mcp.json"))
                .map_err(|e| format!("failed to copy .mcp.json: {e}"))?;
        } else if let Ok(raw) = std::fs::read_to_string(cand.source_path.join("gemini-extension.json"))
        {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(mcp) = v.get("mcpServers").filter(|m| m.is_object()) {
                    let wrapped = json!({ "mcpServers": mcp });
                    let _ = std::fs::write(
                        target.join(".mcp.json"),
                        serde_json::to_string_pretty(&wrapped).unwrap_or_default(),
                    );
                }
            }
        }
    }

    Ok(target)
}

// ---------------------------------------------------------------------------
// Git URL Plugin Install & Update
// ---------------------------------------------------------------------------

static GIT_INSTALL_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard(Option<PathBuf>);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Validate a Git repository URL or local git repository directory for safe `git clone`.
pub fn validate_git_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Git URL cannot be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Git URL cannot start with '-'".to_string());
    }
    if trimmed.chars().any(|c| c == '\0' || c.is_control()) {
        return Err("Git URL contains invalid control characters".to_string());
    }

    for scheme in ["https://", "http://", "ssh://", "git://", "file://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            if rest.is_empty() {
                return Err(format!("Incomplete {scheme} Git URL"));
            }
            if scheme != "file://" && rest.chars().any(char::is_whitespace) {
                return Err("Git URL cannot contain whitespace".to_string());
            }
            if scheme != "file://" && rest.starts_with('/') {
                return Err(format!("Invalid host in {scheme} Git URL"));
            }
            return Ok(trimmed.to_string());
        }
    }

    // SCP-like SSH syntax: git@host:path
    if !trimmed.contains("://") {
        if let Some((left, path)) = trimmed.split_once(':') {
            if let Some((user, host)) = left.split_once('@') {
                if !user.is_empty()
                    && !host.is_empty()
                    && !path.is_empty()
                    && !user.contains('/')
                    && !host.contains('/')
                    && !trimmed.chars().any(char::is_whitespace)
                {
                    return Ok(trimmed.to_string());
                }
            }
        }
    }

    let p = Path::new(trimmed);
    if p.is_dir() {
        let is_git = p.join(".git").exists()
            || (p.join("HEAD").is_file() && p.join("objects").is_dir());
        if is_git {
            return Ok(trimmed.to_string());
        }
        return Err(format!("Directory is not a git repository: {}", p.display()));
    }

    Err(
        "Unsupported Git URL. Use https://, http://, ssh://, git://, file://, git@host:path, or a local git repository.".to_string(),
    )
}

fn url_repo_fallback_name(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let tail = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("plugin")
        .strip_suffix(".git")
        .unwrap_or_else(|| trimmed.rsplit(['/', ':']).next().unwrap_or("plugin"));
    if tail.is_empty() {
        "plugin".to_string()
    } else {
        tail.to_string()
    }
}

fn synthesize_manifest_from_external(
    val: &Value,
    id: &str,
    repo_url: &str,
) -> Value {
    let mut map = Map::new();
    map.insert("name".into(), json!(id));
    let version = val
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("1.0.0");
    map.insert("version".into(), json!(version));

    if let Some(desc) = val.get("description").and_then(Value::as_str) {
        if !desc.trim().is_empty() {
            map.insert("description".into(), json!(desc));
        }
    }
    if let Some(src) = val.as_object() {
        for key in [
            "author",
            "license",
            "homepage",
            "repository",
            "skills",
            "commands",
            "agents",
            "hooks",
            "mcpServers",
            "schemas",
        ] {
            if let Some(v) = src.get(key) {
                map.insert(key.to_string(), v.clone());
            }
        }
    }
    if !map.contains_key("repository") {
        map.insert("repository".into(), json!(repo_url));
    }
    Value::Object(map)
}

/// Clone a plugin repository from `url` into `dest_plugins_dir/<id>`.
/// Supports native `.feather-code/plugin.json` as well as importing `.claude-plugin/plugin.json`
/// and `gemini-extension.json`. Cleans up temporary staging files on failure.
pub fn install_plugin_from_git(url: &str, dest_plugins_dir: &Path) -> Result<PathBuf, String> {
    let clean_url = validate_git_url(url)?;
    std::fs::create_dir_all(dest_plugins_dir)
        .map_err(|e| format!("failed to create {}: {e}", dest_plugins_dir.display()))?;

    let seq = GIT_INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = dest_plugins_dir.join(format!(".tmp-git-install-{}-{seq}", std::process::id()));
    if tmp_dir.exists() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
    let mut guard = TempDirGuard(Some(tmp_dir.clone()));

    let out = std::process::Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["clone", "--depth", "1", "--", &clean_url])
        .arg(&tmp_dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to run git clone: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git clone failed: {detail}"));
    }

    let native_manifest = tmp_dir.join(".feather-code").join("plugin.json");
    let claude_manifest = tmp_dir.join(".claude-plugin").join("plugin.json");
    let gemini_manifest = tmp_dir.join("gemini-extension.json");

    let raw_id = if native_manifest.is_file() {
        let raw = std::fs::read_to_string(&native_manifest)
            .map_err(|e| format!("failed to read {}: {e}", native_manifest.display()))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid .feather-code/plugin.json: {e}"))?;
        if manifest.name.trim().is_empty() {
            url_repo_fallback_name(&clean_url)
        } else {
            manifest.name.trim().to_string()
        }
    } else if claude_manifest.is_file() {
        let raw = std::fs::read_to_string(&claude_manifest)
            .map_err(|e| format!("failed to read {}: {e}", claude_manifest.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid .claude-plugin/plugin.json: {e}"))?;
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| url_repo_fallback_name(&clean_url));
        let id_preview = sanitize_id(&name);
        if id_preview.is_empty() {
            return Err("Plugin manifest has empty name".to_string());
        }
        let meta_dir = tmp_dir.join(".feather-code");
        std::fs::create_dir_all(&meta_dir)
            .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;
        let synth = synthesize_manifest_from_external(&val, &id_preview, &clean_url);
        let json_str = serde_json::to_string_pretty(&synth)
            .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
        std::fs::write(&native_manifest, json_str)
            .map_err(|e| format!("failed to write plugin.json: {e}"))?;
        name
    } else if gemini_manifest.is_file() {
        let raw = std::fs::read_to_string(&gemini_manifest)
            .map_err(|e| format!("failed to read {}: {e}", gemini_manifest.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid gemini-extension.json: {e}"))?;
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| url_repo_fallback_name(&clean_url));
        let id_preview = sanitize_id(&name);
        if id_preview.is_empty() {
            return Err("Extension manifest has empty name".to_string());
        }
        let meta_dir = tmp_dir.join(".feather-code");
        std::fs::create_dir_all(&meta_dir)
            .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;
        let synth = synthesize_manifest_from_external(&val, &id_preview, &clean_url);
        let json_str = serde_json::to_string_pretty(&synth)
            .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
        std::fs::write(&native_manifest, json_str)
            .map_err(|e| format!("failed to write plugin.json: {e}"))?;
        if !tmp_dir.join(".mcp.json").is_file() {
            if let Some(mcp) = val.get("mcpServers").filter(|m| m.is_object()) {
                let wrapped = json!({ "mcpServers": mcp });
                let _ = std::fs::write(
                    tmp_dir.join(".mcp.json"),
                    serde_json::to_string_pretty(&wrapped).unwrap_or_default(),
                );
            }
        }
        name
    } else {
        return Err(
            "Repository does not contain .feather-code/plugin.json, .claude-plugin/plugin.json, or gemini-extension.json".to_string(),
        );
    };

    let id = sanitize_id(&raw_id);
    if id.is_empty() || id.starts_with('.') {
        return Err("Plugin repository produced an invalid plugin ID".to_string());
    }

    // Validate loadability before moving into place
    load_plugin(&tmp_dir, PluginScope::User, true)?;

    let target = dest_plugins_dir.join(&id);
    if target.exists() {
        return Err(format!(
            "Plugin '{}' is already installed at {}",
            id,
            target.display()
        ));
    }

    std::fs::rename(&tmp_dir, &target)
        .map_err(|e| format!("failed to install plugin to {}: {e}", target.display()))?;
    guard.0 = None;
    Ok(target)
}

fn git_head_short(repo: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--short", "HEAD"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Fast-forward update a git-installed plugin inside `allowed_base`.
pub fn update_git_plugin(plugin_root: &Path, allowed_base: &Path) -> Result<String, String> {
    let canon_base = allowed_base
        .canonicalize()
        .map_err(|e| format!("invalid plugins directory {}: {e}", allowed_base.display()))?;
    let canon_root = plugin_root
        .canonicalize()
        .map_err(|e| format!("invalid plugin path {}: {e}", plugin_root.display()))?;
    if !canon_root.starts_with(&canon_base) || canon_root == canon_base {
        return Err(format!(
            "Refusing to update plugin outside {}",
            canon_base.display()
        ));
    }
    if !canon_root.join(".git").exists() {
        return Err("Plugin is not a git repository".to_string());
    }

    let old_oid = git_head_short(&canon_root);
    let out = std::process::Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(&canon_root)
        .args(["pull", "--ff-only"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to run git pull: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git pull failed: {detail}"));
    }

    let new_oid = git_head_short(&canon_root);
    match (old_oid, new_oid) {
        (Some(o), Some(n)) if o == n => Ok("Already up to date".to_string()),
        (Some(o), Some(n)) => Ok(format!("Updated ({o} -> {n})")),
        _ => Ok("Updated".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn ensure_plugins_object(cfg: &mut Value) -> &mut Map<String, Value> {
    if !cfg.is_object() {
        *cfg = Value::Object(Map::new());
    }
    let root = cfg.as_object_mut().expect("cfg is object");
    let entry = root
        .entry("plugins")
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    entry.as_object_mut().expect("plugins is object")
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest)
    } else if path == "~" {
        home()
    } else {
        PathBuf::from(path)
    }
}

fn normalize_cwd(cwd: &str) -> String {
    let p = Path::new(cwd);
    p.canonicalize()
        .unwrap_or_else(|_| normalize_lexical(p))
        .to_string_lossy()
        .into_owned()
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    out
}

/// Resolve a manifest-relative path and ensure it stays inside `canon_root`.
fn resolve_inside_root(canon_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_trimmed = rel.trim();
    if rel_trimmed.is_empty() {
        return Err("empty path".to_string());
    }
    let rel_path = Path::new(rel_trimmed);
    if rel_path.is_absolute() {
        return Err(format!("absolute path not allowed: {rel_trimmed}"));
    }
    let joined = normalize_lexical(&canon_root.join(rel_path));
    if !joined.starts_with(canon_root) {
        return Err(format!("path escapes plugin root: {rel_trimmed}"));
    }
    if joined.exists() {
        let canon = joined
            .canonicalize()
            .map_err(|e| format!("failed to canonicalize {rel_trimmed}: {e}"))?;
        if !canon.starts_with(canon_root) {
            return Err(format!("symlink escapes plugin root: {rel_trimmed}"));
        }
        return Ok(canon);
    }
    Ok(joined)
}

fn extract_path_list(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect(),
        _ => Vec::new(),
    }
}

fn expand_plugin_vars(s: &str, root: &Path) -> String {
    let rs = root.to_string_lossy();
    s.replace("${FEATHER_PLUGIN_ROOT}", &rs)
        .replace("${CLAUDE_PLUGIN_ROOT}", &rs)
}

fn expand_plugin_vars_in_json(val: &Value, root: &Path) -> Value {
    match val {
        Value::String(s) => Value::String(expand_plugin_vars(s, root)),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| expand_plugin_vars_in_json(v, root))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), expand_plugin_vars_in_json(v, root)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c.to_ascii_lowercase());
        } else if c.is_whitespace() || c == '/' || c == ':' {
            if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

fn scan_plugins_container(
    container: &Path,
    scope: PluginScope,
    cfg: &Value,
    out: &mut BTreeMap<String, Plugin>,
) {
    let Ok(rd) = std::fs::read_dir(container) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for dir in dirs {
        if dir.join(".feather-code").join("plugin.json").is_file() {
            load_into_map(&dir, scope, cfg, out);
        }
    }
}

fn load_into_map(
    root: &Path,
    scope: PluginScope,
    cfg: &Value,
    out: &mut BTreeMap<String, Plugin>,
) {
    // Load with enabled=true first to obtain plugin.id, then apply config enabled state.
    if let Ok(mut plugin) = load_plugin(root, scope, true) {
        plugin.enabled = is_plugin_enabled(cfg, &plugin.id);
        out.insert(plugin.id.clone(), plugin);
    }
}

fn load_skills_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<SkillDef>,
) {
    if path.is_file() {
        if path.file_name().is_some_and(|n| n == "SKILL.md") && seen.insert(path.to_path_buf()) {
            if let Some(s) = parse_skill_file(path, plugin_id, plugin_root) {
                out.push(s);
            }
        }
        return;
    }
    if !path.is_dir() {
        return;
    }
    let direct = path.join("SKILL.md");
    if direct.is_file() && seen.insert(direct.clone()) {
        if let Some(s) = parse_skill_file(&direct, plugin_id, plugin_root) {
            out.push(s);
        }
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    for sub in subdirs {
        let skill_md = sub.join("SKILL.md");
        if skill_md.is_file() && seen.insert(skill_md.clone()) {
            if let Some(s) = parse_skill_file(&skill_md, plugin_id, plugin_root) {
                out.push(s);
            }
        }
    }
}

fn parse_skill_file(path: &Path, plugin_id: &str, plugin_root: &Path) -> Option<SkillDef> {
    let raw = std::fs::read_to_string(path).ok()?;
    let (fm, body) = parse_frontmatter(&raw);
    let dir = path.parent()?.to_path_buf();
    let fallback_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = fm
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name);
    if name.is_empty() {
        return None;
    }
    let qualified_name = format!("{plugin_id}:{name}");
    let allowed_tools = fm
        .get("allowed-tools")
        .or_else(|| fm.get("allowed_tools"))
        .or_else(|| fm.get("tools"))
        .map(|s| parse_list(s))
        .unwrap_or_default();
    let user_invocable = fm
        .get("user-invocable")
        .or_else(|| fm.get("user_invocable"))
        .map(|s| parse_bool(s, true))
        .unwrap_or(true);
    let disable_model_invocation = fm
        .get("disable-model-invocation")
        .or_else(|| fm.get("disable_model_invocation"))
        .map(|s| parse_bool(s, false))
        .unwrap_or(false);

    Some(SkillDef {
        plugin_id: plugin_id.to_string(),
        name,
        qualified_name,
        description: fm.get("description").cloned().unwrap_or_default(),
        allowed_tools,
        model: fm.get("model").cloned().unwrap_or_default(),
        user_invocable,
        disable_model_invocation,
        context: fm.get("context").cloned().unwrap_or_default(),
        agent: fm.get("agent").cloned().unwrap_or_default(),
        body: expand_plugin_vars(&body, plugin_root),
        path: path.to_path_buf(),
        dir,
    })
}

fn load_commands_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<CommandDef>,
) {
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "md") && seen.insert(path.to_path_buf()) {
            if let Some(c) = parse_command_file(path, None, plugin_id, plugin_root) {
                out.push(c);
            }
        }
        return;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            let sub_name = entry
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Ok(sub_rd) = std::fs::read_dir(&entry) {
                let mut sub_files: Vec<PathBuf> = sub_rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
                    .collect();
                sub_files.sort();
                for f in sub_files {
                    if seen.insert(f.clone()) {
                        if let Some(c) =
                            parse_command_file(&f, Some(&sub_name), plugin_id, plugin_root)
                        {
                            out.push(c);
                        }
                    }
                }
            }
        } else if entry.is_file()
            && entry.extension().is_some_and(|e| e == "md")
            && seen.insert(entry.clone())
        {
            if let Some(c) = parse_command_file(&entry, None, plugin_id, plugin_root) {
                out.push(c);
            }
        }
    }
}

fn parse_command_file(
    path: &Path,
    subfolder: Option<&str>,
    plugin_id: &str,
    plugin_root: &Path,
) -> Option<CommandDef> {
    let raw = std::fs::read_to_string(path).ok()?;
    let (fm, body) = parse_frontmatter(&raw);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let default_name = match subfolder {
        Some(sub) if !sub.is_empty() && !stem.is_empty() => format!("{sub}:{stem}"),
        _ => stem,
    };
    let name = fm
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_name);
    if name.is_empty() {
        return None;
    }
    let qualified_name = format!("{plugin_id}:{name}");
    let allowed_tools = fm
        .get("allowed-tools")
        .or_else(|| fm.get("allowed_tools"))
        .or_else(|| fm.get("tools"))
        .map(|s| parse_list(s))
        .unwrap_or_default();
    let argument_hint = fm
        .get("argument-hint")
        .or_else(|| fm.get("argument_hint"))
        .cloned()
        .unwrap_or_default();
    let disable_model_invocation = fm
        .get("disable-model-invocation")
        .or_else(|| fm.get("disable_model_invocation"))
        .map(|s| parse_bool(s, false))
        .unwrap_or(false);

    Some(CommandDef {
        plugin_id: plugin_id.to_string(),
        name,
        qualified_name,
        description: fm.get("description").cloned().unwrap_or_default(),
        argument_hint,
        allowed_tools,
        model: fm.get("model").cloned().unwrap_or_default(),
        disable_model_invocation,
        body: expand_plugin_vars(&body, plugin_root),
        path: path.to_path_buf(),
    })
}

fn load_agents_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<AgentDef>,
) {
    let source = format!("plugin:{plugin_id}");
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "md") && seen.insert(path.to_path_buf()) {
            if let Some(mut a) = parse_agent_file(path, &source, Some(plugin_id)) {
                a.system_prompt = expand_plugin_vars(&a.system_prompt, plugin_root);
                out.push(a);
            }
        }
        return;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return;
    };
    let mut files = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                files.extend(
                    sub.flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md")),
                );
            }
        } else if p.is_file() && p.extension().is_some_and(|x| x == "md") {
            files.push(p);
        }
    }
    files.sort();
    for f in files {
        if seen.insert(f.clone()) {
            if let Some(mut a) = parse_agent_file(&f, &source, Some(plugin_id)) {
                a.system_prompt = expand_plugin_vars(&a.system_prompt, plugin_root);
                out.push(a);
            }
        }
    }
}

fn load_hooks_file(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    scope: PluginScope,
    out: &mut Vec<HookEntry>,
    warnings: &mut Vec<String>,
) {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("failed to read hooks {}: {e}", path.display()));
            return;
        }
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("invalid hooks JSON {}: {e}", path.display()));
            return;
        }
    };
    parse_hooks_value(&val, plugin_id, plugin_root, scope, out);
}

fn parse_hooks_value(
    val: &Value,
    plugin_id: &str,
    plugin_root: &Path,
    scope: PluginScope,
    out: &mut Vec<HookEntry>,
) {
    let events_obj = val
        .get("hooks")
        .and_then(Value::as_object)
        .or_else(|| val.as_object());
    let Some(events_obj) = events_obj else {
        return;
    };
    for (event, entries_val) in events_obj {
        let Some(entries) = entries_val.as_array() else {
            continue;
        };
        for entry in entries {
            let matcher = entry
                .get("matcher")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut cmds = Vec::new();
            if let Some(harr) = entry.get("hooks").and_then(Value::as_array) {
                for h in harr {
                    if let Some(cmd) = parse_hook_command(h, plugin_root) {
                        cmds.push(cmd);
                    }
                }
            } else if let Some(cmd) = parse_hook_command(entry, plugin_root) {
                cmds.push(cmd);
            }
            if !cmds.is_empty() {
                out.push(HookEntry {
                    plugin_id: plugin_id.to_string(),
                    plugin_root: plugin_root.to_path_buf(),
                    scope,
                    event: event.clone(),
                    matcher,
                    hooks: cmds,
                });
            }
        }
    }
}

fn parse_hook_command(val: &Value, plugin_root: &Path) -> Option<HookCommand> {
    let command = val.get("command").and_then(Value::as_str)?;
    if command.trim().is_empty() {
        return None;
    }
    let kind = val
        .get("type")
        .or_else(|| val.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("command")
        .to_string();
    let timeout_secs = val
        .get("timeout_secs")
        .or_else(|| val.get("timeoutSecs"))
        .or_else(|| val.get("timeout"))
        .and_then(Value::as_u64)
        .unwrap_or(30);
    Some(HookCommand {
        kind,
        command: expand_plugin_vars(command, plugin_root),
        timeout_secs,
    })
}

fn load_mcp_file(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    out: &mut Vec<PluginMcpServer>,
    warnings: &mut Vec<String>,
) {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("failed to read MCP config {}: {e}", path.display()));
            return;
        }
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            warnings.push(format!("invalid MCP JSON {}: {e}", path.display()));
            return;
        }
    };
    parse_mcp_value(&val, plugin_id, plugin_root, out);
}

fn parse_mcp_value(
    val: &Value,
    plugin_id: &str,
    plugin_root: &Path,
    out: &mut Vec<PluginMcpServer>,
) {
    let servers_obj = val
        .get("mcpServers")
        .and_then(Value::as_object)
        .or_else(|| val.as_object());
    let Some(servers_obj) = servers_obj else {
        return;
    };
    for (name, cfg_val) in servers_obj {
        if !cfg_val.is_object() {
            continue;
        }
        let expanded = expand_plugin_vars_in_json(cfg_val, plugin_root);
        let local = expanded.get("command").is_some() && expanded.get("url").is_none();
        out.push(PluginMcpServer {
            plugin_id: plugin_id.to_string(),
            name: name.clone(),
            source: format!("plugin:{plugin_id}"),
            config: expanded,
            local,
        });
    }
}

fn load_schemas_from(
    path: &Path,
    plugin_id: &str,
    canon_root: &Path,
    seen_paths: &mut BTreeSet<PathBuf>,
    seen_slugs: &mut BTreeSet<String>,
    out: &mut Vec<PluginSchemaDef>,
    warnings: &mut Vec<String>,
) {
    let mut files: Vec<PathBuf> = Vec::new();
    if path.is_file() {
        files.push(path.to_path_buf());
    } else if path.is_dir() {
        let Ok(rd) = std::fs::read_dir(path) else {
            return;
        };
        files = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();
    } else {
        return;
    }

    for f in files {
        let canon = match f.canonicalize() {
            Ok(c) => c,
            Err(e) => {
                warnings.push(format!("schema {} skipped: {e}", f.display()));
                continue;
            }
        };
        if !canon.starts_with(canon_root) {
            warnings.push(format!(
                "schema path escapes plugin root: {}",
                f.display()
            ));
            continue;
        }
        if !seen_paths.insert(canon.clone()) {
            continue;
        }
        let Some(slug) = f.file_stem().and_then(|s| s.to_str()).map(str::to_string) else {
            warnings.push(format!("schema {} skipped: invalid filename", f.display()));
            continue;
        };
        if let Err(e) = validate_slug(&slug) {
            warnings.push(format!("schema {} skipped: {e}", f.display()));
            continue;
        }
        let raw = match std::fs::read_to_string(&canon) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!("failed to read schema {}: {e}", f.display()));
                continue;
            }
        };
        let schema: MultiAgentSchema = match serde_json::from_str(&raw) {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("invalid schema JSON {}: {e}", f.display()));
                continue;
            }
        };
        if seen_slugs.insert(slug.clone()) {
            out.push(PluginSchemaDef {
                plugin_id: plugin_id.to_string(),
                slug,
                path: canon,
                schema,
            });
        }
    }
}

/// Replace `$1`..`$9` in `body` with corresponding positional args (empty string if out of bounds).
/// Returns `(result, any_positional_replaced)`.
fn substitute_positional_args(body: &str, args: &[String]) -> (String, bool) {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    let mut used = false;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let d = bytes[i + 1];
            if (b'1'..=b'9').contains(&d) {
                let next_is_digit = i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit();
                if !next_is_digit {
                    let idx = (d - b'1') as usize;
                    if let Some(arg) = args.get(idx) {
                        out.push_str(arg);
                    }
                    used = true;
                    i += 2;
                    continue;
                }
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, used)
}

fn collect_claude_plugin_dirs(base: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !base.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(base) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        if p.join(".claude-plugin").join("plugin.json").is_file() {
            out.push(p);
        } else {
            collect_claude_plugin_dirs(&p, max_depth - 1, out);
        }
    }
}

fn candidate_from_claude_plugin(dir: &Path, installed_dir: &Path) -> Option<ImportCandidate> {
    let raw = std::fs::read_to_string(dir.join(".claude-plugin").join("plugin.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let fallback = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(fallback);
    if name.is_empty() {
        return None;
    }
    let version = v
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = v
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let already_installed = installed_dir
        .join(sanitize_id(&name))
        .join(".feather-code")
        .join("plugin.json")
        .is_file();
    let summary = summarize_plugin_dir(dir);
    Some(ImportCandidate {
        backend: "claude".to_string(),
        name,
        version,
        description,
        source_path: dir.to_path_buf(),
        kind: "plugin".to_string(),
        summary,
        already_installed,
    })
}

fn scan_generic_plugins_dir(
    backend: &str,
    dir: &Path,
    installed_dir: &Path,
    seen: &mut BTreeSet<(String, String)>,
    out: &mut Vec<ImportCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for p in dirs {
        let fallback = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fallback.is_empty() {
            continue;
        }
        let meta = [
            p.join(".feather-code/plugin.json"),
            p.join(".claude-plugin/plugin.json"),
            p.join("plugin.json"),
        ]
        .into_iter()
        .find_map(|m| std::fs::read_to_string(m).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let name = meta
            .as_ref()
            .and_then(|v| v.get("name").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or(fallback);
        let version = meta
            .as_ref()
            .and_then(|v| v.get("version").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let description = meta
            .as_ref()
            .and_then(|v| v.get("description").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let already_installed = installed_dir
            .join(sanitize_id(&name))
            .join(".feather-code")
            .join("plugin.json")
            .is_file();
        let summary = summarize_plugin_dir(&p);
        if seen.insert((backend.to_string(), sanitize_id(&name))) {
            out.push(ImportCandidate {
                backend: backend.to_string(),
                name,
                version,
                description,
                source_path: p,
                kind: "plugin".to_string(),
                summary,
                already_installed,
            });
        }
    }
}

fn scan_single_skills_dir(
    backend: &str,
    dir: &Path,
    installed_dir: &Path,
    seen: &mut BTreeSet<(String, String)>,
    out: &mut Vec<ImportCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
        .collect();
    dirs.sort();
    for p in dirs {
        let fallback = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fallback.is_empty() {
            continue;
        }
        let fm = std::fs::read_to_string(p.join("SKILL.md"))
            .ok()
            .map(|t| parse_frontmatter(&t).0)
            .unwrap_or_default();
        let name = fm
            .get("name")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or(fallback);
        let description = fm.get("description").cloned().unwrap_or_default();
        let already_installed = installed_dir
            .join(sanitize_id(&name))
            .join(".feather-code")
            .join("plugin.json")
            .is_file();
        if seen.insert((backend.to_string(), sanitize_id(&name))) {
            out.push(ImportCandidate {
                backend: backend.to_string(),
                name,
                version: "1.0.0".to_string(),
                description,
                source_path: p,
                kind: "skill".to_string(),
                summary: "1 skill".to_string(),
                already_installed,
            });
        }
    }
}

fn count_skills_in(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| e.path().is_dir() && e.path().join("SKILL.md").is_file())
        .count()
}

fn count_md_files(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && p.extension().is_some_and(|x| x == "md") {
            count += 1;
        } else if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                count += sub
                    .flatten()
                    .filter(|se| se.path().is_file() && se.path().extension().is_some_and(|x| x == "md"))
                    .count();
            }
        }
    }
    count
}

fn summarize_plugin_dir(dir: &Path) -> String {
    let mut parts = Vec::new();
    let s = count_skills_in(&dir.join("skills"));
    if s > 0 {
        parts.push(format!("{s} skills"));
    }
    let c = count_md_files(&dir.join("commands"));
    if c > 0 {
        parts.push(format!("{c} commands"));
    }
    let a = count_md_files(&dir.join("agents"));
    if a > 0 {
        parts.push(format!("{a} agents"));
    }
    if dir.join("hooks/hooks.json").is_file() {
        parts.push("hooks".to_string());
    }
    if dir.join(".mcp.json").is_file() {
        parts.push("mcp".to_string());
    }
    parts.join(", ")
}

fn build_imported_manifest(cand: &ImportCandidate, id: &str) -> Value {
    let source_manifest = [
        cand.source_path.join(".claude-plugin/plugin.json"),
        cand.source_path.join(".feather-code/plugin.json"),
        cand.source_path.join("gemini-extension.json"),
        cand.source_path.join("plugin.json"),
    ]
    .into_iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .and_then(|t| serde_json::from_str::<Value>(&t).ok());

    let mut map = Map::new();
    map.insert("name".into(), json!(id));
    let version = source_manifest
        .as_ref()
        .and_then(|v| v.get("version").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(if cand.version.is_empty() {
            "1.0.0"
        } else {
            cand.version.as_str()
        });
    map.insert("version".into(), json!(version));

    let description = source_manifest
        .as_ref()
        .and_then(|v| v.get("description").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(cand.description.as_str());
    if !description.is_empty() {
        map.insert("description".into(), json!(description));
    }

    if let Some(src) = source_manifest.as_ref().and_then(Value::as_object) {
        for key in [
            "author",
            "license",
            "homepage",
            "repository",
            "skills",
            "commands",
            "agents",
            "hooks",
            "mcpServers",
            "schemas",
        ] {
            if let Some(v) = src.get(key) {
                map.insert(key.to_string(), v.clone());
            }
        }
    }

    Value::Object(map)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
    let rd = std::fs::read_dir(src)
        .map_err(|e| format!("failed to read {}: {e}", src.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else if p.is_file() {
            std::fs::copy(&p, &target)
                .map_err(|e| format!("failed to copy {} -> {}: {e}", p.display(), target.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "feather-plugins-test-{}-{}-{}",
            std::process::id(),
            n,
            label
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn load_plugin_with_custom_paths_vars_and_traversal_rejection() {
        let root = temp_dir("load");
        write_file(
            &root.join(".feather-code/plugin.json"),
            r#"{
                "name": "Demo Plugin",
                "version": "1.2.3",
                "description": "A demo plugin",
                "author": {"name": "Ada", "email": "ada@example.com"},
                "skills": ["extra-skills", "../outside-skills"],
                "commands": ["commands", "/etc/passwd"],
                "agents": "agents"
            }"#,
        );
        write_file(
            &root.join("skills/lint/SKILL.md"),
            "---\nname: lint\ndescription: Run linter\nallowed-tools: [Bash, Read]\n---\nRun ${FEATHER_PLUGIN_ROOT}/bin/lint",
        );
        write_file(
            &root.join("extra-skills/audit/SKILL.md"),
            "---\ndescription: Security audit\nuser-invocable: false\n---\nAudit ${CLAUDE_PLUGIN_ROOT}",
        );
        write_file(
            &root.join("commands/review.md"),
            "---\ndescription: Review code\nmodel: opus\n---\nReview $1 and $2 using ${FEATHER_PLUGIN_ROOT}",
        );
        write_file(
            &root.join("agents/sec.md"),
            "---\nname: sec\ndescription: Security reviewer\ntools: [Read, Grep]\n---\nCheck ${CLAUDE_PLUGIN_ROOT}",
        );
        write_file(
            &root.join("hooks/hooks.json"),
            r#"{
                "hooks": {
                    "PreToolUse": [
                        {
                            "matcher": "Bash",
                            "hooks": [
                                {"type": "command", "command": "${FEATHER_PLUGIN_ROOT}/hooks/check.sh", "timeout": 15}
                            ]
                        }
                    ]
                }
            }"#,
        );
        write_file(
            &root.join(".mcp.json"),
            r#"{
                "mcpServers": {
                    "demo-srv": {
                        "command": "${CLAUDE_PLUGIN_ROOT}/bin/srv",
                        "args": ["--root", "${FEATHER_PLUGIN_ROOT}"]
                    }
                }
            }"#,
        );

        let p = load_plugin(&root, PluginScope::Project, true).unwrap();
        let canon = root.canonicalize().unwrap();
        let canon_str = canon.to_string_lossy().to_string();

        assert_eq!(p.id, "demo-plugin");
        assert_eq!(p.manifest.author, "Ada <ada@example.com>");
        // Two invalid paths (`../outside-skills` and `/etc/passwd`) must be rejected with warnings
        assert_eq!(p.warnings.len(), 2, "warnings: {:?}", p.warnings);

        assert_eq!(p.skills.len(), 2);
        let lint = p.skills.iter().find(|s| s.name == "lint").unwrap();
        assert_eq!(lint.qualified_name, "demo-plugin:lint");
        assert!(lint.user_invocable);
        assert!(lint.body.contains(&format!("{canon_str}/bin/lint")));

        let audit = p.skills.iter().find(|s| s.name == "audit").unwrap();
        assert!(!audit.user_invocable);
        assert!(audit.body.contains(&canon_str));

        assert_eq!(p.commands.len(), 1);
        assert_eq!(p.commands[0].qualified_name, "demo-plugin:review");
        assert!(p.commands[0].body.contains(&canon_str));

        assert_eq!(p.agents.len(), 1);
        assert_eq!(p.agents[0].qualified_name, "demo-plugin:sec");
        assert!(p.agents[0].system_prompt.contains(&canon_str));

        assert_eq!(p.hooks.len(), 1);
        assert_eq!(p.hooks[0].event, "PreToolUse");
        assert_eq!(p.hooks[0].hooks[0].timeout_secs, 15);
        assert_eq!(
            p.hooks[0].hooks[0].command,
            format!("{canon_str}/hooks/check.sh")
        );

        assert_eq!(p.mcp_servers.len(), 1);
        assert!(p.mcp_servers[0].local);
        assert_eq!(
            p.mcp_servers[0].config["command"],
            json!(format!("{canon_str}/bin/srv"))
        );
        assert_eq!(
            p.mcp_servers[0].config["args"][1],
            json!(canon_str)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn slash_command_and_skill_expansion() {
        let root = temp_dir("expand");
        write_file(
            &root.join(".feather-code/plugin.json"),
            r#"{"name": "kit", "version": "1.0.0"}"#,
        );
        write_file(
            &root.join("commands/diff.md"),
            "---\nmodel: sonnet\n---\nCompare $1 against $2.",
        );
        write_file(
            &root.join("commands/explain.md"),
            "---\ndescription: Explain code\n---\nExplain: $ARGUMENTS",
        );
        write_file(
            &root.join("skills/summarize/SKILL.md"),
            "---\nname: summarize\ndescription: Summarize files\n---\nSummarize the target.",
        );

        let p = load_plugin(&root, PluginScope::User, true).unwrap();
        let reg = PluginRegistry { plugins: vec![p] };

        // Positional args with quoted argument
        let exp1 = reg
            .expand_slash_prompt("/kit:diff \"src/a b.rs\" src/c.rs")
            .unwrap();
        assert_eq!(exp1.text, "Compare src/a b.rs against src/c.rs.");
        assert_eq!(exp1.display_note, "/kit:diff");
        assert_eq!(exp1.model_hint.as_deref(), Some("sonnet"));

        // $ARGUMENTS substitution via unambiguous short name
        let exp2 = reg.expand_slash_prompt("/explain src/main.rs --brief").unwrap();
        assert_eq!(exp2.text, "Explain: src/main.rs --brief");

        // Skill without $ARGUMENTS appends User arguments
        let exp3 = reg.expand_slash_prompt("/summarize README.md").unwrap();
        assert_eq!(
            exp3.text,
            "Summarize the target.\n\nUser arguments: README.md"
        );

        // Skill catalog contains model-invocable skill
        let catalog = reg.format_skill_catalog().unwrap();
        assert!(catalog.contains("<available_skills>"));
        assert!(catalog.contains("kit:summarize"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn precedence_project_over_custom_over_user() {
        let base = temp_dir("prec");
        let custom_dir = base.join("custom-plugins");
        let proj_dir = base.join("workspace/sub");
        std::fs::create_dir_all(&proj_dir).unwrap();

        // Custom plugin "shared"
        write_file(
            &custom_dir.join("shared/.feather-code/plugin.json"),
            r#"{"name": "shared", "version": "1.0.0", "description": "from custom"}"#,
        );
        // Project plugin "shared" in parent workspace
        write_file(
            &base.join("workspace/.feather-code/plugins/shared/.feather-code/plugin.json"),
            r#"{"name": "shared", "version": "2.0.0", "description": "from parent project"}"#,
        );
        // Project plugin "shared" in nearest sub directory
        write_file(
            &proj_dir.join(".feather-code/plugins/shared/.feather-code/plugin.json"),
            r#"{"name": "shared", "version": "3.0.0", "description": "from nearest project"}"#,
        );
        // Custom-only plugin "only-custom"
        write_file(
            &custom_dir.join("only-custom/.feather-code/plugin.json"),
            r#"{"name": "only-custom", "version": "1.0.0"}"#,
        );

        let mut cfg = json!({});
        add_plugin_dir(&mut cfg, custom_dir.to_str().unwrap()).unwrap();
        set_plugin_enabled(&mut cfg, "only-custom", false);

        let reg = PluginRegistry::discover(proj_dir.to_str().unwrap(), &cfg);
        let shared = reg.plugins.iter().find(|p| p.id == "shared").unwrap();
        assert_eq!(shared.scope, PluginScope::Project);
        assert_eq!(shared.manifest.version, "3.0.0");
        assert!(shared.enabled);

        let only_custom = reg.plugins.iter().find(|p| p.id == "only-custom").unwrap();
        assert_eq!(only_custom.scope, PluginScope::Custom);
        assert!(!only_custom.enabled);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn import_claude_plugin_into_native_layout() {
        let base = temp_dir("import");
        let src = base.join("claude-src");
        let dest = base.join("native-plugins");

        write_file(
            &src.join(".claude-plugin/plugin.json"),
            r#"{"name": "my-claude-ext", "version": "0.9.0", "description": "Imported from Claude"}"#,
        );
        write_file(
            &src.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: Helps out\n---\nUse ${CLAUDE_PLUGIN_ROOT}/data.txt",
        );
        write_file(&src.join("skills/helper/data.txt"), "reference data");
        write_file(
            &src.join("commands/hello.md"),
            "---\ndescription: Say hi\n---\nHello $ARGUMENTS",
        );
        write_file(
            &src.join(".mcp.json"),
            r#"{"mcpServers": {"ext-mcp": {"command": "${CLAUDE_PLUGIN_ROOT}/srv"}}}"#,
        );

        let cand = ImportCandidate {
            backend: "claude".to_string(),
            name: "my-claude-ext".to_string(),
            version: "0.9.0".to_string(),
            description: "Imported from Claude".to_string(),
            source_path: src.clone(),
            kind: "plugin".to_string(),
            summary: "1 skills, 1 commands, mcp".to_string(),
            already_installed: false,
        };

        let installed = import_candidate_into(&cand, &dest).unwrap();
        assert!(installed.join(".feather-code/plugin.json").is_file());
        assert!(installed.join("skills/helper/data.txt").is_file());

        let loaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(loaded.id, "my-claude-ext");
        assert_eq!(loaded.manifest.version, "0.9.0");
        assert_eq!(loaded.skills.len(), 1);
        assert_eq!(loaded.commands.len(), 1);
        assert_eq!(loaded.mcp_servers.len(), 1);
        assert!(loaded.skills[0]
            .body
            .contains(&installed.canonicalize().unwrap().to_string_lossy().as_ref()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn config_helpers_roundtrip() {
        let mut cfg = json!({});
        assert!(is_plugin_enabled(&cfg, "alpha"));
        set_plugin_enabled(&mut cfg, "alpha", false);
        assert!(!is_plugin_enabled(&cfg, "alpha"));
        set_plugin_enabled(&mut cfg, "alpha", true);
        assert!(is_plugin_enabled(&cfg, "alpha"));

        let d = temp_dir("cfgdir");
        let added = add_plugin_dir(&mut cfg, d.to_str().unwrap()).unwrap();
        assert!(!added.is_empty());
        assert_eq!(cfg["plugins"]["dirs"].as_array().unwrap().len(), 1);
        remove_plugin_dir(&mut cfg, d.to_str().unwrap());
        assert_eq!(cfg["plugins"]["dirs"].as_array().unwrap().len(), 0);

        assert!(!is_project_trusted(&cfg, d.to_str().unwrap()));
        trust_project(&mut cfg, d.to_str().unwrap());
        assert!(is_project_trusted(&cfg, d.to_str().unwrap()));

        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn load_plugin_schemas_with_traversal_and_malformed_json_guards() {
        let root = temp_dir("schemas");
        write_file(
            &root.join(".feather-code/plugin.json"),
            r#"{
                "name": "schema-kit",
                "version": "1.0.0",
                "schemas": ["extra-schemas/custom.json", "../outside.json", "/etc/passwd"]
            }"#,
        );
        write_file(
            &root.join("schemas/squad.json"),
            r#"{
                "name": "Squad",
                "max_depth": 2,
                "concurrent_cap_enabled": true,
                "concurrent_cap": 4,
                "session_limit": 8,
                "workers": [{"id": "w1", "inherit_parent": true}]
            }"#,
        );
        write_file(
            &root.join("schemas/broken.json"),
            r#"{ not valid json"#,
        );
        write_file(
            &root.join("schemas/bad..slug.json"),
            r#"{"name": "Bad", "workers": [{"id": "w1", "inherit_parent": true}]}"#,
        );
        write_file(
            &root.join("extra-schemas/custom.json"),
            r#"{
                "name": "Custom",
                "workers": [{"id": "c1", "inherit_parent": true}]
            }"#,
        );

        let p = load_plugin(&root, PluginScope::Project, true).unwrap();
        assert_eq!(p.schemas.len(), 2);
        assert_eq!(p.schemas[0].slug, "squad");
        assert_eq!(p.schemas[0].schema.name, "Squad");
        assert_eq!(p.schemas[1].slug, "custom");
        assert_eq!(p.schemas[1].schema.name, "Custom");
        // 2 traversal rejections + 1 malformed JSON + 1 invalid slug = 4 warnings
        assert_eq!(p.warnings.len(), 4, "warnings: {:?}", p.warnings);

        let reg = PluginRegistry {
            plugins: vec![p.clone()],
        };
        assert_eq!(reg.schemas().len(), 2);

        let mut disabled = p;
        disabled.enabled = false;
        let reg_disabled = PluginRegistry {
            plugins: vec![disabled],
        };
        assert!(reg_disabled.schemas().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_checks_direct_project_plugin_manifest() {
        let base = temp_dir("direct-proj");
        let sub = base.join("nested/sub");
        std::fs::create_dir_all(&sub).unwrap();
        write_file(
            &base.join(".feather-code/plugin.json"),
            r#"{"name": "direct-repo-plugin", "version": "1.0.0"}"#,
        );
        write_file(
            &base.join("schemas/direct.json"),
            r#"{"name": "Direct", "workers": [{"id": "w1", "inherit_parent": true}]}"#,
        );

        let reg = PluginRegistry::discover(sub.to_str().unwrap(), &json!({}));
        let found = reg
            .plugins
            .iter()
            .find(|p| p.id == "direct-repo-plugin")
            .expect("should discover direct .feather-code/plugin.json");
        assert_eq!(found.scope, PluginScope::Project);
        assert_eq!(found.schemas.len(), 1);
        assert_eq!(found.schemas[0].slug, "direct");

        let _ = std::fs::remove_dir_all(&base);
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn validate_git_url_accepts_and_rejects_correctly() {
        for ok in [
            "https://github.com/org/repo.git",
            "http://example.com/plugin.git",
            "ssh://git@github.com/org/repo.git",
            "git://example.com/plugin.git",
            "file:///tmp/repo.git",
            "git@github.com:org/repo.git",
        ] {
            assert!(validate_git_url(ok).is_ok(), "expected ok for {ok}");
        }
        for bad in [
            "",
            "   ",
            "--upload-pack=touch /tmp/pwn",
            "-c core.sshCommand=evil",
            "https://example.com/a\0b",
            "https://example.com/a\nb",
            "https://",
            "https:///no-host",
            "not a valid url",
        ] {
            assert!(validate_git_url(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn git_install_and_update_against_local_bare_repos() {
        let base = temp_dir("git-ops");
        let work = base.join("work");
        let bare = base.join("bare.git");
        let dest = base.join("installed");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        run_git(&bare, &["init", "--bare"]);
        run_git(&work, &["init"]);
        write_file(
            &work.join(".feather-code/plugin.json"),
            r#"{"name": "git-pack", "version": "1.0.0"}"#,
        );
        write_file(
            &work.join("schemas/pack.json"),
            r#"{"name": "Pack Schema", "workers": [{"id": "w1", "inherit_parent": true}]}"#,
        );
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "initial"]);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_git(&work, &["push", "origin", "HEAD"]);

        let file_url = format!("file://{}", bare.display());
        let installed = install_plugin_from_git(&file_url, &dest).unwrap();
        assert_eq!(installed.file_name().unwrap(), "git-pack");
        let loaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(loaded.schemas.len(), 1);
        assert_eq!(loaded.schemas[0].slug, "pack");

        // Duplicate install fails cleanly
        assert!(install_plugin_from_git(&file_url, &dest).is_err());

        // Update when up-to-date
        let status1 = update_git_plugin(&installed, &dest).unwrap();
        assert_eq!(status1, "Already up to date");

        // Push new commit and update
        write_file(
            &work.join(".feather-code/plugin.json"),
            r#"{"name": "git-pack", "version": "1.1.0"}"#,
        );
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "bump version"]);
        run_git(&work, &["push", "origin", "HEAD"]);

        let status2 = update_git_plugin(&installed, &dest).unwrap();
        assert!(status2.starts_with("Updated ("), "status2: {status2}");
        let reloaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(reloaded.manifest.version, "1.1.0");

        // Update outside allowed_base fails
        assert!(update_git_plugin(&work, &dest).is_err());

        // Claude-layout git repo imports cleanly
        let claude_work = base.join("claude-work");
        let claude_bare = base.join("claude-bare.git");
        std::fs::create_dir_all(&claude_work).unwrap();
        std::fs::create_dir_all(&claude_bare).unwrap();
        run_git(&claude_bare, &["init", "--bare"]);
        run_git(&claude_work, &["init"]);
        write_file(
            &claude_work.join(".claude-plugin/plugin.json"),
            r#"{"name": "claude-git", "version": "0.2.0"}"#,
        );
        write_file(
            &claude_work.join("commands/hi.md"),
            "---\ndescription: Hi\n---\nHello",
        );
        run_git(&claude_work, &["add", "."]);
        run_git(&claude_work, &["commit", "-m", "init claude"]);
        run_git(
            &claude_work,
            &["remote", "add", "origin", claude_bare.to_str().unwrap()],
        );
        run_git(&claude_work, &["push", "origin", "HEAD"]);

        let claude_inst =
            install_plugin_from_git(&format!("file://{}", claude_bare.display()), &dest).unwrap();
        let claude_loaded = load_plugin(&claude_inst, PluginScope::User, true).unwrap();
        assert_eq!(claude_loaded.id, "claude-git");
        assert_eq!(claude_loaded.commands.len(), 1);

        // Invalid repo without manifest fails and cleans up temp staging dir
        let bad_work = base.join("bad-work");
        let bad_bare = base.join("bad-bare.git");
        std::fs::create_dir_all(&bad_work).unwrap();
        std::fs::create_dir_all(&bad_bare).unwrap();
        run_git(&bad_bare, &["init", "--bare"]);
        run_git(&bad_work, &["init"]);
        write_file(&bad_work.join("README.md"), "not a plugin");
        run_git(&bad_work, &["add", "."]);
        run_git(&bad_work, &["commit", "-m", "empty"]);
        run_git(
            &bad_work,
            &["remote", "add", "origin", bad_bare.to_str().unwrap()],
        );
        run_git(&bad_work, &["push", "origin", "HEAD"]);

        assert!(install_plugin_from_git(&format!("file://{}", bad_bare.display()), &dest).is_err());
        let leftover_tmps: Vec<_> = std::fs::read_dir(&dest)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftover_tmps.is_empty(), "temp staging dirs leaked: {leftover_tmps:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bundled_teamwork_plugin_on_disk_is_valid() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let teamwork_root = repo_root.join(".feather-code/plugins/teamwork");
        assert!(teamwork_root.join(".feather-code/plugin.json").is_file());
        assert!(teamwork_root.join("hooks/hooks.json").is_file());

        let plugin = load_plugin(&teamwork_root, PluginScope::Project, true)
            .expect("bundled teamwork plugin should load");
        assert_eq!(plugin.id, "teamwork");
        assert!(
            plugin.warnings.is_empty(),
            "unexpected teamwork plugin warnings: {:?}",
            plugin.warnings
        );

        assert_eq!(plugin.commands.len(), 1);
        assert_eq!(plugin.commands[0].qualified_name, "teamwork:teamwork");

        assert_eq!(plugin.skills.len(), 1);
        assert_eq!(
            plugin.skills[0].qualified_name,
            "teamwork:teamwork-workflow"
        );

        let agent_names: BTreeSet<&str> =
            plugin.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            agent_names,
            BTreeSet::from(["challenger", "implementer", "interviewer", "reviewer"])
        );
        let interviewer = plugin
            .agents
            .iter()
            .find(|a| a.name == "interviewer")
            .unwrap();
        assert!(
            interviewer.system_prompt.contains("ask_user_interview"),
            "interviewer.md must document ask_user_interview"
        );
        assert!(
            interviewer.system_prompt.contains("--orch-ctl interview"),
            "interviewer.md must document --orch-ctl interview"
        );

        assert_eq!(plugin.schemas.len(), 1);
        let ts = &plugin.schemas[0];
        assert_eq!(ts.slug, "teamwork");
        assert_eq!(ts.schema.name, "Teamwork");
        assert_eq!(ts.schema.max_depth, 2);
        assert!(ts.schema.concurrent_cap_enabled);
        assert_eq!(ts.schema.concurrent_cap, 6);
        assert_eq!(ts.schema.session_limit, 16);
        assert_eq!(ts.schema.workers.len(), 4);
        let impl_slot = ts
            .schema
            .workers
            .iter()
            .find(|w| w.id == "implementer")
            .unwrap();
        assert!(impl_slot.worktree_isolation);
        assert_eq!(impl_slot.agent_def.as_deref(), Some("teamwork:implementer"));

        // Also discoverable from repo root via PluginRegistry::discover
        let reg = PluginRegistry::discover(repo_root.to_str().unwrap(), &json!({}));
        assert!(reg.schemas().iter().any(|s| s.slug == "teamwork"));
    }
}
