//! `spawn_subagent`: slot and limit checks, mode resolution and starting the child backend.

use super::*;
use crate::tool_policy::narrow;

/// RAII guard rolling back a reserved `global_active` slot on any pre-commit failure.
pub(super) struct ActiveSlotGuard {
    counter: Arc<AtomicUsize>,
    armed: bool,
}

impl ActiveSlotGuard {
    pub(super) fn new(counter: Arc<AtomicUsize>) -> Self {
        Self {
            counter,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        if self.armed {
            self.counter.fetch_sub(1, Ordering::AcqRel);
            self.armed = false;
        }
    }
}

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

/// Default production backend spawner calling `Claude::start`, `Codex::start`, `Gemini::start`, `ApiBackend::start`, or `Acp::start`.
pub fn spawn_real_backend(opts: &StartOpts, emit: Emit) -> Result<Arc<dyn Backend>, String> {
    match opts.backend.as_str() {
        "claude" => Ok(Arc::new(Claude::start(opts, emit)?)),
        "codex" => Ok(Arc::new(Codex::start(opts, emit)?)),
        "gemini" => Ok(Arc::new(Gemini::start(opts, emit)?)),
        "acp" | "antigravity" => Ok(Arc::new(Acp::start(opts, emit)?)),
        b if crate::backends::api::is_api_backend(b) => Ok(Arc::new(
            crate::backends::api::ApiBackend::start(opts, emit)?,
        )),
        other => Err(format!("Unknown backend: {other}")),
    }
}

pub(super) fn reserve_global_slot(
    counter: &Arc<AtomicUsize>,
    cap_enabled: bool,
    cap: usize,
) -> Result<ActiveSlotGuard, String> {
    if cap_enabled {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= cap {
                return Err(format!("Concurrent max cap reached ({cur}/{cap})"));
            }
            match counter.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    } else {
        counter.fetch_add(1, Ordering::AcqRel);
    }
    Ok(ActiveSlotGuard::new(Arc::clone(counter)))
}

/// The tools a worker is limited to and those it is denied: its slot's, within those of the agent that starts it.
fn worker_tools(
    slot: &WorkerSlot,
    backend: &str,
    is_api: bool,
    agent: Option<&AgentDef>,
    caller: &(Vec<String>, Vec<String>),
) -> Result<(Vec<String>, Vec<String>), String> {
    // Claude applies an agent definition's own lists itself. Elsewhere `Bash(git *)` can only mean all of Bash.
    let names = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|t| t.split('(').next().unwrap_or_default().trim().to_string())
            .filter(|t| is_api && !t.is_empty() && t != "*")
            .collect()
    };
    let (def_allow, def_deny) = agent.map_or_else(Default::default, |a| {
        (names(&a.tools), names(&a.disallowed_tools))
    });
    let own = narrow(
        (&slot.tools, &slot.disallowed_tools),
        (&def_allow, &def_deny),
    )?;
    let limits = narrow((&caller.0, &caller.1), (&own.0, &own.1))?;
    if (!limits.0.is_empty() || !limits.1.is_empty()) && backend != "claude" && !is_api {
        return Err(format!(
            "Worker '{}' has tool limits, which {backend} cannot enforce. Use Claude or an API connection for it, or remove the limits.",
            slot.id
        ));
    }
    Ok(limits)
}

