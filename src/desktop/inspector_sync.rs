//! Fills the inspector from the active tab and from files on disk.
use super::*;

fn format_checkpoint_age(ts_secs: u64) -> String {
    if ts_secs == 0 {
        return String::new();
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let diff = now.saturating_sub(ts_secs);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else {
        format!("{}h ago", diff / 3600)
    }
}

/// Minutes east of UTC from `date +%z`, such as `-0600`.
fn parse_utc_offset(text: &str) -> Option<i32> {
    let text = text.trim();
    let sign = match text.get(..1)? {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let digits = text.get(1..)?;
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i32 = digits.parse().ok()?;
    Some(sign * (n / 100 * 60 + n % 100))
}

/// Asked once. `None` where there is no `date` command, as on Windows.
fn utc_offset_min() -> Option<i32> {
    static OFFSET: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *OFFSET.get_or_init(|| {
        if cfg!(windows) {
            return None;
        }
        let out = crate::platform::command("date").arg("+%z").output().ok()?;
        parse_utc_offset(&String::from_utf8_lossy(&out.stdout))
    })
}

/// Longest permission request shown in the inspector.
const MAX_PERMISSION_TEXT: usize = 16 * 1024;

/// What a permission request is for: the reason first, then always the tool and its input.
fn permission_summary(tool: &str, reason: &str, input: &Value) -> String {
    let input = match input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()),
    };
    let mut text = reason.trim().to_owned();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(tool);
    if !input.is_empty() {
        text.push_str(":\n");
        text.push_str(&input);
    }
    if text.len() > MAX_PERMISSION_TEXT {
        let mut cut = MAX_PERMISSION_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let rest = text.len() - cut;
        text.truncate(cut);
        text.push_str(&format!("\n… {rest} more bytes not shown"));
    }
    text
}

/// What the inspector shows from files on disk, kept so the 3-second refresh does not rescan them.
pub(crate) struct InspectorScan {
    cwd: String,
    backend: String,
    cfg: Value,
    at: Instant,
    plugins_summary: String,
    mcp_names: Vec<String>,
    agents: Vec<String>,
    schemas: Vec<(String, String)>,
    pub(super) context: Vec<git_ops::ContextEntry>,
}

impl InspectorScan {
    /// Changes made in the app clear the scan; this bounds how long outside edits go unseen.
    const MAX_AGE: Duration = Duration::from_secs(20);

    fn is_current(&self, cwd: &str, backend: &str, cfg: &Value, now: Instant) -> bool {
        self.cwd == cwd
            && self.backend == backend
            && now.saturating_duration_since(self.at) < Self::MAX_AGE
            && self.cfg == *cfg
    }

    fn read(cwd: &str, backend: &str, cfg: &Value) -> Self {
        let reg = plugins::PluginRegistry::discover(cwd, cfg);
        let enabled: Vec<String> = reg.enabled_plugins().iter().map(|p| p.id.clone()).collect();
        Self {
            cwd: cwd.into(),
            backend: backend.into(),
            cfg: cfg.clone(),
            at: Instant::now(),
            plugins_summary: if enabled.is_empty() {
                "None".to_string()
            } else {
                format!("{} ({})", enabled.len(), enabled.join(", "))
            },
            mcp_names: mcp::merged_servers_for_session(&reg, cfg)
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| v["enabled"].as_bool() == Some(true))
                .map(|(k, _)| k.clone())
                .collect(),
            agents: reg
                .all_agents(cwd)
                .into_iter()
                .map(|a| a.qualified_name)
                .collect(),
            schemas: orchestrator_schema::discover_schemas_with_cfg(cwd, &config_dir(), cfg)
                .into_iter()
                .map(|ls| (ls.slug, ls.schema.name))
                .collect(),
            context: git_ops::discover_active_context(cwd, backend, &reg),
        }
    }
}

