//! `spawn_subagent`: slot and limit checks, mode resolution and starting the child backend.

use super::*;
use crate::agent_catalog::{self, Request};

/// RAII guard removing a reserved `pending_spawns` slot on any pre-commit failure.
struct PendingSpawnGuard {
    state: Arc<(Mutex<OrchState>, Condvar)>,
    seq: usize,
    armed: bool,
}

impl PendingSpawnGuard {
    pub(super) fn new(state: Arc<(Mutex<OrchState>, Condvar)>, seq: usize) -> Self {
        Self {
            state,
            seq,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingSpawnGuard {
    fn drop(&mut self) {
        if self.armed {
            let (lock, cvar) = &*self.state;
            if let Ok(mut st) = lock.lock() {
                st.pending_spawns.remove(&self.seq);
            }
            cvar.notify_all();
            self.armed = false;
        }
    }
}

/// Default production backend spawner calling `Claude::start`, `Codex::start_worker`, `ApiBackend::start`, or `Acp::start`.
pub fn spawn_real_backend(opts: &StartOpts, emit: Emit) -> Result<Arc<dyn Backend>, String> {
    match opts.backend.as_str() {
        "claude" => Ok(Arc::new(Claude::start(opts, emit)?)),
        "codex" => Ok(Arc::new(Codex::start_worker(opts, emit)?)),
        "acp" | "antigravity" => Ok(Arc::new(Acp::start(opts, emit)?)),
        b if crate::backends::api::is_api_backend(b) => Ok(Arc::new(
            crate::backends::api::ApiBackend::start(opts, emit)?,
        )),
        other => Err(format!("Unknown backend: {other}")),
    }
}

/// The tools an API agent is limited to and those it is denied by its definition. Claude applies the lists itself, and
/// other agents have no such limits.
fn worker_tools(is_api: bool, agent: Option<&AgentDef>) -> (Vec<String>, Vec<String>) {
    // `Bash(git *)` can only mean all of Bash here.
    let names = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|t| t.split('(').next().unwrap_or_default().trim().to_string())
            .filter(|t| !t.is_empty() && t != "*")
            .collect()
    };
    match agent.filter(|_| is_api) {
        Some(a) => (names(&a.tools), names(&a.disallowed_tools)),
        None => Default::default(),
    }
}

/// Leaves out MCP servers that the limits do not allow, so they are not even started.
fn keep_allowed_servers(servers: &mut Value, is_api: bool, allow: &[String], deny: &[String]) {
    let Some(map) = servers.as_object_mut() else {
        return;
    };
    map.retain(|name, _| {
        let name = crate::mcp::tool_component(name);
        let whole = format!("mcp__{name}");
        !deny.contains(&whole)
            && (allow.is_empty()
                || allow.contains(&whole)
                || (is_api && allow.iter().any(|t| t.starts_with(&format!("{whole}__")))))
    });
}

impl OrchestratorInner {
    pub(super) fn spawn_subagent(
        self: &Arc<Self>,
        caller: &Caller,
        params: &Value,
    ) -> Result<Value, String> {
        if self.budget_exceeded.load(Ordering::Acquire) {
            return Err("Session cost/token budget cap exceeded".to_string());
        }
        let prompt_raw = params
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required 'prompt' parameter".to_string())?;
        if prompt_raw.trim().is_empty() {
            return Err("Subagent 'prompt' cannot be empty".to_string());
        }

        let requested_slot = params
            .get("slot_id")
            .or_else(|| params.get("profile_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let requested_agent = Request::from_params(params)?;
        let child_depth = caller.depth.saturating_add(1);
        let parent_id = caller.id.clone();
        let worktree_override = params.get("worktree").and_then(Value::as_bool);
        let label_override = params
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let (
            subagent_id,
            slot,
            team,
            session_ctx,
            parent_ctx,
            stop_epoch,
            mut pending_guard,
            pending_seq,
        ) = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();

            let slot = resolve_slot(&st.team, st.caller_slot(caller), requested_slot)?.clone();

            let max_depth = st.team.max_depth;
            if child_depth > max_depth {
                return Err(format!("Max orchestration depth ({max_depth}) exceeded"));
            }

            // What the child inherits comes from whoever calls: a helper of an isolated subagent works in that
            // subagent's worktree, never in the user's checkout.
            let session_ctx = st.parent_ctx.clone();
            let parent_ctx = st.caller_context(caller)?.into_owned();

            st.check_limit(&slot)?;

            st.next_seq += 1;
            let seq = st.next_seq;
            let id = format!("sub-{seq}");
            st.pending_spawns.insert(seq, slot.id.clone());
            let p_guard = PendingSpawnGuard::new(Arc::clone(&self.state), seq);
            (
                id,
                slot,
                st.team.clone(),
                session_ctx,
                parent_ctx,
                st.stop_epoch,
                p_guard,
                seq,
            )
        };

        let max_depth = team.max_depth;
        let label = label_override.unwrap_or_else(|| {
            if slot.label.trim().is_empty() {
                format!("{} ({})", slot.id, subagent_id)
            } else {
                format!("{} ({})", slot.label.trim(), subagent_id)
            }
        });

        // Discover plugins & resolve AgentDef (fail loudly if configured AgentDef is missing)
        // (from the session's folder: a subagent can write to its own, and hooks run outside its sandbox).
        let registry = PluginRegistry::discover(&session_ctx.cwd, &session_ctx.cfg);
        let agent_def: Option<AgentDef> = if let Some(agent_name) = slot
            .agent_def
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let def = registry
                .find_agent(&session_ctx.cwd, agent_name)
                .ok_or_else(|| format!("Configured agent definition '{agent_name}' not found"))?;
            if !def.extends.is_empty() {
                return Err(format!(
                    "The agent definition '{agent_name}' extends '{}', which was not found or extends it in turn",
                    def.extends
                ));
            }
            Some(def)
        } else {
            None
        };

        // Resolve backend, model, effort, permission_mode
        let limited = profiles::needs_tool_limits(&slot, agent_def.as_ref());
        let pick = agent_catalog::pick(
            &slot,
            profiles::spawner(&parent_ctx),
            &requested_agent,
            &parent_ctx.cfg,
            &|b| profiles::unready(b, limited, &parent_ctx),
        )?;
        let (model, effort) = profiles::worker_agent(&slot, &pick, &parent_ctx, agent_def.as_ref());
        let backend = pick.backend;

        let raw_mode = agent_def
            .as_ref()
            .map(|a| a.permission_mode.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(parent_ctx.mode.as_str());
        let permission_mode =
            crate::permission_modes::resolve_permission_mode(&backend, raw_mode, &parent_ctx.mode);
        let permission_mode = if parent_id.is_some() {
            cap_permission_mode(
                &backend,
                permission_mode,
                &parent_ctx.backend,
                &parent_ctx.mode,
            )
        } else {
            permission_mode
        };

        let is_api = crate::backends::api::is_api_backend(&backend);
        let (tools, disallowed_tools) = worker_tools(is_api, agent_def.as_ref());

        // Run SubagentStart hooks BEFORE creating worktree or spawning backend
        let hook_target = agent_def
            .as_ref()
            .map(|a| {
                if a.qualified_name.is_empty() {
                    a.name.clone()
                } else {
                    a.qualified_name.clone()
                }
            })
            .unwrap_or_else(|| slot.id.clone());
        if parent_ctx.trusted_project && crate::trust::lapsed(&session_ctx.cfg, &session_ctx.cwd) {
            // A SubagentStart hook that might have refused is no longer among them.
            return Err(crate::trust::LAPSED.to_string());
        }
        let start_entries = registry.hooks_for("SubagentStart");
        let start_payload = json!({
            "event": "SubagentStart",
            "subagent_id": subagent_id,
            "slot_id": slot.id,
            "label": label,
            "backend": backend,
            "model": model,
            "cwd": parent_ctx.cwd,
            "agent_name": agent_def.as_ref().map(|a| a.qualified_name.as_str()).unwrap_or(""),
            "depth": child_depth,
        });
        let hook_outcome = hooks::run_hooks_sync(
            &start_entries,
            "SubagentStart",
            &hook_target,
            &start_payload,
            &session_ctx.cwd,
            parent_ctx.trusted_project,
        );
        if hook_outcome.blocked {
            return Err(hook_outcome
                .reason
                .unwrap_or_else(|| "SubagentStart blocked by plugin hook".to_string()));
        }

        let use_worktree = worktree_override
            .unwrap_or_else(|| wants_worktree(agent_def.as_ref(), &parent_ctx.cwd));
        let mut wt_guard = WorktreeGuard {
            base: self.worktree_base.clone(),
            record: None,
        };
        let (effective_cwd, repo_root, worktree_path, base_oid) = if use_worktree {
            let (repo, wt, oid) = create_git_worktree(
                &parent_ctx.cwd,
                &self.worktree_base,
                self.tab_id,
                &subagent_id,
            )?;
            let record = worktrees::register(&self.worktree_base, &wt, oid.clone(), &label)
                .map_err(|e| {
                    let unused = worktrees::Record {
                        path: wt.clone(),
                        ..Default::default()
                    };
                    let _ = worktrees::discard(&self.worktree_base, &unused);
                    format!("Failed to record worktree {wt}: {e}")
                })?;
            wt_guard.record = Some(record);
            (wt.clone(), Some(repo), Some(wt), oid)
        } else {
            (parent_ctx.cwd.clone(), None, None, None)
        };

        // Construct StartOpts
        let path_key = match backend.as_str() {
            "codex" => "codex_path",
            "claude" => "claude_path",
            "antigravity" => "agy_path",
            "acp" => "acp_command",
            b if crate::backends::api::is_api_backend(b) => "",
            _ => "claude_path",
        };
        let extra_args_str = if is_api {
            ""
        } else {
            parent_ctx.cfg[format!("{backend}_args")]
                .as_str()
                .unwrap_or_default()
        };
        let extra_args = shell_words::split(extra_args_str).unwrap_or_default();

        let mut start_opts = StartOpts {
            auto_subagents: crate::backends::subagents_in_auto(&parent_ctx.cfg) == "allow",
            backend: backend.clone(),
            cwd: effective_cwd.clone(),
            model: model.clone(),
            effort: effort.clone(),
            program: if path_key.is_empty() {
                String::new()
            } else {
                crate::util::expand(parent_ctx.cfg[path_key].as_str().unwrap_or_default())
            },
            extra_args,
            tools,
            disallowed_tools,
            api_base_url: if is_api {
                crate::backends::api::resolve_base_url(&backend, &parent_ctx.cfg)
            } else {
                String::new()
            },
            api_key: if is_api {
                crate::backends::api::resolve_api_key_for_cfg(
                    &parent_ctx.config_dir,
                    &backend,
                    &parent_ctx.cfg,
                    None,
                )
            } else {
                String::new()
            },
            api_context_window: if is_api {
                crate::backends::api::configured_context_window(&backend, &parent_ctx.cfg)
            } else {
                None
            },
            api_context_hint: if is_api {
                crate::backends::api::detected_context_window(&backend, &model, &parent_ctx.cfg)
            } else {
                None
            },
            api_detect_context: is_api,
            api_compact_at_pct: if is_api {
                crate::backends::api::endpoint_compact_at_pct(&backend, &parent_ctx.cfg)
            } else {
                None
            },
            api_tool_round_limit: if is_api {
                crate::backends::api::endpoint_tool_round_limit(&backend, &parent_ctx.cfg)
            } else {
                None
            },
            ..Default::default()
        };
        if backend == "codex" {
            start_opts.sandbox = permission_mode.clone();
        } else {
            start_opts.permission_mode = permission_mode.clone();
        }
        if backend == "claude" && parent_ctx.cfg["mcp_enabled"].as_bool() == Some(true) {
            start_opts.strict_mcp = parent_ctx.cfg["mcp_strict"] != false;
        }

        // Attach AgentDef + all discovered agents for Claude, or prompt instructions for non-Claude
        if backend == "claude" {
            let all_agents = registry.all_agents(&session_ctx.cwd);
            let selected = agent_def
                .as_ref()
                .map(|a| a.qualified_name.as_str())
                .unwrap_or("");
            start_opts.agents_json = claude_agents_arg(&all_agents, selected)
                .0
                .unwrap_or_default();
            if let Some(def) = &agent_def {
                let qname = if def.qualified_name.is_empty() {
                    def.name.clone()
                } else {
                    def.qualified_name.clone()
                };
                start_opts.agent = qname;
                if start_opts.agent.is_empty() && !def.system_prompt.trim().is_empty() {
                    start_opts.system_prompt = def.system_prompt.clone();
                }
            }
        } else if is_api {
            if let Some(block) = agent_def
                .as_ref()
                .and_then(crate::plugin_bridge::format_agent_instructions)
            {
                start_opts.system_prompt = block;
            }
        }

        // Inject orchestrator MCP + env vars (+ orchestrator instructions if there is something it may start)
        let can_orchestrate = child_depth < max_depth && !team.spawnable(Some(&slot.id)).is_empty();
        let token = new_token()?;
        let orch_ctx = OrchestratorContext {
            token: token.clone(),
            sock_path: self.sock_path.to_string_lossy().into_owned(),
            depth: child_depth,
            max_depth: if can_orchestrate {
                max_depth
            } else {
                child_depth
            },
            parent_id: Some(subagent_id.clone()),
            instructions: team.instructions.clone(),
            slot_summary: format_slot_summary(&team, Some(&slot.id)),
            siblings_chat: team.siblings_chat,
            global_chat: team.global_chat,
        };
        let mut extra_servers = mcp::merged_servers_for_session(&registry, &parent_ctx.cfg);
        mcp::select_servers(&mut extra_servers, agent_def.as_ref());
        keep_allowed_servers(
            &mut extra_servers,
            is_api,
            &start_opts.tools,
            &start_opts.disallowed_tools,
        );
        let mcp_dir = if parent_ctx.config_dir.as_os_str().is_empty() {
            std::env::temp_dir().join(format!("feather-code-orch-{}", std::process::id()))
        } else {
            parent_ctx.config_dir.clone()
        };
        let tab_key = format!("p{}-t{}-{}", std::process::id(), self.tab_id, subagent_id);
        inject_orchestrator_opts(
            &backend,
            &mut start_opts,
            &orch_ctx,
            &tab_key,
            &extra_servers,
            &mcp_dir,
        )?;

        // Prepare turn-1 prompt (additionalContext -> agent instructions -> orchestrator instructions)
        let mut initial_prompt = prompt_raw.to_string();
        let extra_ctx: Vec<String> = hook_outcome
            .additional_context
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !extra_ctx.is_empty() {
            initial_prompt = format!("{}\n\n{}", extra_ctx.join("\n\n"), initial_prompt);
        }
        initial_prompt =
            prepend_agent_instructions(&backend, &initial_prompt, true, agent_def.as_ref());
        initial_prompt =
            prepend_orchestrator_instructions(&backend, &initial_prompt, true, &orch_ctx);

        let backend_handle = (self.spawner)(&start_opts, self.child_emit(&subagent_id, 0))?;

        let tool_limits;
        // Commit record to state BEFORE calling send() so synchronous mocks work cleanly
        let record_snapshot = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();
            // Everything may have been stopped while this child was starting; then it must not be left behind.
            let refused = if self.shutdown.load(Ordering::Acquire) {
                Some(SHUTTING_DOWN)
            } else if self.budget_exceeded.load(Ordering::Acquire) {
                Some("Session cost/token budget cap exceeded")
            } else if st.stop_epoch != stop_epoch
                || parent_id
                    .as_ref()
                    .is_some_and(|id| !st.subagents.iter().any(|r| &r.id == id && r.live.is_some()))
            {
                Some("Stopped while the subagent was starting")
            } else {
                None
            };
            if let Some(reason) = refused {
                drop(st);
                let pids = backend_handle.stop_groups();
                backend_handle.stop();
                worktrees::wait_for_exit(&pids, Instant::now() + EXIT_WAIT);
                return Err(reason.to_string());
            }
            tool_limits = (
                start_opts.tools.clone(),
                start_opts.disallowed_tools.clone(),
            );
            let rec = SubagentRecord {
                id: subagent_id.clone(),
                slot_id: slot.id.clone(),
                hook_target,
                label: label.clone(),
                parent_id,
                depth: child_depth,
                can_orchestrate,
                backend: backend.clone(),
                model: model.clone(),
                effort: effort.clone(),
                permission_mode: permission_mode.clone(),
                cwd: effective_cwd.clone(),
                worktree_path: worktree_path.clone(),
                repo_root,
                base_oid,
                status: "running".to_string(),
                active_counted: true,
                stop_hook_fired: false,
                turns_sent: 1,
                started_at: Instant::now(),
                finished_at: None,
                duration_ms: 0,
                output: String::new(),
                streaming_delta: false,
                error: None,
                tool_count: 0,
                live_lines: LiveLog::default(),
                running_tools: Vec::new(),
                last_event: Instant::now(),
                turn_active: false,
                approval_wait_ms: 0,
                usage: Value::Null,
                files_touched: Vec::new(),
                parent_cwd: session_ctx.cwd.clone(),
                trusted_project: parent_ctx.trusted_project,
                cfg: parent_ctx.cfg.clone(),
                live: Some(Arc::clone(&backend_handle)),
                parked: None,
                can_reopen: false,
                stopped_by: None,
                held: false,
                token,
                gen: 0,
                native_id: String::new(),
                start_opts,
                last_pids: Vec::new(),
                bg_tasks: 0,
                cost_base: 0.0,
                cost_seen: 0.0,
                delivered_to: HashSet::new(),
                worktree: wt_guard.record.clone(),
                finishing: false,
                settled: false,
                turn_start: 0,
                inbox: Vec::new(),
                peer_turns: 0,
                chat_seen: 0,
                heard_from: HashSet::new(),
                check: None,
                check_command: slot.check_command.trim().to_string(),
                check_retries: slot.check_retries,
                check_pid: None,
            };
            st.pending_spawns.remove(&pending_seq);
            pending_guard.disarm();
            st.subagents.push(rec);
            let snap = st.subagents[st.subagents.len() - 1].snapshot(&st);
            st.join_chats(&subagent_id);
            wt_guard.disarm();
            snap
        };

        (self.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": record_snapshot,
        }));
        self.log(
            "spawn",
            json!({
                "id": subagent_id,
                "parent_id": record_snapshot.parent_id,
                "slot_id": slot.id,
                "label": label,
                "backend": backend,
                "model": model,
                "effort": effort,
                "permission_mode": permission_mode,
                "tools": tool_limits.0,
                "disallowed_tools": tool_limits.1,
                "check_command": slot.check_command,
                "cwd": effective_cwd,
                "worktree_path": worktree_path,
                "prompt": prompt_raw,
            }),
        );

        if let Err(err) = backend_handle.send(&initial_prompt, &[]) {
            let pids = backend_handle.stop_groups();
            backend_handle.stop();
            let mut removed_wt: Option<worktrees::Record> = None;
            {
                let (lock, cvar) = &*self.state;
                let mut st = lock.lock().unwrap();
                if let Some(idx) = st.subagents.iter().position(|r| r.id == subagent_id) {
                    let mut rec = st.subagents.remove(idx);
                    removed_wt = rec.worktree.take();
                }
                cvar.notify_all();
            }
            if let Some(rec) = removed_wt {
                let busy = !worktrees::wait_for_exit(&pids, Instant::now() + EXIT_WAIT);
                worktrees::release(&self.worktree_base, rec, busy);
            }
            return Err(err);
        }
        self.stop_if_stopped(&subagent_id, &backend_handle)?;

        let mut res = json!({
            "id": subagent_id,
            "slot_id": slot.id,
            "label": label,
            "backend": backend,
            "model": model,
            "effort": effort,
            "permission_mode": permission_mode,
            "cwd": effective_cwd,
            "status": "running",
            "depth": child_depth,
        });
        if let Some(wt) = worktree_path {
            res["worktree_path"] = json!(wt);
        }
        Ok(res)
    }
}
