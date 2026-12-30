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

/// Bound the reason and input independently so a long explanation cannot hide the command.
const MAX_PERMISSION_TEXT: usize = 16 * 1024;

fn permission_preview(mut text: String) -> String {
    if text.len() > MAX_PERMISSION_TEXT {
        let cut = text.floor_char_boundary(MAX_PERMISSION_TEXT);
        let rest = text.len() - cut;
        text.truncate(cut);
        text.push_str(&format!("\n… {rest} more bytes not shown"));
    }
    text.replace('\0', "␀")
}

/// The same preview and choices for the foreground dialog and both inspector queues.
pub(super) fn permission_content(
    source: &str,
    tool: &str,
    reason: &str,
    input: &Value,
    options: Vec<String>,
    grant_scope: String,
) -> PendingPermissionItem {
    let mut summary = orchestrator::describe_tool(tool, input);
    if summary == tool {
        let reason = reason.trim();
        if !reason.is_empty() && reason != tool {
            summary = orchestrator::describe_tool(tool, &Value::String(reason.into()));
        }
    }
    let preview = permission_preview(match input {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        v => serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string()),
    });
    let source_label = source.replace(['\n', '\r', '\t'], " ").replace('\0', "␀");
    let mut details = format!("[{source_label}] ");
    if !reason.trim().is_empty() {
        details.push_str(&permission_preview(reason.trim().to_owned()));
        details.push_str("\n\n");
    }
    details.push_str(&tool.replace('\0', "␀"));
    if !preview.is_empty() {
        details.push_str(":\n");
    }
    let mut styles = crate::highlight::code("text", &details);
    styles.push_str(&crate::highlight::tool_input(tool, input, &preview));
    details.push_str(&preview);
    PendingPermissionItem {
        source_label,
        summary,
        details,
        styles,
        options,
        grant_scope,
        ..Default::default()
    }
}

/// What the inspector shows from files on disk, kept so the 3-second refresh does not rescan them.
pub(crate) struct InspectorScan {
    cwd: String,
    backend: String,
    agent: String,
    cfg: Value,
    at: Instant,
    mcp_names: Vec<String>,
    agents: Vec<String>,
    teams: Vec<(String, String)>,
    pub(super) context: Vec<git_ops::ContextEntry>,
}

impl InspectorScan {
    /// Changes made in the app clear the scan; this bounds how long outside edits go unseen.
    const MAX_AGE: Duration = Duration::from_secs(20);

    fn is_current(&self, cwd: &str, backend: &str, agent: &str, cfg: &Value, now: Instant) -> bool {
        self.cwd == cwd
            && self.backend == backend
            && self.agent == agent
            && now.saturating_duration_since(self.at) < Self::MAX_AGE
            && self.cfg == *cfg
    }