impl Desktop {
    pub(super) fn schedule_changes_refresh(&mut self, tab_idx: usize, immediate: bool) {
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            let target = if immediate {
                Instant::now()
            } else {
                Instant::now() + Duration::from_millis(250)
            };
            tab.changes_due = Some(target);
        }
    }

    pub(crate) fn drain_changes_due(&mut self) {
        let now = Instant::now();
        for tab in &mut self.tabs {
            let Some(due) = tab.changes_due else {
                continue;
            };
            // One collector per tab: a later request waits for the running one.
            if now < due || tab.changes_running {
                continue;
            }
            tab.changes_running = true;
            tab.changes_due = None;
            tab.changes_gen = tab.changes_gen.wrapping_add(1);
            let tab_id = tab.id;
            let gen = tab.changes_gen;
            let cwd = tab.session.cwd.clone();
            let attribution = tab.session.attribution.clone();
            let worktrees: Vec<(String, String, PathBuf, Option<String>)> = tab
                .session
                .orchestrator
                .as_ref()
                .map(|o| {
                    o.worktree_records()
                        .into_iter()
                        .map(|r| {
                            let label = if r.label.trim().is_empty() {
                                r.subagent_id.clone()
                            } else {
                                r.label
                            };
                            (
                                r.subagent_id,
                                label,
                                PathBuf::from(r.worktree_path),
                                r.base_oid,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let tx = self.tx;
            std::thread::spawn(move || {
                let snap =
                    inspector::collect_changes_snapshot_with_base(&cwd, &worktrees, &attribution);
                tx.send(Action::ChangesLoaded(tab_id, gen, snap));
            });
        }
    }

    pub(super) fn sync_inspector(&mut self) {
        self.sync_inspector_status();
        self.sync_inspector_subagents();
        if let Some(snap) = &self.tabs[self.active].changes_snapshot {
            self.ui.inspector.set_changes(snap);
        } else {
            self.ui.inspector.set_changes(&ChangesSnapshot {
                cwd: self.tabs[self.active].session.cwd.clone(),
                refreshed_label: "Pending…".to_string(),
                loading: true,
                ..Default::default()
            });
        }
    }

    pub(super) fn scan_for_inspector(&mut self) -> std::rc::Rc<InspectorScan> {
        let s = &self.tabs[self.active].session;
        if let Some(scan) = &self.inspector_scan {
            if scan.is_current(&s.cwd, &s.backend, &self.cfg, Instant::now()) {
                return scan.clone();
            }
        }
        let scan = std::rc::Rc::new(InspectorScan::read(&s.cwd, &s.backend, &self.cfg));
        self.inspector_scan = Some(scan.clone());
        scan
    }

    pub(crate) fn sync_inspector_status(&mut self) {
        self.ui.last_schema_slug = self.tabs[self.active].session.schema.clone();
        // Opening the inspector refreshes it.
        if !self.ui.inspector_open {
            return;
        }
        let scan = self.scan_for_inspector();
        let tab = &self.tabs[self.active];
        let s = &tab.session;
        let plugins_summary = scan.plugins_summary.clone();
        let mut mcp_names = scan.mcp_names.clone();
        if s.orchestrator.is_some() && !mcp_names.iter().any(|n| n == "feather-orchestrator") {
            mcp_names.push("feather-orchestrator".to_string());
        }
        let mcp_summary = if mcp_names.is_empty() {
            "None".to_string()
        } else {
            format!("{} ({})", mcp_names.len(), mcp_names.join(", "))
        };

        let effort = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_effort["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.effort)
                .to_string()
        } else {
            s.effort.clone()
        };
        let mode = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_modes["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.mode)
                .to_string()
        } else {
            s.mode.clone()
        };

        let state_label = if tab.replay.is_some() {
            "Loading history"
        } else if s.running {
            "Running"
        } else if s.exited && s.live.is_none() {
            "Exited"
        } else if s.live.is_none() && connections::quick_warning(&s.backend, &self.cfg).is_some() {
            "Not connected"
        } else {
            "Ready"
        }
        .to_string();

        let pid = s.live.as_ref().and_then(|b| b.pids().into_iter().next());
        let schema_choices = scan.schemas.clone();

        let mut pending_permissions: Vec<PendingPermissionItem> = s
            .pending_main_perms
            .iter()
            .map(|p| {
                let summary = permission_summary(&p.tool, &p.reason, &p.input);
                PendingPermissionItem {
                    request_id: p.request_id.clone(),
                    subagent_id: None,
                    source_label: "Main".to_string(),
                    tool_name: p.tool.clone(),
                    summary,
                }
            })
            .collect();
        if let Some(o) = &s.orchestrator {
            pending_permissions.extend(o.pending_permissions().into_iter().map(|p| {
                let summary = permission_summary(&p.tool, &p.reason, &p.input);
                PendingPermissionItem {
                    request_id: p.request_id,
                    subagent_id: Some(p.subagent_id),
                    source_label: p.subagent_label,
                    tool_name: p.tool,
                    summary,
                }
            }));
        }

        let eff_budget = s.effective_budget(&self.cfg);
        let context = s.context_use();
        let context_tooltip = match context {
            Some(c) if c.compact_at > 0 => format!(
                "{} tokens in use. The agent compacts by itself at {}.",
                c.used,
                session::short_tokens(c.compact_at)
            ),
            Some(c) => format!("{} tokens in use", c.used),
            None => "This agent has not said how full its context is".into(),
        };
        let checkpoints: Vec<CheckpointListItem> = s
            .checkpoints
            .iter()
            .map(|cp| CheckpointListItem {
                turn_index: cp.turn_index,
                label: cp.label.clone(),
                timestamp_label: format_checkpoint_age(cp.timestamp_secs),
                has_storage: cp.storage.is_usable(),
            })
            .collect();
        let context_entries = scan.context.clone();

        let data = InspectorStatusData {
            backend: s.backend.clone(),
            connection_label: ui::backend_label(&s.backend, &self.cfg),
            model: s.model.clone(),
            effort,
            mode,
            plugin_agent: s.agent.clone(),
            schema_slug: s.schema.clone(),
            has_custom_system_prompt: s.has_custom_system_prompt(&self.cfg),
            live_locked: s.live.is_some(),
            backend_choices: ui::backend_choices_for(&s.backend, &self.cfg),
            model_choices: ui::model_list_for(tab, &self.cfg),
            effort_choices: ui::effort_choices_for(s, &s.model),
            mode_choices: ui::mode_choices_for(s),
            agent_choices: scan.agents.clone(),
            schema_choices,
            state_label,
            native_session_id: s.resume.clone(),
            pid,
            rss_kb: if pid.is_some() { tab.rss_kb } else { None },
            input_tokens: s.input_tokens.saturating_add(s.subagent_input_tokens),
            output_tokens: s.output_tokens.saturating_add(s.subagent_output_tokens),
            billed_tokens: s.total_billed_tokens(),
            cache_read_tokens: s.cache_read_tokens,
            cache_write_tokens: s.cache_write_tokens,
            total_cost_usd: s.total_cost_usd(),
            last_duration_ms: s.last_duration_ms,
            rate_limits_summary: s.rate_limits_summary.clone(),
            context_label: context.map(|c| c.label()).unwrap_or_default(),
            context_tooltip,
            context_used: context.map(|c| c.used).unwrap_or(0),
            context_window: context.map(|c| c.window).unwrap_or(0),
            context_compact_at: context.map(|c| c.compact_at).unwrap_or(0),
            can_compact: s.compact_command().is_some(),
            can_shorten: !s.running && !s.resume.is_empty(),
            budget_warn_cost: eff_budget.warn_cost_usd,
            budget_max_cost: eff_budget.max_cost_usd,
            budget_warn_tokens: eff_budget.warn_tokens,
            budget_max_tokens: eff_budget.max_tokens,
            budget_warned: s.budget.warned,
            budget_exceeded: s.is_budget_exceeded(),
            budget_unpriced: s.unpriced_backends(),
            plugins_summary,
            mcp_summary,
            pending_permissions,
            checkpoints,
            context_entries,
        };
        self.ui.inspector.set_status(&data);
    }

    pub(super) fn sync_inspector_subagents(&mut self) {
        if !self.ui.inspector_open {
            return;
        }
        let s = &self.tabs[self.active].session;
        let mut items: Vec<SubagentListItem> = Vec::new();
        let (usage_summary, slot_usage) = if let Some(orch) = &s.orchestrator {
            let (_slug, schema) = orch.schema_snapshot();
            let global = orch.global_active_count();
            let session_active = orch.session_active_count();
            let cap_str = if schema.concurrent_cap_enabled {
                format!("{global}/{}", schema.concurrent_cap)
            } else {
                format!("{global} (cap disabled)")
            };
            let usage = format!(
                "Cap: {cap_str} · Session: {session_active}/{}",
                schema.session_limit.max(1)
            );
            let slots: Vec<(String, usize, usize)> = orch
                .active_slot_counts()
                .into_iter()
                .map(|su| (su.slot_id, su.active, su.limit))
                .collect();
            for snap in orch.subagent_snapshots() {
                let transcript = if snap.live_lines.is_empty() {
                    snap.output.clone()
                } else {
                    snap.live_lines.join("\n")
                };
                items.push(SubagentListItem {
                    id: snap.id,
                    slot_id: snap.slot_id,
                    label: snap.label,
                    status: snap.status,
                    backend: snap.backend,
                    model: snap.model,
                    tool_count: snap.tool_count,
                    is_native: false,
                    cwd: snap.cwd,
                    worktree_path: snap.worktree_path,
                    transcript,
                    output: snap.output,
                    error: snap.error,
                    duration_ms: snap.duration_ms,
                    files_touched: snap.files_touched,
                    cost: snap.cost_usd.map(|c| format!("${c:.4}")),
                    check: snap.check,
                    unread: snap.unread,
                    needs_approval: snap.activity == "waiting_for_approval",
                    resumable: snap.resumable,
                });
            }
            (usage, slots)
        } else {
            ("Cap: — · Session: —".to_string(), Vec::new())
        };

        for trace in s.native_subagent_list() {
            items.push(SubagentListItem {
                id: trace.tool_use_id.clone(),
                slot_id: trace.subagent_type.clone(),
                label: trace.label.clone(),
                status: trace.status.clone(),
                backend: s.backend.clone(),
                model: if trace.model.is_empty() {
                    s.model.clone()
                } else {
                    trace.model.clone()
                },
                tool_count: trace.tool_count,
                is_native: true,
                cwd: s.cwd.clone(),
                worktree_path: None,
                transcript: trace.transcript.clone(),
                output: trace.output.clone(),
                error: trace.error.clone(),
                duration_ms: trace.duration_ms,
                files_touched: trace.files_touched.clone(),
                ..Default::default()
            });
        }

        let chats = s
            .orchestrator
            .as_ref()
            .map(|o| o.chats())
            .unwrap_or_default();
        let data = SubagentsViewData {
            utc_offset_min: (!chats.is_empty()).then(utc_offset_min).flatten(),
            chats,
            context: self.tabs[self.active].id.to_string(),
            usage_summary,
            slot_usage,
            items,
            run_log: s.orchestrator.as_ref().and_then(|o| o.run_log_path()),
        };
        self.ui.inspector.set_subagents(&data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_offsets_parse() {
        assert_eq!(parse_utc_offset("+0000\n"), Some(0));
        assert_eq!(parse_utc_offset("-0600"), Some(-360));
        assert_eq!(parse_utc_offset("+0530"), Some(330));
        assert_eq!(parse_utc_offset("CET"), None);
        assert_eq!(parse_utc_offset("+05"), None);
        assert_eq!(parse_utc_offset(""), None);
    }

    #[test]
    fn plugin_schema_discovery_with_cfg_respects_enablement() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("feather-m7-schema-{}-{nanos}", std::process::id()));
        let proj = root.join("proj");
        let cfg_dir = root.join("cfg");
        let plug = proj.join(".feather-code/plugins/myplug");
        std::fs::create_dir_all(plug.join(".feather-code")).unwrap();
        std::fs::create_dir_all(plug.join("schemas")).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            plug.join(".feather-code/plugin.json"),
            r#"{"name":"myplug","version":"0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            plug.join("schemas/custom-team.json"),
            r#"{"name":"Custom Team","workers":[{"id":"w1","label":"W1"}]}"#,
        )
        .unwrap();

        let enabled_cfg = trust::trusting(&proj);
        assert!(orchestrator_schema::load_schema_with_cfg(
            "custom-team",
            &proj.to_string_lossy(),
            &cfg_dir,
            &enabled_cfg
        )
        .is_some());
        assert!(orchestrator_schema::discover_schemas_with_cfg(
            &proj.to_string_lossy(),
            &cfg_dir,
            &enabled_cfg
        )
        .iter()
        .any(|s| s.slug == "custom-team"));

        let mut disabled_cfg = enabled_cfg.clone();
        plugins::set_plugin_enabled(&mut disabled_cfg, "myplug", false);
        assert!(orchestrator_schema::load_schema_with_cfg(
            "custom-team",
            &proj.to_string_lossy(),
            &cfg_dir,
            &disabled_cfg
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn permission_summary_always_shows_tool_and_input() {
        let input = json!({"command": "rm -rf build"});
        let text = permission_summary("Bash", " Clean up ", &input);
        assert!(text.starts_with("Clean up\n\nBash:\n"));
        assert!(text.contains("rm -rf build"));
        assert_eq!(permission_summary("Read", "", &Value::Null), "Read");
        assert_eq!(permission_summary("Run", "", &json!("ls")), "Run:\nls");
        let long = permission_summary("Bash", "", &json!("é".repeat(20_000)));
        assert!(long.len() < MAX_PERMISSION_TEXT + 60);
        assert!(long.ends_with("more bytes not shown"));
    }

    #[test]
    fn inspector_scan_expires_with_age_and_context() {
        let cfg = json!({"a": 1});
        let scan = InspectorScan {
            cwd: "/p".into(),
            backend: "claude".into(),
            cfg: cfg.clone(),
            at: Instant::now(),
            plugins_summary: String::new(),
            mcp_names: vec![],
            agents: vec![],
            schemas: vec![],
            context: vec![],
        };
        let now = scan.at + Duration::from_secs(3);
        assert!(scan.is_current("/p", "claude", &cfg, now));
        assert!(!scan.is_current("/q", "claude", &cfg, now));
        assert!(!scan.is_current("/p", "codex", &cfg, now));
        assert!(!scan.is_current("/p", "claude", &json!({"a": 2}), now));
        assert!(!scan.is_current("/p", "claude", &cfg, scan.at + InspectorScan::MAX_AGE));
    }
}