/// Leaves out MCP servers that the limits do not allow, so they are not even started.
fn keep_allowed_servers(servers: &mut Value, allow: &[String], deny: &[String]) {
    let Some(map) = servers.as_object_mut() else {
        return;
    };
    map.retain(|name, _| {
        // Claude Code's tool names replace what is not a letter, digit, "_" or "-".
        let name: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "_-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let whole = format!("mcp__{name}");
        !deny.contains(&whole) && (allow.is_empty() || allow.contains(&whole))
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
            schema_snapshot,
            session_ctx,
            parent_ctx,
            stop_epoch,
            caller_limits,
            mut pending_guard,
            mut slot_guard,
            pending_seq,
        ) = {
            let (lock, _) = &*self.state;
            let mut st = lock.lock().unwrap();

            // 1. Resolve worker slot
            let slot = resolve_slot(&st.schema, requested_slot)?.clone();

            // 2. Depth check (saturating to prevent overflow/wraparound bypass)
            let max_depth = st.schema.max_depth.max(1);
            if child_depth > max_depth {
                return Err(format!("Max orchestration depth ({max_depth}) exceeded"));
            }

            // What the child inherits comes from whoever calls: a helper of an isolated subagent works in that
            // subagent's worktree, never in the user's checkout.
            let session_ctx = st.parent_ctx.clone();
            let parent_ctx = st.caller_context(caller)?.into_owned();

            let caller_limits = st
                .subagents
                .iter()
                .find(|r| Some(&r.id) == caller.id.as_ref())
                .map(|r| {
                    let o = &r.start_opts;
                    (o.tools.clone(), o.disallowed_tools.clone())
                })
                .unwrap_or_default();

            // 3. Fast concurrent cap check (matches §4.3 order without transient global_active spikes)
            if st.schema.concurrent_cap_enabled {
                let cur = self.global_active.load(Ordering::Acquire);
                if cur >= st.schema.concurrent_cap {
                    return Err(format!(
                        "Concurrent max cap reached ({cur}/{})",
                        st.schema.concurrent_cap
                    ));
                }
            }

            // 4. Per-session limit check (including in-flight pending spawns)
            let effective_session_limit = st.schema.session_limit.max(1);
            let session_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running")
                .count()
                + st.pending_spawns.len();
            if session_active >= effective_session_limit {
                return Err(format!(
                    "Per-session subagent limit reached ({session_active}/{effective_session_limit})"
                ));
            }

            // 5. Per-slot limit check (including in-flight pending spawns for this slot)
            let slot_active = st
                .subagents
                .iter()
                .filter(|r| r.active_counted && r.status == "running" && r.slot_id == slot.id)
                .count()
                + st.pending_spawns
                    .values()
                    .filter(|sid| *sid == &slot.id)
                    .count();
            let effective_slot_limit = slot.effective_session_limit(effective_session_limit);
            if slot_active >= effective_slot_limit {
                return Err(format!(
                    "Slot '{}' session limit reached ({slot_active}/{effective_slot_limit})",
                    slot.id
                ));
            }
            if let Some(slot_cap) = slot.concurrent_limit {
                if slot_active >= slot_cap {
                    return Err(format!(
                        "Slot '{}' concurrent limit reached ({slot_active}/{slot_cap})",
                        slot.id
                    ));
                }
            }

            // 6. Atomic Concurrent Max Cap CAS reservation (with RAII rollback)
            let guard = reserve_global_slot(
                &self.global_active,
                st.schema.concurrent_cap_enabled,
                st.schema.concurrent_cap,
            )?;

            st.next_seq += 1;
            let seq = st.next_seq;
            let id = format!("sub-{seq}");
            st.pending_spawns.insert(seq, slot.id.clone());
            let p_guard = PendingSpawnGuard::new(Arc::clone(&self.state), seq);
            (
                id,
                slot,
                st.schema.clone(),
                session_ctx,
                parent_ctx,
                st.stop_epoch,
                caller_limits,
                p_guard,
                guard,
                seq,
            )
        };

        let max_depth = schema_snapshot.max_depth.max(1);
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
            Some(def)
        } else {
            None
        };

        // Resolve backend, model, effort, permission_mode
        let backend = if slot.inherit_parent || slot.backend.trim().is_empty() {
            if parent_ctx.backend.trim().is_empty() {
                "claude".to_string()
            } else {
                parent_ctx.backend.trim().to_string()
            }
        } else {
            slot.backend.trim().to_string()
        };

        let model = profiles::worker_model(&slot, &backend, &parent_ctx, agent_def.as_ref());

        let effort = if slot.inherit_parent {
            parent_ctx.effort.clone()
        } else if !slot.effort.trim().is_empty() {
            slot.effort.trim().to_string()
        } else if let Some(e) = agent_def
            .as_ref()
            .map(|a| a.effort.trim())
            .filter(|s| !s.is_empty())
        {
            e.to_string()
        } else {
            parent_ctx.effort.clone()
        };

        let raw_mode = slot
            .permission_mode
            .as_opt_str()
            .or_else(|| schema_snapshot.permission_mode.as_opt_str())
            .or_else(|| {
                agent_def
                    .as_ref()
                    .map(|a| a.permission_mode.trim())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(parent_ctx.mode.as_str());
        let permission_mode = crate::orchestrator_schema::resolve_permission_mode(
            &backend,
            raw_mode,
            &parent_ctx.mode,
        );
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
        let (tools, disallowed_tools) =
            worker_tools(&slot, &backend, is_api, agent_def.as_ref(), &caller_limits)?;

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

        // Worktree isolation (if enabled by slot, override, or AgentDef)
        let use_worktree = worktree_override.unwrap_or(slot.worktree_isolation)
            || agent_def
                .as_ref()
                .is_some_and(|a| a.isolation.eq_ignore_ascii_case("worktree"));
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
            "gemini" => "gemini_path",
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

        // Resolve per-worker custom/inherited system prompt
        let endpoint_default = if is_api {
            crate::backends::api::endpoint_system_prompt(&backend, &parent_ctx.cfg)
        } else {
            String::new()
        };
        let worker_prompt =
            slot.resolve_system_prompt(&parent_ctx.system_prompt, &endpoint_default);
        if !worker_prompt.is_empty() && (backend == "claude" || is_api) {
            if !start_opts.system_prompt.trim().is_empty() {
                start_opts.system_prompt.push_str("\n\n");
            }
            start_opts.system_prompt.push_str(&worker_prompt);
        }

        // Inject orchestrator MCP + env vars (+ orchestrator instructions if inherited & depth < max_depth)
        let can_orchestrate = slot.inherit_orchestrator_instructions && child_depth < max_depth;
        let token = new_token()?;
        let orch_ctx = OrchestratorContext {
            token: token.clone(),
            sock_path: self.sock_path.to_string_lossy().into_owned(),
            depth: child_depth,
            max_depth: if slot.inherit_orchestrator_instructions {
                max_depth
            } else {
                child_depth
            },
            parent_id: Some(subagent_id.clone()),
            instructions: if slot.inherit_orchestrator_instructions {
                schema_snapshot.orchestrator_instructions.clone()
            } else {
                String::new()
            },
            slot_summary: format_slot_summary(&schema_snapshot),
            peer_messaging: schema_snapshot.peer_messaging,
            contacts_everyone: schema_snapshot.peer_messaging
                && slot.contacts == ContactScope::Everyone,
            siblings_chat: schema_snapshot.peer_messaging && schema_snapshot.siblings_chat,
            global_chat: schema_snapshot.peer_messaging && schema_snapshot.global_chat,
        };
        let mut extra_servers = mcp::merged_servers_for_session(&registry, &parent_ctx.cfg);
        keep_allowed_servers(
            &mut extra_servers,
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

        // Prepare turn-1 prompt (additionalContext -> system prompt -> agent instructions -> orchestrator instructions)
        let mut initial_prompt = prompt_raw.to_string();
        let extra_ctx: Vec<String> = hook_outcome
            .additional_context
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .collect();
        if !extra_ctx.is_empty() {
            initial_prompt = format!("{}\n\n{}", extra_ctx.join("\n\n"), initial_prompt);
        }
        if !worker_prompt.is_empty() && backend != "claude" && !is_api {
            let block = format!("<system_prompt>\n{worker_prompt}\n</system_prompt>");
            if initial_prompt.is_empty() {
                initial_prompt = block;
            } else {
                initial_prompt = format!("{block}\n\n{initial_prompt}");
            }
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
                system_prompt: worker_prompt,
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
                live_lines: Vec::new(),
                files_touched: Vec::new(),
                parent_cwd: session_ctx.cwd.clone(),
                trusted_project: parent_ctx.trusted_project,
                cfg: parent_ctx.cfg.clone(),
                live: Some(Arc::clone(&backend_handle)),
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
                contacts_everyone: slot.contacts == ContactScope::Everyone,
                heard_from: HashSet::new(),
                check: None,
                check_command: slot.check_command.trim().to_string(),
                check_retries: slot.check_retries,
                check_pid: None,
            };
            let snap = rec.snapshot();
            st.pending_spawns.remove(&pending_seq);
            pending_guard.disarm();
            st.subagents.push(rec);
            st.join_chats(&subagent_id);
            slot_guard.disarm();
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
                    if rec.active_counted {
                        rec.active_counted = false;
                        self.global_active.fetch_sub(1, Ordering::AcqRel);
                    }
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
