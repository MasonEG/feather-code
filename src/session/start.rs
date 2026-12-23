//! Starting a backend process, and the model, effort and mode options of a running one.
use super::*;
use crate::platform::RealPath;

impl Session {
    pub(super) fn sync_parent_options(&self) {
        if let Some(orch) = &self.orchestrator {
            orch.update_parent_options(&self.model, &self.effort, &self.mode);
        }
    }

    /// Schema edits also affect live API sessions. CLI prompts are fixed at startup.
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

    /// Renders a read-only preview of the full effective system prompt for the System Prompt dialog.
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
        if let Some(orch) = &self.orchestrator {
            orch.update_parent_system_prompt(custom.trim().to_string());
        }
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
            "gemini" => "gemini_path",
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
                opts.agent = self.agent.clone();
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
        let warnings = crate::plugin_bridge::prepare_start_opts(
            &self.backend,
            &mut opts,
            &registry,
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
                system_prompt: effective_custom.trim().to_string(),
                trusted_project: trusted,
                cfg: cfg.clone(),
                config_dir: config_dir.clone(),
            });
            let orch_ctx = orch.orchestrator_context();
            let extra_servers = crate::mcp::merged_servers_for_session(&registry, cfg);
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
            "gemini" => Arc::new(backends::gemini::Gemini::start(&opts, post)?),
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
    fn live_api_schema_and_inherited_options_follow_session_changes() {
        let tmp = crate::util::temp_dir("live-schema");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.backend = "api-local".into();
        tab.cwd = tmp.to_string_lossy().into_owned();
        tab.system_prompt = Some("Keep this prompt".into());
        tab.include_workspace_rules = Some(false);
        tab.plugin_registry = Some(Default::default());
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());
        let mut schema = crate::orchestrator_schema::default_same_model();
        let orch = Arc::new(Orchestrator::in_process(
            crate::orchestrator::OrchestratorOptions {
                schema: schema.clone(),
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
        schema.orchestrator_instructions = "Delegate reviews".into();
        schema.workers[0].id = "reviewer".into();
        orch.update_schema("review".into(), schema);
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
