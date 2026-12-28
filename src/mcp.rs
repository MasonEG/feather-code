//! Local MCP servers. Claude Code starts its own copy of every stdio server for every session; with "shared" on, a
//! server runs once behind `mcp-share` (see mcp/) and every session talks to that one copy.

use crate::backends::home;
use crate::platform::RealPath;
use serde_json::{json, Map, Value};

/// mcp-share, next to our own binary first, then a development build, then $PATH.
pub fn mcp_share_path() -> Option<String> {
    let mut c = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            c.push(d.join("mcp-share"));
        }
    }
    let dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("mcp/mcp-share/target/release/mcp-share");
    c.push(dev);
    if let Some(p) = c.into_iter().find(|p| p.is_file()) {
        return Some(p.real_path().unwrap_or(p).to_string_lossy().into());
    }
    crate::backends::find_program("", "mcp-share", &[])
}

/// Merge MCP servers from `~/.claude.json`, plugins in use in `registry`, and
/// `~/.claude/plugins/synced` as fallback.
/// Returns `{name: {source, config, local, plugin_id?}}`.
pub fn scan_with_plugins(registry: &crate::plugins::PluginRegistry) -> Value {
    let h = home();
    let mut out = Map::new();
    let mut add = |name: String,
                   source: String,
                   mut cfg: Value,
                   root: Option<&std::path::Path>,
                   plugin_id: Option<String>| {
        if let Some(r) = root {
            let rs = r.to_string_lossy().to_string();
            let s = serde_json::to_string(&cfg)
                .unwrap_or_default()
                .replace("${CLAUDE_PLUGIN_ROOT}", &rs)
                .replace("${FEATHER_PLUGIN_ROOT}", &rs);
            cfg = serde_json::from_str(&s).unwrap_or(cfg);
        }
        let local = cfg.get("command").is_some() && cfg.get("url").is_none();
        let mut entry = json!({"source": source, "config": cfg, "local": local});
        if let Some(pid) = plugin_id {
            entry["plugin_id"] = json!(pid);
        }
        // Keep the first copy of each name; versioned plugin folders repeat the same servers.
        out.entry(name).or_insert(entry);
    };

    if let Ok(t) = std::fs::read_to_string(h.join(".claude.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&t) {
            if let Some(m) = v["mcpServers"].as_object() {
                for (k, c) in m {
                    add(k.clone(), "~/.claude.json".into(), c.clone(), None, None);
                }
            }
        }
    }

    for srv in registry.mcp_servers() {
        add(
            srv.name.clone(),
            srv.source.clone(),
            srv.config.clone(),
            None,
            Some(srv.plugin_id.clone()),
        );
    }

    let mut dirs = Vec::new();
    if let Ok(rd) = std::fs::read_dir(h.join(".claude/plugins/synced")) {
        for org in rd.flatten() {
            if let Ok(rd2) = std::fs::read_dir(org.path()) {
                dirs.extend(rd2.flatten().map(|e| e.path()));
            }
        }
    }
    dirs.sort();
    for d in dirs {
        let Ok(t) = std::fs::read_to_string(d.join(".mcp.json")) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&t) else {
            continue;
        };
        let plugin = std::fs::read_to_string(d.join(".claude-plugin/plugin.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|p| p["name"].as_str().map(String::from))
            .unwrap_or_else(|| d.file_name().unwrap().to_string_lossy().into());
        if let Some(m) = v["mcpServers"].as_object() {
            for (k, c) in m {
                add(
                    k.clone(),
                    format!("plugin {plugin}"),
                    c.clone(),
                    Some(&d),
                    None,
                );
            }
        }
    }
    Value::Object(out)
}

fn mentions(v: &Value, what: &str) -> bool {
    match v {
        Value::String(s) => s.contains(what),
        Value::Array(a) => a.iter().any(|v| mentions(v, what)),
        Value::Object(o) => o.values().any(|v| mentions(v, what)),
        _ => false,
    }
}

/// Whether a saved entry is a plugin's server rather than one of the user's own. Entries saved before `plugin_id`
/// was recorded are recognized by what they run.
pub fn is_plugin_entry(
    registry: &crate::plugins::PluginRegistry,
    name: &str,
    entry: &Value,
) -> bool {
    entry["plugin_id"].as_str().is_some()
        || mentions(
            &entry["config"],
            &crate::plugins::user_plugins_dir().to_string_lossy(),
        )
        || registry
            .plugins
            .iter()
            .flat_map(|p| &p.mcp_servers)
            .any(|s| s.name == name && s.config == entry["config"])
}

/// A plugin server's configuration, plus the environment that keeps a project's server from writing into its own folder,
/// which would end the project's trust.
fn live_config(
    registry: &crate::plugins::PluginRegistry,
    srv: &crate::plugins::PluginMcpServer,
) -> Value {
    let mut config = srv.config.clone();
    let owner = registry
        .enabled_plugins()
        .into_iter()
        .find(|p| p.id == srv.plugin_id);
    let owner = owner.filter(|p| {
        srv.local && config.is_object() && p.scope == crate::plugins::PluginScope::Project
    });
    if let Some(p) = owner {
        if config["env"].is_null() {
            config["env"] = json!({});
        }
        if let Some(env) = config["env"].as_object_mut() {
            for (k, v) in crate::hooks::plugin_env(p.scope, &p.id, &p.root) {
                env.entry(k).or_insert(v.into());
            }
        }
    }
    config
}

/// Combines the user's enabled servers from `cfg["mcp"]` (when `cfg["mcp_enabled"] == true`)
/// with those of the plugins in use. For a plugin's server `cfg["mcp"][name]` only holds choices
/// (disabled/shared); what runs always comes from the plugin itself, so a removed, disabled or
/// updated plugin leaves nothing behind.
pub fn merged_servers_for_session(registry: &crate::plugins::PluginRegistry, cfg: &Value) -> Value {
    let mut out = Map::new();
    let user_mcp = cfg.get("mcp").and_then(Value::as_object);

    if cfg["mcp_enabled"].as_bool() == Some(true) {
        for (name, entry) in user_mcp.into_iter().flatten() {
            if entry["enabled"].as_bool() == Some(true) && !is_plugin_entry(registry, name, entry) {
                out.insert(name.clone(), entry.clone());
            }
        }
    }

    for srv in registry.mcp_servers() {
        let choice = user_mcp
            .and_then(|m| m.get(&srv.name))
            .unwrap_or(&Value::Null);
        if choice["enabled"].as_bool() == Some(false) {
            continue;
        }
        out.entry(srv.name.clone()).or_insert_with(|| {
            json!({
                "enabled": true,
                "api": choice["api"] == true,
                "shared": choice["shared"].as_bool().unwrap_or(false),
                "config": live_config(registry, srv),
                "plugin_id": srv.plugin_id,
            })
        });
    }

    Value::Object(out)
}

fn resolve_server_config(name: &str, s: &Value, share: Option<&str>) -> Value {
    let mut cfg = s["config"].clone();
    for k in ["title", "description"] {
        cfg.as_object_mut().map(|o| o.remove(k));
    }
    if s["shared"].as_bool() == Some(true) && cfg.get("command").is_some() {
        if let Some(share) = share {
            let mut args = vec![json!("--name"), json!(name)];
            for e in map_to_kv_array(cfg.get("env")) {
                if let Some(key) = e["name"].as_str() {
                    args.extend([json!("--key-env"), json!(key)]);
                }
            }
            args.push(json!("--"));
            args.push(cfg["command"].clone());
            args.extend(cfg["args"].as_array().cloned().unwrap_or_default());
            cfg["command"] = json!(share);
            cfg["args"] = Value::Array(args);
        }
    }
    cfg
}

fn map_to_kv_array(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, val)| {
                let s = val
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| val.to_string());
                json!({"name": k, "value": s})
            })
            .collect(),
        Some(Value::Array(arr)) => arr.clone(),
        _ => Vec::new(),
    }
}