    fn read(cwd: &str, backend: &str, agent: &str, cfg: &Value) -> Self {
        let reg = plugins::PluginRegistry::discover(cwd, cfg);
        let mut servers = mcp::merged_servers_for_session(&reg, cfg);
        let agents = reg.all_agents(cwd);
        mcp::select_servers(&mut servers, crate::agents::find(&agents, agent, None));
        Self {
            cwd: cwd.into(),
            backend: backend.into(),
            agent: agent.into(),
            cfg: cfg.clone(),
            at: Instant::now(),
            mcp_names: servers
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| {
                    v["enabled"] == true
                        && (!crate::backends::api::is_api_backend(backend) || v["api"] == true)
                })
                .map(|(k, _)| k.clone())
                .collect(),
            agents: agents.into_iter().map(|a| a.qualified_name).collect(),
            teams: std::iter::once((teams::NONE.into(), teams::NONE_LABEL.into()))
                .chain(
                    teams::discover(&reg, cwd, &config_dir())
                        .into_iter()
                        .map(|t| (t.slug.clone(), t.name().to_string())),
                )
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
            if scan.is_current(&s.cwd, &s.backend, &s.agent, &self.cfg, Instant::now()) {
                return scan.clone();
            }
        }
        let scan = std::rc::Rc::new(InspectorScan::read(&s.cwd, &s.backend, &s.agent, &self.cfg));
        self.inspector_scan = Some(scan.clone());
        scan
    }

    pub(crate) fn sync_inspector_status(&mut self) {
        self.ui.last_team_slug = self.tabs[self.active].session.team.clone();
        // Opening the inspector refreshes it.
        if !self.ui.inspector.root.visible() {
            return;
        }
        let scan = self.scan_for_inspector();
        let tab = &self.tabs[self.active];
        let s = &tab.session;
        let mcp_status = s
            .live
            .as_ref()
            .and_then(|live| live.mcp_status())
            .unwrap_or_else(|| crate::mcp_client::Status {
                summary: if scan.mcp_names.is_empty() {
                    "None".into()
                } else {
                    format!("{} configured", scan.mcp_names.len())
                },
                failed: false,
                details: scan.mcp_names.join("\n"),
            });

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
        let team_choices = scan.teams.clone();

        let mut pending_permissions: Vec<PendingPermissionItem> = s
            .pending_main_perms
            .iter()
            .map(|p| PendingPermissionItem {
                tab_id: tab.id,
                request_id: p.request_id.clone(),
                ..permission_content(
                    "Main",
                    &p.tool,
                    &p.reason,
                    &p.input,
                    p.options.clone(),
                    p.grant_scope.clone(),
                )
            })
            .collect();
        if let Some(o) = &s.orchestrator {
            pending_permissions.extend(o.pending_permissions().into_iter().map(|p| {
                PendingPermissionItem {
                    tab_id: tab.id,
                    request_id: p.request_id,
                    subagent_id: Some(p.subagent_id),
                    ..permission_content(
                        &p.subagent_label,
                        &p.tool,
                        &p.reason,
                        &p.input,
                        p.options,
                        p.grant_scope,
                    )
                }
            }));
        }

        let eff_budget = s.effective_budget(&self.cfg);
        let context = s.context_use();
        let api_configured_ctx = if crate::backends::api::is_api_backend(&s.backend) {
            crate::backends::api::endpoint_context_window(&s.backend, &s.model, &self.cfg).map(
                |w| {
                    let pct = crate::backends::api::endpoint_compact_at_pct(&s.backend, &self.cfg);
                    (w, crate::backends::api_compact::compact_threshold(w, pct))
                },
            )
        } else {
            None
        };
        let (context_used, context_window, context_compact_at, context_label, context_tooltip) =
            match context {
                Some(c) => {
                    let (window, compact_at) = if c.window > 0 {
                        (c.window, c.compact_at)
                    } else if let Some((w, thresh)) = api_configured_ctx {
                        (w, thresh)
                    } else {
                        (0, c.compact_at)
                    };
                    let label = match c.used.saturating_mul(100).checked_div(window) {
                        Some(pct) => format!(
                            "{}% full · {} of {}",
                            pct.min(100),
                            session::short_tokens(c.used),
                            session::short_tokens(window)
                        ),
                        None => c.label(),
                    };
                    let tooltip = match (window > 0, compact_at > 0) {
                        (true, true) => format!(
                            "{} of {} tokens in use. Auto-compacts at {}.",
                            c.used,
                            window,
                            session::short_tokens(compact_at)
                        ),
                        (true, false) => format!("{} of {} tokens in use", c.used, window),
                        (false, true) => format!(
                            "{} tokens in use. Auto-compacts at {}.",
                            c.used,
                            session::short_tokens(compact_at)
                        ),
                        (false, false) => format!("{} tokens in use", c.used),
                    };
                    (c.used, window, compact_at, label, tooltip)
                }
                None => match api_configured_ctx {
                    Some((window, compact_at)) => {
                        let label = format!("0 of {}", session::short_tokens(window));
                        let tooltip = if compact_at > 0 {
                            format!(
                                "0 of {window} tokens in use. Auto-compacts at {}.",
                                session::short_tokens(compact_at)
                            )
                        } else {
                            format!("0 of {window} tokens in use (auto-compact off)")
                        };
                        (0, window, compact_at, label, tooltip)
                    }
                    None => (
                        0,
                        0,
                        0,
                        String::new(),
                        "This agent has not said how full its context is".into(),
                    ),
                },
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
            team_slug: s.team.clone(),
            has_custom_system_prompt: s.has_custom_system_prompt(&self.cfg),
            live_locked: s.live.is_some(),
            backend_choices: ui::backend_choices_for(&s.backend, &self.cfg),
            model_choices: ui::model_list_for(tab, &self.cfg),
            effort_choices: ui::effort_choices_for(s, &s.model),
            mode_choices: ui::mode_choices_for(s),
            agent_choices: scan.agents.clone(),
            team_choices,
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
            context_label,
            context_tooltip,
            context_used,
            context_window,
            context_compact_at,
            can_compact: s.compact_command().is_some(),
            can_shorten: !s.running && !s.resume.is_empty(),
            budget_warn_cost: eff_budget.warn_cost_usd,
            budget_max_cost: eff_budget.max_cost_usd,
            budget_warn_tokens: eff_budget.warn_tokens,
            budget_max_tokens: eff_budget.max_tokens,
            budget_warned: s.budget.warned,
            budget_exceeded: s.is_budget_exceeded(),
            budget_unpriced: s.unpriced_backends(),
            mcp_status,
            pending_permissions,
            checkpoints,
            context_entries,
        };
        self.ui.inspector.set_status(&data);
    }

    pub(super) fn sync_inspector_subagents(&mut self) {
        if !self.ui.inspector.root.visible() {
            return;
        }
        let s = &self.tabs[self.active].session;
        let mut items: Vec<SubagentListItem> = Vec::new();
        let (usage_summary, slot_usage) = if let Some(orch) = &s.orchestrator {
            let (_slug, team) = orch.team_snapshot();
            let usage = if team.workers.is_empty() {
                "No team chosen".to_string()
            } else {
                format!(
                    "{}: {} of {} running",
                    team.name,
                    orch.session_active_count(),
                    team.capacity()
                )
            };
            let slots: Vec<(String, usize, usize)> = orch
                .active_slot_counts()
                .into_iter()
                .map(|su| (su.label, su.active, su.limit))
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
    fn permission_summary_always_shows_tool_and_input() {
        let input = json!({"command": "cargo test", "cwd": "é", "other": 42});
        let p = permission_content(
            "Worker",
            "Bash",
            " Run tests ",
            &input,
            vec!["allow".into()],
            "Just once".into(),
        );
        assert_eq!(p.summary, "Bash: cargo test");
        assert!(p.details.starts_with("[Worker] Run tests\n\nBash:\n"));
        assert!(p
            .details
            .ends_with(&serde_json::to_string_pretty(&input).unwrap()));
        assert_eq!(p.styles.len(), p.details.len());
        assert_eq!(p.options, ["allow"]);
        assert_eq!(p.scope_note(), "Just once");
    }

    #[test]
    fn permission_summary_falls_back_to_reason_then_tool() {
        let show = |reason, input| {
            permission_content("Main", "Run", reason, &input, vec![], String::new())
        };
        let p = show("why\n now", json!({"extra": true}));
        assert_eq!(p.summary, "Run: why now");
        assert!(p.details.contains("why\n now"));
        assert!(p.details.contains("extra"));
        assert_eq!(show("", Value::Null).summary, "Run");
        assert_eq!(show("Run", Value::Null).summary, "Run");
        assert_eq!(show("", json!("ls")).details, "[Main] Run:\nls");
        let p = show("é\0x", json!("ls\0end"));
        assert!(!p.details.contains('\0'));
        assert!(p.details.ends_with("end"));
        assert_eq!(p.styles.len(), p.details.len());
    }

    #[test]
    fn permission_reason_cannot_crowd_out_the_input() {
        let long = "文".repeat(MAX_PERMISSION_TEXT);
        let p = permission_content(
            "Worker",
            "Bash",
            &long,
            &json!(format!("ls {long}")),
            vec![],
            String::new(),
        );
        assert!(p.details.len() < 2 * MAX_PERMISSION_TEXT + 100);
        assert!(p.details.contains("Bash:\nls "));
        assert_eq!(p.details.matches("more bytes not shown").count(), 2);
        assert_eq!(p.styles.len(), p.details.len());
    }

    #[test]
    fn inspector_scan_expires_with_age_and_context() {
        let cfg = json!({"a": 1});
        let scan = InspectorScan {
            cwd: "/p".into(),
            backend: "claude".into(),
            agent: String::new(),
            cfg: cfg.clone(),
            at: Instant::now(),
            mcp_names: vec![],
            agents: vec![],
            teams: vec![],
            context: vec![],
        };
        let now = scan.at + Duration::from_secs(3);
        assert!(scan.is_current("/p", "claude", "", &cfg, now));
        assert!(!scan.is_current("/q", "claude", "", &cfg, now));
        assert!(!scan.is_current("/p", "codex", "", &cfg, now));
        assert!(!scan.is_current("/p", "claude", "", &json!({"a": 2}), now));
        assert!(!scan.is_current("/p", "claude", "", &cfg, scan.at + InspectorScan::MAX_AGE));
    }
}
