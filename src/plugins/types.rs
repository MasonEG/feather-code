//! The data types of plugins, their components and the registry.
use super::*;

/// Where a plugin was discovered from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginScope {
    Project,
    #[default]
    User,
    Custom,
    /// Compiled into the app.
    Builtin,
}

impl PluginScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginScope::Project => "project",
            PluginScope::User => "user",
            PluginScope::Custom => "custom",
            PluginScope::Builtin => "built-in",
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
    /// The project content the user accepted; a project's hook runs only while that is still what is there.
    #[serde(skip)]
    pub checked: Option<std::sync::Arc<crate::trust::Snapshot>>,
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
    /// Project content the user has not accepted: listed, never used.
    #[serde(default)]
    pub untrusted: bool,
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
    /// Whether project content as a whole (see `trust.rs`) may be used.
    pub project_trusted: bool,
    /// What was accepted, if so. Project content read later has to be part of it.
    pub project_files: Option<std::sync::Arc<crate::trust::Snapshot>>,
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
