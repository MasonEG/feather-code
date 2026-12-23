//! Reading a plugin's skills, commands, agents, hooks, MCP servers and schemas.
use super::*;
use crate::platform::RealPath;

pub(super) fn load_skills_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<SkillDef>,
    warnings: &mut Vec<String>,
) {
    if path.is_file() {
        if path.file_name().is_some_and(|n| n == "SKILL.md") && seen.insert(path.to_path_buf()) {
            if let Some(s) = parse_skill_file(path, plugin_id, plugin_root, warnings) {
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
        if let Some(s) = parse_skill_file(&direct, plugin_id, plugin_root, warnings) {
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
            if let Some(s) = parse_skill_file(&skill_md, plugin_id, plugin_root, warnings) {
                out.push(s);
            }
        }
    }
}

/// Reads a component file that has to lie inside the plugin, noting why it was skipped otherwise.
fn read_component(root: &Path, path: &Path, warnings: &mut Vec<String>) -> Option<String> {
    read_inside(root, path)
        .map_err(|e| warnings.push(format!("skipped {e}")))
        .ok()
}

fn parse_skill_file(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    warnings: &mut Vec<String>,
) -> Option<SkillDef> {
    parse_skill_text(
        &read_component(plugin_root, path, warnings)?,
        path,
        plugin_id,
        plugin_root,
    )
}

pub(super) fn parse_skill_text(
    raw: &str,
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
) -> Option<SkillDef> {
    let (fm, body) = parse_frontmatter(raw);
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

pub(super) fn load_commands_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<CommandDef>,
    warnings: &mut Vec<String>,
) {
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "md") && seen.insert(path.to_path_buf()) {
            if let Some(c) = parse_command_file(path, None, plugin_id, plugin_root, warnings) {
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
                        if let Some(c) = parse_command_file(
                            &f,
                            Some(&sub_name),
                            plugin_id,
                            plugin_root,
                            warnings,
                        ) {
                            out.push(c);
                        }
                    }
                }
            }
        } else if entry.is_file()
            && entry.extension().is_some_and(|e| e == "md")
            && seen.insert(entry.clone())
        {
            if let Some(c) = parse_command_file(&entry, None, plugin_id, plugin_root, warnings) {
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
    warnings: &mut Vec<String>,
) -> Option<CommandDef> {
    parse_command_text(
        &read_component(plugin_root, path, warnings)?,
        path,
        subfolder,
        plugin_id,
        plugin_root,
    )
}

pub(super) fn parse_command_text(
    raw: &str,
    path: &Path,
    subfolder: Option<&str>,
    plugin_id: &str,
    plugin_root: &Path,
) -> Option<CommandDef> {
    let (fm, body) = parse_frontmatter(raw);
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

pub(super) fn load_agents_from(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<AgentDef>,
    warnings: &mut Vec<String>,
) {
    let source = format!("plugin:{plugin_id}");
    if path.is_file() {
        if path.extension().is_some_and(|e| e == "md") && seen.insert(path.to_path_buf()) {
            let text = read_component(plugin_root, path, warnings);
            if let Some(mut a) =
                text.and_then(|t| parse_agent_text(&t, path, &source, Some(plugin_id)))
            {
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
            let text = read_component(plugin_root, &f, warnings);
            if let Some(mut a) =
                text.and_then(|t| parse_agent_text(&t, &f, &source, Some(plugin_id)))
            {
                a.system_prompt = expand_plugin_vars(&a.system_prompt, plugin_root);
                out.push(a);
            }
        }
    }
}

pub(super) fn load_hooks_file(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    scope: PluginScope,
    out: &mut Vec<HookEntry>,
    warnings: &mut Vec<String>,
) {
    let raw = match read_inside(plugin_root, path) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("failed to read hooks {e}"));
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

pub(super) fn parse_hooks_value(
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
                    if let Some(cmd) = parse_hook_command(h) {
                        cmds.push(cmd);
                    }
                }
            } else if let Some(cmd) = parse_hook_command(entry) {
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
                    checked: None,
                });
            }
        }
    }
}

fn parse_hook_command(val: &Value) -> Option<HookCommand> {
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
        // ${CLAUDE_PLUGIN_ROOT} stays: the shell gets it as a variable, and a path pasted in would be parsed as code.
        command: command.to_string(),
        timeout_secs,
    })
}

pub(super) fn load_mcp_file(
    path: &Path,
    plugin_id: &str,
    plugin_root: &Path,
    out: &mut Vec<PluginMcpServer>,
    warnings: &mut Vec<String>,
) {
    let raw = match read_inside(plugin_root, path) {
        Ok(r) => r,
        Err(e) => {
            warnings.push(format!("failed to read MCP config {e}"));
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

pub(super) fn parse_mcp_value(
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

pub(super) fn load_schemas_from(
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
        let canon = match f.real_path() {
            Ok(c) => c,
            Err(e) => {
                warnings.push(format!("schema {} skipped: {e}", f.display()));
                continue;
            }
        };
        if !canon.starts_with(canon_root) {
            warnings.push(format!("schema path escapes plugin root: {}", f.display()));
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
        let raw = match read_inside(canon_root, &canon) {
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
        let schema = match check_loaded(schema, &slug) {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("schema {} skipped: {e}", f.display()));
                continue;
            }
        };
        if slug == crate::orchestrator_schema::DEFAULT_SCHEMA_SLUG {
            warnings.push(format!(
                "schema {} skipped: the built-in schema's name is reserved",
                f.display()
            ));
            continue;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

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
        write_file(&root.join("schemas/broken.json"), r#"{ not valid json"#);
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
            ..Default::default()
        };
        assert_eq!(reg.schemas().len(), 2);

        let mut disabled = p;
        disabled.enabled = false;
        let reg_disabled = PluginRegistry {
            plugins: vec![disabled],
            ..Default::default()
        };
        assert!(reg_disabled.schemas().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
