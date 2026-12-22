//! Starting a backend process, and the model, effort and mode options of a running one.
use super::*;

pub(super) fn expand(path: &str) -> String {
    if path == "~" {
        backends::home().to_string_lossy().into_owned()
    } else if let Some(rest) = path.strip_prefix("~/") {
        backends::home().join(rest).to_string_lossy().into_owned()
    } else {
        path.into()
    }
}

impl Session {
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
            if let Some(obj) = self.acp_modes.as_object_mut() {
                obj.insert("current".into(), json!(value));
            }
        }
        Ok(())
    }

    pub(super) fn start(&mut self, cfg: &Value, emit: Emit) -> Result<(), String> {
        let folder = expand(if self.cwd.trim().is_empty() {
            "~"
        } else {
            self.cwd.trim()
        });
        self.cwd = Path::new(&folder)
            .canonicalize()
            .map_err(|e| format!("{folder}: {e}"))?
            .to_string_lossy()
            .into();
        if !Path::new(&self.cwd).is_dir() {
            return Err(format!("Not a folder: {}", self.cwd));
        }
        let path_key = match self.backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "antigravity" => "agy_path",
            "gemini" => "gemini_path",
            "acp" => "acp_command",
            other => return Err(format!("Unknown backend: {other}")),
        };
        let args = cfg[format!("{}_args", self.backend)]
            .as_str()
            .unwrap_or_default();
        let mut opts = StartOpts {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            resume: self.resume.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            program: expand(cfg[path_key].as_str().unwrap_or_default()),
            extra_args: shell_words::split(args)
                .map_err(|e| format!("Invalid extra arguments: {e}"))?,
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
        match self.backend.as_str() {
            "claude" => {
                opts.permission_mode = self.mode.clone();
                opts.agent = self.agent.clone();
                if self.fork && !self.resume.is_empty() {
                    opts.extra_args.push("--fork-session".into());
                }
            }
            "codex" => {
                opts.sandbox = self.mode.clone();
            }
            _ => {
                opts.permission_mode = self.mode.clone();
            }
        }
        let config_dir = crate::config_dir();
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
            self.mcp_file = opts.mcp_config.clone();
        }
        opts.show_replay = self.needs_agent_replay();
        self.process_cost_usd = 0.0;
        let live: Arc<dyn Backend> = match self.backend.as_str() {
            "claude" => Arc::new(backends::claude::Claude::start(&opts, post)?),
            "codex" => Arc::new(backends::codex::Codex::start(&opts, post)?),
            "gemini" => Arc::new(backends::gemini::Gemini::start(&opts, post)?),
            _ => Arc::new(backends::acp::Acp::start(&opts, post)?),
        };
        crate::plugin_bridge::fire_session_start(&registry, &self.backend, &self.cwd, trusted, self.tool_names.lapse_note(&notes));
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
