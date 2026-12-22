//! Local MCP servers. Claude Code starts its own copy of every stdio server for every session; with "shared" on, a
//! server runs once behind `mcp-share` (see mcp/) and every session talks to that one copy.

use crate::backends::home;
use serde_json::{json, Map, Value};

/// mcp-share, next to our own binary first, then a development build, then $PATH.
pub fn mcp_share_path() -> Option<String> {
    let mut c = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            c.push(d.join("mcp-share"));
        }
    }
    let dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mcp/mcp-share/target/release/mcp-share");
    c.push(dev);
    if let Some(p) = c.into_iter().find(|p| p.is_file()) {
        return Some(p.canonicalize().unwrap_or(p).to_string_lossy().into());
    }
    crate::backends::find_program("", "mcp-share", &[])
}

/// Native replacements built in mcp/, matched by what the original server runs.
const NATIVE: &[(&str, &str, &[&str])] = &[("pdf-mcp", "server-pdf", &["--stdio"]), ("pdf-mcp", "mcp-pdf-server", &["--stdio"])];

fn native_for(cfg: &Value) -> Option<(String, Vec<Value>)> {
    let line = serde_json::to_string(&[&cfg["command"], &cfg["args"]]).unwrap_or_default();
    let (bin, _, args) = NATIVE.iter().find(|(_, pat, _)| line.contains(pat))?;
    let mut c = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            c.push(d.join(bin));
        }
    }
    c.push(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("mcp/{bin}/target/release/{bin}")));
    let p = c.into_iter().find(|p| p.is_file())?;
    let p = p.canonicalize().unwrap_or(p).to_string_lossy().to_string();
    Some((p, args.iter().map(|a| json!(a)).collect()))
}

/// Every server configured for Claude Code and feather-code plugins:
/// `~/.claude.json`, enabled `.feather-code` plugins, and `~/.claude/plugins/synced`.
/// Returns `{name: {source, config, local, native, plugin_id?}}`.
pub fn scan() -> Value {
    let reg = crate::plugins::PluginRegistry::discover("", &Value::Null);
    scan_with_plugins(&reg)
}

/// Merge MCP servers from `~/.claude.json`, enabled plugins in `registry`, and
/// `~/.claude/plugins/synced` as fallback.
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
        let native = if local {
            native_for(&cfg).map(|(p, _)| p)
        } else {
            None
        };
        let mut entry = json!({"source": source, "config": cfg, "local": local, "native": native});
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
                add(k.clone(), format!("plugin {plugin}"), c.clone(), Some(&d), None);
            }
        }
    }
    Value::Object(out)
}

/// Combines enabled servers from `cfg["mcp"]` (when `cfg["mcp_enabled"] == true`)
/// with enabled plugin `.mcp.json` servers, respecting per-server overrides in
/// `cfg["mcp"][name]` (disabled/shared/native-swapped).
pub fn merged_servers_for_session(registry: &crate::plugins::PluginRegistry, cfg: &Value) -> Value {
    let mut out = Map::new();
    let user_mcp = cfg.get("mcp").and_then(Value::as_object);

    if cfg["mcp_enabled"].as_bool() == Some(true) {
        if let Some(m) = user_mcp {
            for (name, entry) in m {
                if entry["enabled"].as_bool() == Some(true) {
                    out.insert(name.clone(), entry.clone());
                }
            }
        }
    }

    for srv in registry.mcp_servers() {
        if let Some(override_entry) = user_mcp.and_then(|m| m.get(&srv.name)) {
            if override_entry["enabled"].as_bool() == Some(false) {
                continue;
            }
            let effective_cfg = if override_entry.get("config").is_some_and(Value::is_object) {
                override_entry["config"].clone()
            } else {
                srv.config.clone()
            };
            out.entry(srv.name.clone()).or_insert_with(|| {
                json!({
                    "enabled": true,
                    "shared": override_entry["shared"].as_bool().unwrap_or(false),
                    "native": override_entry["native"].as_bool().unwrap_or(false),
                    "config": effective_cfg,
                    "plugin_id": srv.plugin_id,
                })
            });
        } else {
            out.entry(srv.name.clone()).or_insert_with(|| {
                json!({
                    "enabled": true,
                    "shared": false,
                    "native": false,
                    "config": srv.config.clone(),
                    "plugin_id": srv.plugin_id,
                })
            });
        }
    }

    Value::Object(out)
}

fn resolve_server_config(name: &str, s: &Value, share: Option<&str>) -> Value {
    let mut cfg = s["config"].clone();
    for k in ["title", "description"] {
        cfg.as_object_mut().map(|o| o.remove(k));
    }
    let native = if s["native"].as_bool() == Some(true) {
        native_for(&cfg)
    } else {
        None
    };
    if let Some((bin, args)) = native {
        // The native server is small enough that sharing it would cost more than it saves.
        cfg["command"] = json!(bin);
        cfg["args"] = Value::Array(args);
    } else if s["shared"].as_bool() == Some(true) && cfg.get("command").is_some() {
        if let Some(share) = share {
            let mut args = vec![json!("--name"), json!(name), json!("--")];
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
            "native": false,
            "config": {
                "command": exe_path,
                "args": ["--orch-mcp"],
                "env": Value::Object(env),
            }
        }),
    )
}

/// Writes a named `--mcp-config` file for Claude sessions from the UI's choices:
/// servers = {name: {enabled, shared, config}}. Returns the file's path.
pub fn write_named(servers: &Value, dir: &std::path::Path, filename: &str) -> Result<String, String> {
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
    let data = serde_json::to_string_pretty(&json!({"mcpServers": out})).map_err(|e| e.to_string())?;
    crate::sys::write_atomic(&p, data.as_bytes())?;
    Ok(p.to_string_lossy().into())
}

/// Writes the --mcp-config file for Claude sessions from the UI's choices:
/// servers = {name: {enabled, shared, config}}. Returns the file's path.
pub fn write(servers: &Value, dir: &std::path::Path) -> Result<String, String> {
    write_named(servers, dir, "mcp.generated.json")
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
                "native": false,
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

        let default_path = write(&servers, &dir).unwrap();
        assert!(default_path.ends_with("mcp.generated.json"));

        let _ = std::fs::remove_dir_all(&dir);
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
                    "native": false,
                    "config": {
                        "command": "npx",
                        "args": ["-y", "my-tool"]
                    }
                }
            }
        });
        let mut merged = merged_servers_for_session(&reg, &cfg);
        let (name, entry) =
            orchestrator_mcp_entry("/bin/feather-code", "/run/orch.sock", 0, None);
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