/// Converts enabled servers into ACP `session/new` `mcpServers` JSON entries.
pub fn to_acp_mcp_servers(servers: &Value) -> Vec<Value> {
    let Some(obj) = servers.as_object() else {
        return Vec::new();
    };
    let share = mcp_share_path();
    let mut out = Vec::new();
    for (name, s) in obj {
        if s["enabled"].as_bool() != Some(true) {
            continue;
        }
        let cfg = resolve_server_config(name, s, share.as_deref());
        if let Some(cmd) = cfg.get("command").and_then(Value::as_str) {
            let args = cfg
                .get("args")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let env = map_to_kv_array(cfg.get("env"));
            let mut entry = json!({
                "name": name,
                "command": cmd,
                "args": args,
            });
            if !env.is_empty() {
                entry["env"] = Value::Array(env);
            }
            out.push(entry);
        } else if let Some(url) = cfg.get("url").and_then(Value::as_str) {
            let headers = map_to_kv_array(cfg.get("headers"));
            out.push(json!({
                "name": name,
                "type": "http",
                "url": url,
                "headers": headers,
            }));
        }
    }
    out
}

/// A server key usable by tool policies and Codex dotted command-line overrides.
pub fn tool_component(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Apply the agent's explicit server selection before adding internal tools.
pub fn select_servers(servers: &mut Value, agent: Option<&crate::agents::AgentDef>) {
    if let Some(a) = agent.filter(|a| !a.mcp_servers.is_empty()) {
        if let Some(map) = servers.as_object_mut() {
            map.retain(|name, _| a.mcp_servers.contains(name));
        }
    }
}
pub fn api_servers(servers: &Value) -> Vec<Value> {
    let mut selected = servers.clone();
    if let Some(map) = selected.as_object_mut() {
        map.retain(|_, s| s["api"] == true);
    }
    to_acp_mcp_servers(&selected)
}

/// Builds the `feather-orchestrator` MCP server entry in the `merged_servers_for_session` schema.
pub fn orchestrator_mcp_entry(
    exe_path: &str,
    sock_path: &str,
    depth: usize,
    parent_id: Option<&str>,
) -> (String, Value) {
    let mut env = Map::new();
    env.insert("FEATHER_ORCH_SOCK".into(), json!(sock_path));
    env.insert("FEATHER_ORCH_DEPTH".into(), json!(depth.to_string()));
    if let Some(pid) = parent_id.filter(|s| !s.is_empty()) {
        env.insert("FEATHER_ORCH_PARENT_ID".into(), json!(pid));
    }
    (
        "feather-orchestrator".to_string(),
        json!({
            "enabled": true,
            "shared": false,
            "config": {
                "command": exe_path,
                "args": ["--orch-mcp"],
                "env": Value::Object(env),
            }
        }),
    )
}

const GENERATED: &str = "mcp.generated.";

/// Writes the `--mcp-config` file of one Claude session, `mcp.generated.p<pid>-<key>.json`, and clears out what other
/// runs of the app left behind. servers = {name: {enabled, shared, config}}. Returns the file's path; the session has
/// to pass it to [`remove_generated`] when it ends, since it may hold secrets.
pub fn write_generated(
    servers: &Value,
    dir: &std::path::Path,
    key: &str,
) -> Result<String, String> {
    remove_stale(dir);
    let key: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let own = format!("p{}-", std::process::id());
    write_named(
        servers,
        dir,
        &format!(
            "{GENERATED}{own}{}.json",
            key.strip_prefix(&own).unwrap_or(&key)
        ),
    )
}

/// Deletes a file made by [`write_generated`]; any other path is left alone.
pub fn remove_generated(path: &str) {
    let p = std::path::Path::new(path);
    if p.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(GENERATED))
    {
        let _ = std::fs::remove_file(p);
    }
}

