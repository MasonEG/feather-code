//! Discovering plugins, merging them by precedence and looking up what the enabled ones offer.
use super::*;

/// The plugins one project folder brings along, whether or not they are trusted.
pub fn project_plugins_in(dir: &Path) -> Vec<Plugin> {
    let mut found = BTreeMap::new();
    let container = dir.join(".feather-code").join("plugins");
    if is_inside(dir, &container) {
        scan_plugins_container(&container, PluginScope::Project, &Value::Null, &mut found);
    }
    if dir.join(".feather-code").join("plugin.json").is_file() {
        load_into_map(dir, PluginScope::Project, &Value::Null, &mut found);
    }
    // A link to a folder outside the project is not project content.
    found
        .into_values()
        .filter(|p| is_inside(dir, &p.root))
        .collect()
}

impl PluginRegistry {
    /// Discover plugins. Later entries win over earlier ones with the same id, except that a project's plugin never
    /// replaces one the user installed:
    /// 1. compiled in (`PluginScope::Builtin`)
    /// 2. `user_plugins_dir()` (`PluginScope::User`)
    /// 3. `cfg["plugins"]["dirs"]` (`PluginScope::Custom`)
    /// 4. `.feather-code/plugins` in `cwd` and its parents up to the repository root (`PluginScope::Project`, nearest
    ///    wins). Marked `untrusted` and left out of everything active until the user accepts them.
    pub fn discover(cwd: &str, cfg: &Value) -> Self {
        let mut by_id: BTreeMap<String, Plugin> = BTreeMap::new();
        for mut p in builtin_plugins() {
            p.enabled = is_plugin_enabled(cfg, &p.id);
            by_id.insert(p.id.clone(), p);
        }

        scan_plugins_container(&user_plugins_dir(), PluginScope::User, cfg, &mut by_id);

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

        let project_files = crate::trust::trusted_snapshot(cfg, cwd);
        let project_trusted = project_files.is_some();
        let mut project: BTreeMap<String, Plugin> = BTreeMap::new();
        for dir in crate::trust::project_dirs(cwd) {
            for p in crate::trust::reading(project_files.as_ref(), || project_plugins_in(&dir)) {
                project.entry(p.id.clone()).or_insert(p);
            }
        }
        let mut waiting = Vec::new();
        for (id, mut p) in project {
            p.untrusted = !project_trusted;
            p.hooks
                .iter_mut()
                .for_each(|h| h.checked = project_files.clone());
            p.enabled = is_plugin_enabled(cfg, &id);
            match by_id.get_mut(&id) {
                Some(own) if own.scope != PluginScope::Builtin => own.warnings.push(format!(
                    "This project has its own '{id}' plugin at {}; yours is used instead",
                    p.root.display()
                )),
                // The built-in one stays in use while the project's is untrusted.
                Some(_) if p.untrusted => waiting.push(p),
                _ => {
                    by_id.insert(id, p);
                }
            }
        }

        let mut plugins: Vec<Plugin> = by_id.into_values().collect();
        plugins.extend(waiting);
        Self {
            plugins,
            project_trusted,
            project_files,
        }
    }

    /// All enabled plugins that may be used here.
    pub fn enabled_plugins(&self) -> Vec<&Plugin> {
        self.plugins
            .iter()
            .filter(|p| p.enabled && !p.untrusted)
            .collect()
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
        let standalone = crate::trust::reading(self.project_files.as_ref(), || {
            scan_standalone_defs(if self.project_trusted { cwd } else { "" })
        });
        for a in standalone {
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
        let mut exact: Vec<&AgentDef> = all.iter().filter(|a| a.qualified_name == target).collect();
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
        .filter(|p| {
            p.is_dir()
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();
    dirs.sort();
    for dir in dirs {
        if dir.join(".feather-code").join("plugin.json").is_file() {
            load_into_map(&dir, scope, cfg, out);
        }
    }
}

fn load_into_map(root: &Path, scope: PluginScope, cfg: &Value, out: &mut BTreeMap<String, Plugin>) {
    // Load with enabled=true first to obtain plugin.id, then apply config enabled state.
    if let Ok(mut plugin) = load_plugin(root, scope, true) {
        plugin.enabled = is_plugin_enabled(cfg, &plugin.id);
        out.insert(plugin.id.clone(), plugin);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    #[test]
    fn precedence_and_no_shadowing_by_a_project() {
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
        for (dir, v) in [
            (base.join("workspace"), "2.0.0"),
            (proj_dir.clone(), "3.0.0"),
        ] {
            write_file(
                &dir.join(".feather-code/plugins/proj/.feather-code/plugin.json"),
                &format!(r#"{{"name": "proj", "version": "{v}"}}"#),
            );
        }
        // Custom-only plugin "only-custom"
        write_file(
            &custom_dir.join("only-custom/.feather-code/plugin.json"),
            r#"{"name": "only-custom", "version": "1.0.0"}"#,
        );

        let mut cfg = json!({});
        add_plugin_dir(&mut cfg, custom_dir.to_str().unwrap()).unwrap();
        set_plugin_enabled(&mut cfg, "only-custom", false);

        let reg = PluginRegistry::discover(proj_dir.to_str().unwrap(), &cfg);
        let of = |reg: &PluginRegistry, id: &str| -> Vec<(PluginScope, String)> {
            let same = reg.plugins.iter().filter(|p| p.id == id);
            same.map(|p| (p.scope, p.manifest.version.clone()))
                .collect()
        };
        assert_eq!(
            of(&reg, "proj"),
            [(PluginScope::Project, "3.0.0".to_string())]
        );
        // The project's copy of the user's own plugin never replaces it, trusted or not, and says so.
        let trusting = {
            let mut c = crate::trust::trusting(&proj_dir);
            c["plugins"]["dirs"] = cfg["plugins"]["dirs"].clone();
            c
        };
        for c in [&cfg, &trusting] {
            let reg = PluginRegistry::discover(proj_dir.to_str().unwrap(), c);
            assert_eq!(
                of(&reg, "shared"),
                [(PluginScope::Custom, "1.0.0".to_string())]
            );
            let own = reg.plugins.iter().find(|p| p.id == "shared").unwrap();
            assert!(!own.untrusted && !own.warnings.is_empty());
        }

        let only_custom = reg.plugins.iter().find(|p| p.id == "only-custom").unwrap();
        assert_eq!(only_custom.scope, PluginScope::Custom);
        assert!(!only_custom.enabled);

        let _ = std::fs::remove_dir_all(&base);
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
}
