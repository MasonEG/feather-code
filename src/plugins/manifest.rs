//! Loading one plugin from its folder, and the path and name rules its manifest has to follow.
use super::*;
use crate::platform::RealPath;

/// Resolves `.` and `..` without touching the disk, for "is this still inside the plugin" checks. A `..` that
/// climbs above `/` is kept, so such a path never passes as inside (unlike the inspector's `normalize_lexical`,
/// which follows the filesystem and drops it).
pub(super) fn normalize_for_containment(path: &Path) -> PathBuf {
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

/// Load a single native plugin from `root` (expecting `.feather-code/plugin.json`).
pub fn load_plugin(root: &Path, scope: PluginScope, enabled: bool) -> Result<Plugin, String> {
    let manifest_path = root.join(".feather-code").join("plugin.json");
    let raw = read_inside(root, &manifest_path)?;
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

    let canon_root = root
        .real_path()
        .unwrap_or_else(|_| normalize_for_containment(root));
    let mut plugin = Plugin {
        id: id.clone(),
        manifest: manifest.clone(),
        root: canon_root.clone(),
        scope,
        enabled,
        untrusted: false,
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
        load_skills_from(
            &sp,
            &id,
            &canon_root,
            &mut seen_skills,
            &mut plugin.skills,
            &mut plugin.warnings,
        );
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
        load_commands_from(
            &cp,
            &id,
            &canon_root,
            &mut seen_cmds,
            &mut plugin.commands,
            &mut plugin.warnings,
        );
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
        load_agents_from(
            &ap,
            &id,
            &canon_root,
            &mut seen_agents,
            &mut plugin.agents,
            &mut plugin.warnings,
        );
    }

    // 4. Hooks
    let mut seen_hooks = BTreeSet::new();
    let default_hooks = canon_root.join("hooks").join("hooks.json");
    if default_hooks.is_file() {
        let key = default_hooks
            .real_path()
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
                        let key = p.real_path().unwrap_or_else(|_| p.clone());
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
                    Err(w) => plugin
                        .warnings
                        .push(format!("mcpServers path skipped: {w}")),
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

    for h in &plugin.hooks {
        for c in &h.hooks {
            if !crate::hooks::is_supported(&h.event, &c.kind) {
                plugin.warnings.push(format!(
                    "{} {} hook is not supported here and never runs",
                    h.event, c.kind
                ));
            }
        }
        if let Some(why) = crate::hooks::matcher_problem(&h.matcher) {
            plugin
                .warnings
                .push(format!("{} hook matcher '{}': {why}", h.event, h.matcher));
        }
    }
    if matches!(scope, PluginScope::User | PluginScope::Custom) {
        // An installed plugin's agents may restrict themselves, but not outdo the session that starts them.
        for a in &mut plugin.agents {
            a.permission_mode = crate::orchestrator_schema::capped(&a.permission_mode);
        }
        plugin
            .schemas
            .iter_mut()
            .for_each(|s| cap_modes(&mut s.schema));
    }
    Ok(plugin)
}

/// Resolve a manifest-relative path and ensure it stays inside `canon_root`.
pub(crate) fn resolve_inside_root(canon_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_trimmed = rel.trim();
    if rel_trimmed.is_empty() {
        return Err("empty path".to_string());
    }
    let rel_path = Path::new(rel_trimmed);
    if rel_path.is_absolute() {
        return Err(format!("absolute path not allowed: {rel_trimmed}"));
    }
    let joined = normalize_for_containment(&canon_root.join(rel_path));
    if !joined.starts_with(canon_root) {
        return Err(format!("path escapes plugin root: {rel_trimmed}"));
    }
    if joined.exists() {
        let canon = joined
            .real_path()
            .map_err(|e| format!("failed to canonicalize {rel_trimmed}: {e}"))?;
        if !canon.starts_with(canon_root) {
            return Err(format!("symlink escapes plugin root: {rel_trimmed}"));
        }
        return Ok(canon);
    }
    Ok(joined)
}

pub(crate) fn extract_path_list(val: Option<&Value>) -> Vec<String> {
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

pub(super) fn expand_plugin_vars(s: &str, root: &Path) -> String {
    let rs = root.to_string_lossy();
    s.replace("${FEATHER_PLUGIN_ROOT}", &rs)
        .replace("${CLAUDE_PLUGIN_ROOT}", &rs)
}

pub(super) fn expand_plugin_vars_in_json(val: &Value, root: &Path) -> Value {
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

pub(super) fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c.to_ascii_lowercase());
        } else if (c.is_whitespace() || c == '/' || c == ':')
            && !out.ends_with('-')
            && !out.is_empty()
        {
            out.push('-');
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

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
        let canon = root.real_path().unwrap();
        let canon_str = canon.to_string_lossy().to_string();

        assert_eq!(p.id, "demo-plugin");
        assert_eq!(p.manifest.author, "Ada <ada@example.com>");
        // Two invalid paths (`../outside-skills` and `/etc/passwd`), and PreToolUse, which this app never fires
        assert_eq!(p.warnings.len(), 3, "warnings: {:?}", p.warnings);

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
        // Left to the shell and the hook's environment: a path pasted into shell text is code.
        assert_eq!(
            p.hooks[0].hooks[0].command,
            "${FEATHER_PLUGIN_ROOT}/hooks/check.sh"
        );

        assert_eq!(p.mcp_servers.len(), 1);
        assert!(p.mcp_servers[0].local);
        assert_eq!(
            p.mcp_servers[0].config["command"],
            json!(format!("{canon_str}/bin/srv"))
        );
        assert_eq!(p.mcp_servers[0].config["args"][1], json!(canon_str));

        let _ = std::fs::remove_dir_all(&root);
    }
}