/// Deletes files of app instances that are gone, and those of older versions, which had no pid in the name.
pub fn remove_stale(dir: &std::path::Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(GENERATED).filter(|r| r.ends_with("json")) else {
            continue;
        };
        let pid = rest
            .strip_prefix('p')
            .and_then(|r| r.split('-').next())
            .and_then(|p| p.parse::<u32>().ok());
        if !pid.is_some_and(crate::platform::process_exists) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Writes a named `--mcp-config` file. Returns the file's path.
fn write_named(servers: &Value, dir: &std::path::Path, filename: &str) -> Result<String, String> {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.contains('\0')
    {
        return Err(format!("invalid MCP config filename: {filename}"));
    }
    let share = mcp_share_path();
    let mut out = Map::new();
    for (name, s) in servers.as_object().ok_or("expected an object")? {
        if s["enabled"].as_bool() != Some(true) {
            continue;
        }
        let cfg = resolve_server_config(name, s, share.as_deref());
        out.insert(name.clone(), cfg);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let p = dir.join(filename);
    let data =
        serde_json::to_string_pretty(&json!({"mcpServers": out})).map_err(|e| e.to_string())?;
    crate::sys::write_atomic_private(&p, data.as_bytes())?;
    Ok(p.to_string_lossy().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_named_and_write_preserve_enabled_servers() {
        let dir = std::env::temp_dir().join(format!("feather-mcp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (orch_name, orch_entry) = orchestrator_mcp_entry(
            "/usr/local/bin/feather-code",
            "/tmp/orch-1.sock",
            1,
            Some("sub-9"),
        );
        let servers = json!({
            "user-srv": {
                "enabled": true,
                "shared": false,
                "config": {"command": "echo", "args": ["ok"]}
            },
            "disabled-srv": {
                "enabled": false,
                "config": {"command": "nope"}
            },
            orch_name: orch_entry
        });

        let named_path = write_named(&servers, &dir, "mcp.generated.tab42.json").unwrap();
        assert!(named_path.ends_with("mcp.generated.tab42.json"));
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&named_path).unwrap()).unwrap();
        assert!(parsed["mcpServers"].get("user-srv").is_some());
        assert!(parsed["mcpServers"].get("disabled-srv").is_none());
        assert_eq!(
            parsed["mcpServers"]["feather-orchestrator"]["command"],
            "/usr/local/bin/feather-code"
        );
        assert_eq!(
            parsed["mcpServers"]["feather-orchestrator"]["args"],
            json!(["--orch-mcp"])
        );
        assert_eq!(
            parsed["mcpServers"]["feather-orchestrator"]["env"]["FEATHER_ORCH_SOCK"],
            "/tmp/orch-1.sock"
        );
        assert_eq!(
            parsed["mcpServers"]["feather-orchestrator"]["env"]["FEATHER_ORCH_DEPTH"],
            "1"
        );
        assert_eq!(
            parsed["mcpServers"]["feather-orchestrator"]["env"]["FEATHER_ORCH_PARENT_ID"],
            "sub-9"
        );

        let there = |p: &str| std::path::Path::new(p).exists();
        let own = write_generated(&servers, &dir, "tab/4").unwrap();
        assert!(own.ends_with(&format!("mcp.generated.p{}-tab_4.json", std::process::id())));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&own).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Old-style names and files of dead instances go; this instance's and unrelated files stay.
        let old = ["mcp.generated.json", "mcp.generated.p999999999-tab-1.json"];
        for f in old.iter().chain(&["config.json"]) {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        let sub =
            write_generated(&servers, &dir, &format!("p{}-t4-sub-1", std::process::id())).unwrap();
        assert!(sub.ends_with(&format!(
            "mcp.generated.p{}-t4-sub-1.json",
            std::process::id()
        )));
        assert!(old.iter().all(|f| !dir.join(f).exists()));
        assert!(there(&own) && !there(&named_path));
        remove_generated(&own);
        remove_generated(dir.join("config.json").to_str().unwrap());
        assert!(!there(&own) && dir.join("config.json").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_entries_do_not_outlive_their_plugin() {
        use crate::plugins::{Plugin, PluginMcpServer, PluginRegistry};
        let reg = |enabled: bool, cmd: &str| {
            let srv = PluginMcpServer {
                plugin_id: "p".into(),
                name: "srv".into(),
                config: json!({"command": cmd}),
                ..Default::default()
            };
            let p = Plugin {
                id: "p".into(),
                enabled,
                mcp_servers: vec![srv],
                ..Default::default()
            };
            PluginRegistry {
                plugins: vec![p],
                ..Default::default()
            }
        };
        let cfg = json!({"mcp_enabled": true, "mcp": {
            "srv": {"enabled": true, "shared": true, "plugin_id": "p", "config": {"command": "old"}},
            "mine": {"enabled": true, "config": {"command": "mine"}},
        }});
        let live = merged_servers_for_session(&reg(true, "new"), &cfg);
        assert_eq!(live["srv"]["config"]["command"], "new");
        assert_eq!(live["srv"]["shared"], true);
        for r in [reg(false, "new"), PluginRegistry::default()] {
            let m = merged_servers_for_session(&r, &cfg);
            assert!(m.get("srv").is_none() && m.get("mine").is_some());
        }
        // A project's server gets a place to write that is not checked; its own settings win.
        let mut project = reg(true, "new");
        project.plugins[0].scope = crate::plugins::PluginScope::Project;
        project.plugins[0].mcp_servers[0].local = true;
        project.plugins[0].mcp_servers[0].config["env"] = json!({"CLAUDE_PLUGIN_DATA": "own"});
        let env = &merged_servers_for_session(&project, &cfg)["srv"]["config"]["env"];
        assert_eq!(
            (&env["CLAUDE_PLUGIN_DATA"], &env["PYTHONDONTWRITEBYTECODE"]),
            (&json!("own"), &json!("1"))
        );
        // Saved before plugin_id was recorded.
        let mut old = cfg.clone();
        old["mcp"]["srv"]
            .as_object_mut()
            .unwrap()
            .remove("plugin_id");
        assert!(merged_servers_for_session(&reg(false, "old"), &old)
            .get("srv")
            .is_none());
    }

    #[test]
    fn server_selection_and_api_opt_in_intersect() {
        let mut all = json!({
            "demo":{"enabled":true,"api":true,"config":{"command":"demo"}},
            "extra":{"enabled":true,"config":{"command":"extra"}},
            "off":{"enabled":false,"api":true,"config":{"command":"off"}}
        });
        assert_eq!(api_servers(&all).len(), 1);
        let def = crate::agents::AgentDef {
            mcp_servers: vec!["extra".into()],
            ..Default::default()
        };
        select_servers(&mut all, Some(&def));
        assert!(api_servers(&all).is_empty());
        assert_eq!(to_acp_mcp_servers(&all)[0]["name"], "extra");
    }

    #[test]
    fn shared_identity_uses_env_names_only() {
        let s = json!({"shared":true,"config":{"command":"local","env":{"KEY":"private"}}});
        let cfg = resolve_server_config("demo", &s, Some("mcp-share"));
        assert_eq!(
            cfg["args"],
            json!(["--name", "demo", "--key-env", "KEY", "--", "local"])
        );
    }

    #[test]
    fn orchestrator_entry_converts_cleanly_in_merged_and_acp() {
        let reg = crate::plugins::PluginRegistry::default();
        let cfg = json!({
            "mcp_enabled": true,
            "mcp": {
                "my-tool": {
                    "enabled": true,
                    "shared": false,
                    "config": {
                        "command": "npx",
                        "args": ["-y", "my-tool"]
                    }
                }
            }
        });
        let mut merged = merged_servers_for_session(&reg, &cfg);
        let (name, entry) = orchestrator_mcp_entry("/bin/feather-code", "/run/orch.sock", 0, None);
        merged.as_object_mut().unwrap().insert(name, entry);

        let acp = to_acp_mcp_servers(&merged);
        assert_eq!(acp.len(), 2);
        let orch = acp
            .iter()
            .find(|v| v["name"] == "feather-orchestrator")
            .unwrap();
        assert_eq!(orch["command"], "/bin/feather-code");
        assert_eq!(orch["args"], json!(["--orch-mcp"]));
        let env = orch["env"].as_array().unwrap();
        assert!(env
            .iter()
            .any(|e| e["name"] == "FEATHER_ORCH_SOCK" && e["value"] == "/run/orch.sock"));
        assert!(env
            .iter()
            .any(|e| e["name"] == "FEATHER_ORCH_DEPTH" && e["value"] == "0"));
        assert!(!env.iter().any(|e| e["name"] == "FEATHER_ORCH_PARENT_ID"));
    }
}
