//! Starting a backend process, and the model, effort and mode options of a running one.
use super::*;
use crate::platform::RealPath;

impl Session {
    pub(super) fn sync_parent_options(&self) {
        if let Some(orch) = &self.orchestrator {
            orch.update_parent_options(&self.model, &self.effort, &self.mode);
        }
    }

    /// Changes of the team also affect live API sessions. CLI prompts are fixed at startup.
    pub(crate) fn sync_orchestrator_prompt(&mut self, cfg: &Value) -> Result<(), String> {
        if self.live.is_none() || !backends::api::is_api_backend(&self.backend) {
            return Ok(());
        }
        if let Some(orch) = &self.orchestrator {
            let block = crate::plugin_bridge::format_orchestrator_instructions(
                &self.backend,
                &orch.orchestrator_context(),
            );
            if self.orch_prompt_block != block {
                let previous = std::mem::replace(&mut self.orch_prompt_block, block);
                if let Err(err) = self.sync_live_system_prompt(cfg) {
                    self.orch_prompt_block = previous;
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    pub fn set_model(&mut self, value: &str) -> Result<(), String> {
        let model = value.trim();
        if model != self.model {
            if let Some(b) = &self.live {
                b.set_option(
                    "model",
                    if model.is_empty() && self.backend == "claude" {
                        "default"
                    } else {
                        model
                    },
                )?;
            }
            self.model = model.into();
            self.sync_parent_options();
        }
        Ok(())
    }

    pub fn set_effort(&mut self, value: &str) -> Result<(), String> {
        if let Some(b) = &self.live {
            if !value.is_empty() || !matches!(self.backend.as_str(), "acp" | "antigravity") {
                b.set_option("effort", value)?;
            }
        }
        self.effort = value.into();
        self.sync_parent_options();
        if let Some(obj) = self.acp_effort.as_object_mut() {
            obj.insert("current".into(), json!(value));
        }
        Ok(())
    }

    pub fn set_mode(&mut self, value: &str) -> Result<(), String> {
        if value != self.mode {
            if let Some(b) = &self.live {
                b.set_option(
                    if matches!(self.backend.as_str(), "acp" | "antigravity") {
                        "mode"
                    } else {
                        "permission_mode"
                    },
                    value,
                )?;
            }
            self.mode = value.into();
            self.sync_parent_options();
            if let Some(obj) = self.acp_modes.as_object_mut() {
                obj.insert("current".into(), json!(value));
            }
        }
        Ok(())
    }

    pub fn effective_include_workspace_rules(&self, cfg: &Value) -> bool {
        self.include_workspace_rules
            .unwrap_or_else(|| backends::api::endpoint_includes_rules(&self.backend, cfg))
    }

    /// Returns the active custom system prompt for this session: the per-session override if set,
    /// otherwise the endpoint's default system prompt (for API backends).
    pub fn effective_custom_system_prompt(&self, cfg: &Value) -> String {
        match &self.system_prompt {
            Some(p) => p.clone(),
            None if backends::api::is_api_backend(&self.backend) => {
                backends::api::endpoint_system_prompt(&self.backend, cfg)
            }
            None => String::new(),
        }
    }

    pub fn has_custom_system_prompt(&self, cfg: &Value) -> bool {
        !self.effective_custom_system_prompt(cfg).trim().is_empty()
    }

    /// Composes the extra system-prompt text appended to backend instructions (excluding orchestrator instructions).
    /// `custom_prompt` is the effective custom prompt (session override or inherited endpoint default),
    /// so what the user sees in the editor matches 1:1 with what is sent.
    pub(super) fn build_extra_system_prompt(
        &self,
        custom_prompt: &str,
        include_rules: bool,
        registry: Option<&crate::plugins::PluginRegistry>,
        trusted: bool,
    ) -> String {
        let mut parts: Vec<String> = Vec::new();
        if backends::api::is_api_backend(&self.backend) {
            if include_rules {
                let rules = backends::api::load_workspace_rules(&self.cwd, trusted);
                if !rules.trim().is_empty() {
                    parts.push(rules);
                }
            }
            if !self.agent.is_empty() {
                if let Some(reg) = registry {
                    if let Some(def) = reg.find_agent(&self.cwd, &self.agent) {
                        if let Some(block) = crate::plugin_bridge::format_agent_instructions(&def) {
                            if !block.trim().is_empty() {
                                parts.push(block.trim().to_string());
                            }
                        }
                    }
                }
            }
        }
        if !custom_prompt.trim().is_empty() {
            parts.push(custom_prompt.trim().to_string());
        }
        parts.join("\n\n")
    }

    /// Renders structured sections of the full payload sent to the AI model for the Context Viewer.
    /// Long sections such as workspace rules, plugins, orchestrator instructions, and chat history
    /// are marked `default_collapsed: true` so the viewer displays them as labeled dropdowns.
    pub fn preview_model_payload(
        &self,
        cfg: &Value,
        custom_prompt: &str,
        include_rules: bool,
        chat_history: &str,
    ) -> Vec<crate::inspector::PayloadSection> {
        use crate::inspector::PayloadSection;

        let make_badge = |text: &str| -> String {
            let lines = text.lines().count();
            let bytes = text.len();
            let size = if bytes < 1024 {
                format!("{bytes} B")
            } else {
                format!("{:.1} KB", bytes as f64 / 1024.0)
            };
            format!(
                "{lines} {} · {size}",
                if lines == 1 { "line" } else { "lines" }
            )
        };

        let reg = self
            .plugin_registry
            .clone()
            .unwrap_or_else(|| crate::plugins::PluginRegistry::discover(&self.cwd, cfg));
        let trusted = reg.project_trusted;
        let is_api = backends::api::is_api_backend(&self.backend);
        let tools_enabled = self.mode != "chat";
        let mut sections = Vec::new();

        // 1. Base / backend system instructions
        let base_body = if is_api {
            backends::api::compose_api_system_prompt(&self.cwd, "", tools_enabled)
        } else if self.backend == "claude" {
            "Claude Code built-in system prompt (managed by the Claude CLI).\nWorkspace CLAUDE.md and plugin context are loaded automatically by the CLI.".to_string()
        } else {
            format!(
                "{} CLI built-in system prompt (managed by the CLI backend).",
                self.backend
            )
        };
        sections.push(PayloadSection {
            title: "Base System Instructions".into(),
            badge: make_badge(&base_body),
            default_collapsed: base_body.lines().count() > 10,
            body: base_body,
        });

        // 2. Custom system prompt
        let trimmed_custom = custom_prompt.trim();
        if !trimmed_custom.is_empty() {
            let custom_body = if is_api || self.backend == "claude" {
                trimmed_custom.to_string()
            } else {
                format!("<system_prompt>\n{trimmed_custom}\n</system_prompt>")
            };
            let title = if self.backend == "claude" {
                "Custom System Prompt (--append-system-prompt)"
            } else if is_api {
                "Custom System Prompt"
            } else {
                "Custom System Prompt (turn 1)"
            };
            sections.push(PayloadSection {
                title: title.into(),
                badge: make_badge(&custom_body),
                default_collapsed: custom_body.lines().count() > 16,
                body: custom_body,
            });
        }

        // 3. Workspace rules
        if is_api {
            if include_rules {
                let rules = backends::api::load_workspace_rules(&self.cwd, trusted);
                if !rules.trim().is_empty() {
                    sections.push(PayloadSection {
                        title: "Workspace Rules".into(),
                        badge: make_badge(&rules),
                        default_collapsed: true,
                        body: rules,
                    });
                }
            }
        } else {
            let entries = crate::git_ops::discover_active_context(&self.cwd, &self.backend, &reg);
            let active_rules: Vec<_> = entries
                .iter()
                .filter(|e| e.active_for_backend && e.kind == crate::git_ops::ContextKind::Rules)
                .collect();
            if !active_rules.is_empty() {
                let mut buf = String::new();
                for entry in &active_rules {
                    buf.push_str(&format!("--- {} ({}) ---\n", entry.label, entry.scope));
                    match std::fs::read_to_string(&entry.path) {
                        Ok(text) => {
                            buf.push_str(text.trim());
                            buf.push_str("\n\n");
                        }
                        Err(err) => {
                            buf.push_str(&format!("(Unreadable: {err})\n\n"));
                        }
                    }
                }
                let body = buf.trim().to_string();
                sections.push(PayloadSection {
                    title: format!("Workspace Rules ({} files)", active_rules.len()),
                    badge: make_badge(&body),
                    default_collapsed: true,
                    body,
                });
            }
        }

        // 4. Active agent instructions
        if !self.agent.is_empty() {
            if let Some(def) = reg.find_agent(&self.cwd, &self.agent) {
                if let Some(block) = crate::plugin_bridge::format_agent_instructions(&def) {
                    let body = block.trim().to_string();
                    if !body.is_empty() {
                        sections.push(PayloadSection {
                            title: format!("Agent Instructions ({})", self.agent),
                            badge: make_badge(&body),
                            default_collapsed: true,
                            body,
                        });
                    }
                }
            }
        }

        // 5. Plugins, Skills & MCP
        let enabled_plugins = reg.enabled_plugins();
        if !enabled_plugins.is_empty() {
            let mut buf = String::new();
            for p in &enabled_plugins {
                buf.push_str(&format!("• {} ({})", p.manifest.name, p.id));
                if !p.manifest.description.trim().is_empty() {
                    buf.push_str(&format!(" — {}", p.manifest.description.trim()));
                }
                buf.push('\n');
                if !p.skills.is_empty() {
                    let names: Vec<_> = p.skills.iter().map(|s| s.name.as_str()).collect();
                    buf.push_str(&format!("  Skills: {}\n", names.join(", ")));
                }
                if !p.commands.is_empty() {
                    let names: Vec<_> = p.commands.iter().map(|c| c.name.as_str()).collect();
                    buf.push_str(&format!("  Commands: {}\n", names.join(", ")));
                }
                if !p.agents.is_empty() {
                    let names: Vec<_> = p.agents.iter().map(|a| a.name.as_str()).collect();
                    buf.push_str(&format!("  Agents: {}\n", names.join(", ")));
                }
            }
            let body = buf.trim().to_string();
            sections.push(PayloadSection {
                title: format!("Plugins & Skills ({})", enabled_plugins.len()),
                badge: make_badge(&body),
                default_collapsed: true,
                body,
            });
        }

        // 6. Team / orchestrator instructions
        if !is_api || tools_enabled {
            let orch_body = if let Some(orch) = &self.orchestrator {
                crate::plugin_bridge::format_orchestrator_instructions(
                    &self.backend,
                    &orch.orchestrator_context(),
                )
            } else if !self.orch_prompt_block.trim().is_empty() {
                self.orch_prompt_block.clone()
            } else {
                let team = crate::teams::load(&self.team, &self.cwd, &crate::config_dir(), cfg);
                let ctx = crate::orchestrator::preview_orchestrator_context(
                    &team.ok().flatten().unwrap_or_default(),
                );
                crate::plugin_bridge::format_orchestrator_instructions(&self.backend, &ctx)
            };
            let body = orch_body.trim().to_string();
            if !body.is_empty() {
                let title = if self.team == crate::teams::NONE {
                    "Tools for questions to the user".to_string()
                } else {
                    format!("Team ({})", self.team)
                };
                sections.push(PayloadSection {
                    title,
                    badge: make_badge(&body),
                    default_collapsed: true,
                    body,
                });
            }
        }

        // 7. Chat history
        let trimmed_history = chat_history.trim();
        if !trimmed_history.is_empty() {
            sections.push(PayloadSection {
                title: "Chat History".into(),
                badge: make_badge(trimmed_history),
                default_collapsed: true,
                body: trimmed_history.to_string(),
            });
        }

        sections
    }

    /// Renders a read-only preview of the full effective system prompt for the System Prompt dialog.
    #[cfg(test)]
    pub fn preview_effective_system_prompt(
        &self,
        cfg: &Value,
        custom_prompt: &str,
        include_rules: bool,
    ) -> String {
        let reg = self
            .plugin_registry
            .clone()
            .unwrap_or_else(|| crate::plugins::PluginRegistry::discover(&self.cwd, cfg));
        let trusted = reg.project_trusted;
        if backends::api::is_api_backend(&self.backend) {
            let mut extra =
                self.build_extra_system_prompt(custom_prompt, include_rules, Some(&reg), trusted);
            if !self.orch_prompt_block.trim().is_empty() {
                if !extra.is_empty() {
                    extra.push_str("\n\n");
                }
                extra.push_str(self.orch_prompt_block.trim());
            }
            let tools_enabled = self.mode != "chat";
            backends::api::compose_api_system_prompt(&self.cwd, &extra, tools_enabled)
        } else if self.backend == "claude" {
            let mut out =
                String::from("[Claude Code built-in system prompt + CLAUDE.md / plugin context]\n");
            let mut extra_parts: Vec<String> = Vec::new();
            if !custom_prompt.trim().is_empty() {
                extra_parts.push(custom_prompt.trim().to_string());
            }
            if !self.orch_prompt_block.trim().is_empty() {
                extra_parts.push(self.orch_prompt_block.trim().to_string());
            }
            if extra_parts.is_empty() {
                out.push_str("\n(No custom system prompt appended.)");
            } else {
                out.push_str("\n--- Appended via --append-system-prompt ---\n\n");
                out.push_str(&extra_parts.join("\n\n"));
            }
            out
        } else {
            let mut out = format!(
                "[{} CLI built-in system prompt + workspace instructions]\n",
                self.backend
            );
            if custom_prompt.trim().is_empty() {
                out.push_str("\n(No custom system prompt configured.)");
            } else {
                out.push_str("\n--- Prepended on turn 1 (<system_prompt>) ---\n\n");
                out.push_str(&format!(
                    "<system_prompt>\n{}\n</system_prompt>",
                    custom_prompt.trim()
                ));
            }
            out
        }
    }

    /// Re-pushes the current effective system prompt to a live API backend (e.g. after editing
    /// the session prompt or updating an endpoint default in Connections Manager).
    pub fn sync_live_system_prompt(&self, cfg: &Value) -> Result<bool, String> {
        let custom = self.effective_custom_system_prompt(cfg);
        let Some(live) = &self.live else {
            return Ok(true);
        };
        if backends::api::is_api_backend(&self.backend) {
            let reg = self
                .plugin_registry
                .clone()
                .unwrap_or_else(|| crate::plugins::PluginRegistry::discover(&self.cwd, cfg));
            let trusted = reg.project_trusted;
            let inc = self.effective_include_workspace_rules(cfg);
            let mut full = self.build_extra_system_prompt(&custom, inc, Some(&reg), trusted);
            if !self.orch_prompt_block.trim().is_empty() {
                if !full.is_empty() {
                    full.push_str("\n\n");
                }
                full.push_str(self.orch_prompt_block.trim());
            }
            live.set_option("system_prompt", &full)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Pushes updated context, auto-compact and tool round settings to a live API backend.
    pub fn sync_live_context_config(&self, cfg: &Value) -> Result<(), String> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        if !backends::api::is_api_backend(&self.backend) {
            return Ok(());
        }
        let text = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_default();
        let configured = backends::api::configured_context_window(&self.backend, cfg);
        live.set_option("context_window", &text(configured))?;
        let detected = backends::api::detected_context_window(&self.backend, &self.model, cfg);
        live.set_option("context_hint", &text(detected))?;
        let pct = match backends::api::endpoint_compact_at_pct(&self.backend, cfg) {
            None => "auto".to_string(),
            Some(0) => "off".to_string(),
            Some(n) => n.to_string(),
        };
        live.set_option("compact_at_pct", &pct)?;
        let limit = backends::api::endpoint_tool_round_limit(&self.backend, cfg);
        live.set_option("tool_round_limit", &text(limit.map(u64::from)))?;
        Ok(())
    }

    /// Updates the session's custom system prompt (and optional API workspace-rules override).
    /// Returns `Ok(true)` if applied immediately (or session not yet started), `Ok(false)` if a
    /// running CLI process requires restart for the change to take effect.
    pub fn set_system_prompt(
        &mut self,
        cfg: &Value,
        prompt: Option<String>,
        include_rules: Option<bool>,
    ) -> Result<bool, String> {
        self.system_prompt = prompt;
        self.include_workspace_rules = include_rules;
        self.sync_live_system_prompt(cfg)
    }

    pub(super) fn start(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        let folder = expand(if self.cwd.trim().is_empty() {
            "~"
        } else {
            self.cwd.trim()
        });
        self.cwd = Path::new(&folder)
            .real_path()
            .map_err(|e| format!("{folder}: {e}"))?
            .to_string_lossy()
            .into();
        if !Path::new(&self.cwd).is_dir() {
            return Err(format!("Not a folder: {}", self.cwd));
        }
        let is_api = backends::api::is_api_backend(&self.backend);
        let path_key = match self.backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "antigravity" => "agy_path",
            "acp" => "acp_command",
            b if backends::api::is_api_backend(b) => "",
            other => return Err(format!("Unknown backend: {other}")),
        };
        let args = if is_api {
            ""
        } else {
            cfg[format!("{}_args", self.backend)]
                .as_str()
                .unwrap_or_default()
        };
        let config_dir = crate::config_dir();
        if is_api && self.resume.is_empty() {
            self.ensure_archive_key();
        }
        let mut opts = StartOpts {
            auto_subagents: backends::subagents_in_auto(cfg) == "allow",
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            resume: if is_api && self.resume.is_empty() {
                self.archive_key.clone()
            } else {
                self.resume.clone()
            },
            model: self.model.clone(),
            effort: self.effort.clone(),
            program: if path_key.is_empty() {
                String::new()
            } else {
                expand(cfg[path_key].as_str().unwrap_or_default())
            },
            extra_args: shell_words::split(args)
                .map_err(|e| format!("Invalid extra arguments: {e}"))?,
            api_default_model: if is_api {
                backends::api::default_model_for_api(&self.backend, cfg)
            } else {
                String::new()
            },
            api_base_url: if is_api {
                backends::api::resolve_base_url(&self.backend, cfg)
            } else {
                String::new()
            },
            api_key: if is_api {
                backends::api::resolve_api_key_for_cfg(&config_dir, &self.backend, cfg, None)
            } else {
                String::new()
            },
            api_context_window: if is_api {
                backends::api::configured_context_window(&self.backend, cfg)
            } else {
                None
            },
            api_context_hint: if is_api {
                backends::api::detected_context_window(&self.backend, &self.model, cfg)
            } else {
                None
            },
            api_detect_context: is_api,
            api_compact_at_pct: if is_api {
                backends::api::endpoint_compact_at_pct(&self.backend, cfg)
            } else {
                None
            },
            api_tool_round_limit: if is_api {
                backends::api::endpoint_tool_round_limit(&self.backend, cfg)
            } else {
                None
            },
            ..Default::default()
        };
        // A stopped child may still be draining stdout when its replacement starts.
        let generation = self.generation;
        let notes = emit.clone();
        let post: Emit = Arc::new(move |mut event| {
            event["generation"] = json!(generation);
            emit(event);
        });
        let registry = crate::plugins::PluginRegistry::discover(&self.cwd, cfg);
        let trusted = crate::plugins::is_project_trusted(cfg, &self.cwd);
        let effective_custom = self.effective_custom_system_prompt(cfg);
        match self.backend.as_str() {
            "claude" => {
                opts.permission_mode = self.mode.clone();
                if !effective_custom.trim().is_empty() {
                    opts.system_prompt = effective_custom.trim().to_string();
                }
                if self.fork && !self.resume.is_empty() {
                    opts.extra_args.push("--fork-session".into());
                }
            }
            "codex" => {
                opts.sandbox = self.mode.clone();
            }
            _ => {
                opts.permission_mode = self.mode.clone();
                if is_api {
                    let inc = self.effective_include_workspace_rules(cfg);
                    opts.system_prompt = self.build_extra_system_prompt(
                        &effective_custom,
                        inc,
                        Some(&registry),
                        trusted,
                    );
                }
            }
        }
        opts.agent = self.agent.clone();
        let mut extra_servers = crate::mcp::merged_servers_for_session(&registry, cfg);
        if !self.agent.is_empty() {
            crate::mcp::select_servers(
                &mut extra_servers,
                registry.find_agent(&self.cwd, &self.agent).as_ref(),
            );
        }
        let warnings = crate::plugin_bridge::prepare_start_opts(
            &self.backend,
            &mut opts,
            &registry,
            &extra_servers,
            cfg,
            &config_dir,
        )?;
        self.mcp_file = opts.mcp_config.clone();
        for w in warnings {
            notes(json!({"kind": "note", "text": w, "generation": generation}));
        }
        let pre_orch_prompt_len = opts.system_prompt.len();
        self.orch_prompt_block.clear();
        if let Some(orch) = &self.orchestrator {
            orch.update_parent_context(ParentContext {
                backend: self.backend.clone(),
                model: self.model.clone(),
                effort: self.effort.clone(),
                mode: self.mode.clone(),
                cwd: self.cwd.clone(),
                trusted_project: trusted,
                cfg: cfg.clone(),
                config_dir: config_dir.clone(),
            });
            let orch_ctx = orch.orchestrator_context();
            let tab_key = orch.main_config_key();
            crate::plugin_bridge::inject_orchestrator_opts(
                &self.backend,
                &mut opts,
                &orch_ctx,
                &tab_key,
                &extra_servers,
                &config_dir,
            )?;
            if opts.system_prompt.len() > pre_orch_prompt_len {
                self.orch_prompt_block =
                    opts.system_prompt[pre_orch_prompt_len..].trim().to_string();
            }
            self.mcp_file = opts.mcp_config.clone();
        }
        opts.show_replay = self.needs_agent_replay();
        self.process_cost_usd = 0.0;
        let live: Arc<dyn Backend> = match self.backend.as_str() {
            "claude" => Arc::new(backends::claude::Claude::start(&opts, post)?),
            "codex" => Arc::new(backends::codex::Codex::start(&opts, post)?),
            b if backends::api::is_api_backend(b) => {
                Arc::new(backends::api::ApiBackend::start(&opts, post)?)
            }
            _ => Arc::new(backends::acp::Acp::start(&opts, post)?),
        };
        crate::plugin_bridge::fire_session_start(
            &registry,
            &self.backend,
            &self.cwd,
            trusted,
            self.tool_names.lapse_note(&notes),
        );
        self.plugin_registry = Some(registry);
        self.trusted_project = trusted;
        self.turns_sent = 0;
        self.live = Some(live);
        Ok(())
    }

    /// Looked up once, before this run writes its own archive of the conversation, which would then be found.
    pub(super) fn needs_agent_replay(&mut self) -> bool {
        if self.resume.is_empty() || !matches!(self.backend.as_str(), "acp" | "antigravity") {
            return false;
        }
        let (path, backend, resume) = (&self.history_path, &self.backend, &self.resume);
        *self.show_replay.get_or_insert_with(|| {
            path.is_empty()
                && (cfg!(test) || crate::history::find_for_backend(backend, resume).is_none())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::MockBackend;

    #[test]
    fn live_tool_round_limit_tracks_the_selected_endpoint_and_resets() {
        let mut cfg = json!({"api_endpoints": [
            {"id": "api-other", "name": "Other", "base_url": "http://localhost:1/v1", "tool_round_limit": 7},
            {"id": "api-local", "name": "Local", "base_url": "http://localhost:2/v1", "tool_round_limit": 128}
        ]});
        let mut tab = Session::new(&cfg);
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        tab.backend = "claude".into();
        tab.sync_live_context_config(&cfg).unwrap();
        assert!(mock.options.lock().unwrap().is_empty());

        tab.backend = "api-local".into();
        tab.sync_live_context_config(&cfg).unwrap();
        assert_eq!(mock.options.lock().unwrap()["tool_round_limit"], "128");
        cfg["api_endpoints"][1]["tool_round_limit"] = json!(0);
        tab.sync_live_context_config(&cfg).unwrap();
        assert_eq!(mock.options.lock().unwrap()["tool_round_limit"], "0");
        cfg["api_endpoints"][1]
            .as_object_mut()
            .unwrap()
            .remove("tool_round_limit");
        tab.sync_live_context_config(&cfg).unwrap();
        assert_eq!(mock.options.lock().unwrap()["tool_round_limit"], "");
    }

    #[test]
    fn live_api_team_and_inherited_options_follow_session_changes() {
        let tmp = crate::util::temp_dir("live-team");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.backend = "api-local".into();
        tab.cwd = tmp.to_string_lossy().into_owned();
        tab.system_prompt = Some("Keep this prompt".into());
        tab.include_workspace_rules = Some(false);
        tab.plugin_registry = Some(Default::default());
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        let mut team = crate::team_plan::TeamPlan::of_one(1);
        let orch = Arc::new(Orchestrator::in_process(
            crate::orchestrator::OrchestratorOptions {
                team: team.clone(),
                parent_ctx: ParentContext {
                    config_dir: tmp.clone(),
                    ..Default::default()
                },
                sock_path_override: Some(tmp.join("orch.sock")),
                worktree_base_override: Some(tmp.join("wt")),
                ..Default::default()
            },
        ));
        tab.orchestrator = Some(orch.clone());
        tab.sync_orchestrator_prompt(&cfg).unwrap();
        team.instructions = "Delegate reviews".into();
        team.workers[0].id = "reviewer".into();
        team.main_can_spawn = vec!["reviewer".into()];
        orch.update_team("review".into(), team);
        tab.sync_orchestrator_prompt(&cfg).unwrap();
        let prompt = mock.options.lock().unwrap()["system_prompt"].clone();
        assert!(prompt.contains("Keep this prompt"));
        assert!(prompt.contains("Delegate reviews"));
        assert!(prompt.contains("- reviewer ("));
        assert!(!prompt.contains("- worker ("));
        assert_eq!(prompt.matches("<orchestrator_instructions>").count(), 1);

        tab.set_model("new-model").unwrap();
        tab.set_effort("high").unwrap();
        tab.set_mode("chat").unwrap();
        let profiles = orch
            .dispatch_rpc("list_subagent_profiles", &json!({}))
            .unwrap();
        assert_eq!(profiles["profiles"][0]["model"], "new-model");
        assert_eq!(profiles["profiles"][0]["effort"], "high");

        orch.shutdown();
        let _ = std::fs::remove_dir_all(tmp);
    }
}
