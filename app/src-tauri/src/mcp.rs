//! Local MCP servers. Claude Code starts its own copy of every stdio server for every session; with "shared" on, a
//! server runs once behind `mcp-share` (see ../../mcp) and every session talks to that one copy.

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
    let dev = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mcp/mcp-share/target/release/mcp-share");
    c.push(dev);
    if let Some(p) = c.into_iter().find(|p| p.is_file()) {
        return Some(p.canonicalize().unwrap_or(p).to_string_lossy().into());
    }
    crate::backends::find_program("", "mcp-share", &[])
}

/// Native replacements built in ../../mcp, matched by what the original server runs.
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
    c.push(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../mcp/{bin}/target/release/{bin}")));
    let p = c.into_iter().find(|p| p.is_file())?;
    let p = p.canonicalize().unwrap_or(p).to_string_lossy().to_string();
    Some((p, args.iter().map(|a| json!(a)).collect()))
}

/// Every server configured for Claude Code: ~/.claude.json, and the plugins Claude keeps in ~/.claude/plugins.
/// Returns {name: {source, config, local}}; `local` means a stdio command we could share.
pub fn scan() -> Value {
    let h = home();
    let mut out = Map::new();
    let mut add = |name: String, source: String, mut cfg: Value, root: Option<&std::path::Path>| {
        if let Some(r) = root {
            let rs = r.to_string_lossy().to_string();
            let s = serde_json::to_string(&cfg).unwrap_or_default().replace("${CLAUDE_PLUGIN_ROOT}", &rs);
            cfg = serde_json::from_str(&s).unwrap_or(cfg);
        }
        let local = cfg.get("command").is_some() && cfg.get("url").is_none();
        let native = if local { native_for(&cfg).map(|(p, _)| p) } else { None };
        // Keep the first copy of each name; versioned plugin folders repeat the same servers.
        out.entry(name).or_insert(json!({"source": source, "config": cfg, "local": local, "native": native}));
    };
    if let Ok(t) = std::fs::read_to_string(h.join(".claude.json")) {
        if let Ok(v) = serde_json::from_str::<Value>(&t) {
            if let Some(m) = v["mcpServers"].as_object() {
                for (k, c) in m {
                    add(k.clone(), "~/.claude.json".into(), c.clone(), None);
                }
            }
        }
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
        let Ok(t) = std::fs::read_to_string(d.join(".mcp.json")) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&t) else { continue };
        let plugin = std::fs::read_to_string(d.join(".claude-plugin/plugin.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|p| p["name"].as_str().map(String::from))
            .unwrap_or_else(|| d.file_name().unwrap().to_string_lossy().into());
        if let Some(m) = v["mcpServers"].as_object() {
            for (k, c) in m {
                add(k.clone(), format!("plugin {plugin}"), c.clone(), Some(&d));
            }
        }
    }
    Value::Object(out)
}

/// Writes the --mcp-config file for Claude sessions from the UI's choices:
/// servers = {name: {enabled, shared, config}}. Returns the file's path.
pub fn write(servers: &Value, dir: &std::path::Path) -> Result<String, String> {
    let share = mcp_share_path();
    let mut out = Map::new();
    for (name, s) in servers.as_object().ok_or("expected an object")? {
        if s["enabled"].as_bool() != Some(true) {
            continue;
        }
        let mut cfg = s["config"].clone();
        for k in ["title", "description"] {
            cfg.as_object_mut().map(|o| o.remove(k));
        }
        let native = if s["native"].as_bool() == Some(true) { native_for(&cfg) } else { None };
        if let Some((bin, args)) = native {
            // The native server is small enough that sharing it would cost more than it saves.
            cfg["command"] = json!(bin);
            cfg["args"] = Value::Array(args);
        } else if s["shared"].as_bool() == Some(true) && cfg.get("command").is_some() {
            if let Some(share) = &share {
                let mut args = vec![json!("--name"), json!(name), json!("--")];
                args.push(cfg["command"].clone());
                args.extend(cfg["args"].as_array().cloned().unwrap_or_default());
                cfg["command"] = json!(share);
                cfg["args"] = Value::Array(args);
            }
        }
        out.insert(name.clone(), cfg);
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let p = dir.join("mcp.generated.json");
    std::fs::write(&p, serde_json::to_string_pretty(&json!({"mcpServers": out})).unwrap()).map_err(|e| e.to_string())?;
    Ok(p.to_string_lossy().into())
}
