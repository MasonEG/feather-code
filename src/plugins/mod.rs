//! Native plugin system for feather-code: discovery, validation, prompt expansion,
//! skill catalog generation, configuration helpers, and backend plugin importing.

use crate::agents::{
    parse_agent_text, parse_bool, parse_frontmatter, parse_list, scan_standalone_defs, AgentDef,
};
use crate::backends::home;
use crate::orchestrator_schema::{cap_modes, check_loaded, validate_slug, MultiAgentSchema};
pub use crate::trust::is_project_trusted;
use crate::trust::{is_inside, read_inside};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod builtin;
mod commands;
mod components;
mod config;
mod import;
mod install;
mod manifest;
mod registry;
#[cfg(test)]
mod tests_support;
mod types;

use crate::util::expand_tilde;
use builtin::builtin_plugins;
use components::{
    load_agents_from, load_commands_from, load_hooks_file, load_mcp_file, load_schemas_from,
    load_skills_from, parse_command_text, parse_hooks_value, parse_mcp_value, parse_skill_text,
};
pub use config::{
    add_plugin_dir, is_plugin_enabled, registered_dir_of, remove_plugin_dir, set_plugin_enabled,
    user_plugins_dir,
};
pub use import::{scan_importable, scan_importable_from_folder, stage_candidate};
pub use install::{
    apply_plugin_update, fetch_plugin_update, stage_plugin_from_git, validate_git_url,
    PluginUpdate, StagedPlugin,
};
use install::{refuse_existing, TempDirGuard};
pub use manifest::load_plugin;
use manifest::{
    expand_plugin_vars, expand_plugin_vars_in_json, normalize_for_containment, sanitize_id,
};
pub(crate) use manifest::{extract_path_list, resolve_inside_root};
pub use registry::project_plugins_in;
pub use types::{
    CommandDef, ExpandedPrompt, HookCommand, HookEntry, ImportCandidate, Plugin, PluginManifest,
    PluginMcpServer, PluginRegistry, PluginSchemaDef, PluginScope, SkillDef, SlashTarget,
};
