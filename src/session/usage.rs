//! Cost and token totals, turn summaries, rate limits and budget caps.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    pub backend: String,
    pub model: String,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub is_error: bool,
    pub completed_seq: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default)]
    pub warn_cost_usd: Option<f64>,
    #[serde(default)]
    pub max_cost_usd: Option<f64>,
    #[serde(default)]
    pub warn_tokens: Option<u64>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub warned: bool,
    #[serde(default)]
    pub exceeded: bool,
    #[serde(default)]
    pub override_granted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BudgetStatus {
    Ok,
    Warn(String),
    Exceeded(String),
}

impl BudgetConfig {
    pub fn evaluate(&self, cost_usd: f64, billed_tokens: u64) -> BudgetStatus {
        if let Some(max_c) = self.max_cost_usd.filter(|v| v.is_finite() && *v > 0.0) {
            if cost_usd >= max_c {
                return BudgetStatus::Exceeded(format!(
                    "Cost budget cap reached (${cost_usd:.4} / ${max_c:.4}). Raise or clear cap in Inspector → Status to continue."
                ));
            }
        }
        if let Some(max_t) = self.max_tokens.filter(|v| *v > 0) {
            if billed_tokens >= max_t {
                return BudgetStatus::Exceeded(format!(
                    "Token budget cap reached ({billed_tokens} / {max_t} billed tokens). Raise or clear cap in Inspector → Status to continue."
                ));
            }
        }
        if let Some(warn_c) = self.warn_cost_usd.filter(|v| v.is_finite() && *v > 0.0) {
            if cost_usd >= warn_c {
                return BudgetStatus::Warn(format!(
                    "Cost budget warning: ${cost_usd:.4} / ${warn_c:.4}"
                ));
            }
        }
        if let Some(warn_t) = self.warn_tokens.filter(|v| *v > 0) {
            if billed_tokens >= warn_t {
                return BudgetStatus::Warn(format!(
                    "Token budget warning: {billed_tokens} / {warn_t} billed tokens"
                ));
            }
        }
        BudgetStatus::Ok
    }
}

/// Resolve effective budget limits: `session_budget > active schema > global cfg defaults`.
pub fn effective_budget(
    session_budget: &BudgetConfig,
    schema: Option<&MultiAgentSchema>,
    cfg: &Value,
) -> BudgetConfig {
    let warn_cost_usd = session_budget
        .warn_cost_usd
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            schema
                .and_then(|s| s.warn_cost_usd)
                .filter(|v| v.is_finite() && *v > 0.0)
        })
        .or_else(|| {
            cfg["warn_cost_usd"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
        });
    let max_cost_usd = session_budget
        .max_cost_usd
        .filter(|v| v.is_finite() && *v > 0.0)
        .or_else(|| {
            schema
                .and_then(|s| s.max_cost_usd)
                .filter(|v| v.is_finite() && *v > 0.0)
        })
        .or_else(|| {
            cfg["max_cost_usd"]
                .as_f64()
                .filter(|v| v.is_finite() && *v > 0.0)
        });
    let warn_tokens = session_budget
        .warn_tokens
        .filter(|v| *v > 0)
        .or_else(|| schema.and_then(|s| s.warn_tokens).filter(|v| *v > 0))
        .or_else(|| cfg["warn_tokens"].as_u64().filter(|v| *v > 0));
    let max_tokens = session_budget
        .max_tokens
        .filter(|v| *v > 0)
        .or_else(|| schema.and_then(|s| s.max_tokens).filter(|v| *v > 0))
        .or_else(|| cfg["max_tokens"].as_u64().filter(|v| *v > 0));

    BudgetConfig {
        warn_cost_usd,
        max_cost_usd,
        warn_tokens,
        max_tokens,
        warned: session_budget.warned,
        exceeded: session_budget.exceeded,
        override_granted: session_budget.override_granted,
    }
}

/// What the conversation has used so far, kept across restarts so that a budget cap keeps counting.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageTotals {
    pub(super) cost_usd: f64,
    pub(super) input_tokens: u64,
    pub(super) output_tokens: u64,
    pub(super) cache_read_tokens: u64,
    pub(super) cache_write_tokens: u64,
    pub(super) subagent_cost_usd: f64,
    pub(super) subagent_input_tokens: u64,
    pub(super) subagent_output_tokens: u64,
}

pub(super) fn format_rate_limits(windows: &Value) -> String {
    fn format_pct(v: &Value) -> Option<String> {
        let num = v.as_f64()?;
        let pct = if (0.0..=1.0).contains(&num) {
            num * 100.0
        } else {
            num
        };
        Some(format!("{pct:.0}%"))
    }

    match windows {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for item in arr {
                let name = item["label"]
                    .as_str()
                    .or(item["window"].as_str())
                    .or(item["name"].as_str())
                    .or(item["type"].as_str())
                    .or(item["id"].as_str())
                    .unwrap_or("");
                let pct = format_pct(&item["utilization"])
                    .or_else(|| format_pct(&item["usedPercent"]))
                    .or_else(|| format_pct(&item["percent"]));
                let status = item["status"].as_str().unwrap_or("");
                let piece = match (name.is_empty(), pct, status.is_empty()) {
                    (false, Some(p), _) => format!("{name}: {p}"),
                    (false, None, false) => format!("{name}: {status}"),
                    (true, Some(p), _) => p,
                    (_, None, false) => status.to_string(),
                    _ => continue,
                };
                parts.push(piece);
            }
            parts.join(" · ")
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut parts = Vec::new();
            for k in keys {
                let v = &map[k];
                if let Some(p) = format_pct(&v["utilization"])
                    .or_else(|| format_pct(&v["usedPercent"]))
                    .or_else(|| format_pct(&v["percent"]))
                    .or_else(|| format_pct(v))
                {
                    parts.push(format!("{k}: {p}"));
                } else if let Some(s) = v["status"].as_str().or(v.as_str()) {
                    if !s.is_empty() {
                        parts.push(format!("{k}: {s}"));
                    }
                }
            }
            parts.join(" · ")
        }
        _ => String::new(),
    }
}

impl Session {
    /// Backends in use here that report no USD cost, so a USD cap cannot stop them.
    pub fn unpriced_backends(&self) -> Vec<String> {
        let mut out = vec![self.backend.clone()];
        if let Some(orch) = &self.orchestrator {
            out.extend(orch.subagent_snapshots().into_iter().map(|s| s.backend));
        }
        out.retain(|b| !crate::orchestrator::reports_cost(b));
        out.sort();
        out.dedup();
        out
    }

    /// Adds a `result` event's cost. Claude reports the running total of its process; the others start a process
    /// per turn, so theirs is the cost of that turn.
    pub(super) fn add_cost(&mut self, cost: f64) {
        if !cost.is_finite() || cost <= 0.0 {
            return;
        }
        if self.backend != "claude" {
            self.total_cost_usd += cost;
            return;
        }
        // Less than before means its count started again.
        let counted = if cost < self.process_cost_usd {
            0.0
        } else {
            self.process_cost_usd
        };
        self.total_cost_usd += cost - counted;
        self.process_cost_usd = cost;
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.total_cost_usd + self.subagent_cost_usd
    }

    pub fn total_billed_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.subagent_input_tokens)
            .saturating_add(self.subagent_output_tokens)
    }

    pub fn record_subagent_usage(&mut self, cost_usd: f64, input_tokens: u64, output_tokens: u64) {
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.subagent_anon_cost_usd += cost_usd;
        }
        self.subagent_cost_usd =
            self.subagent_anon_cost_usd + self.subagent_costs.values().sum::<f64>();
        self.subagent_input_tokens = self.subagent_input_tokens.saturating_add(input_tokens);
        self.subagent_output_tokens = self.subagent_output_tokens.saturating_add(output_tokens);
    }

    pub fn record_subagent_usage_for(
        &mut self,
        subagent_id: &str,
        cost_usd: f64,
        input_tokens: u64,
        output_tokens: u64,
    ) {
        let key = subagent_id.trim();
        if key.is_empty() {
            self.record_subagent_usage(cost_usd, input_tokens, output_tokens);
            return;
        }
        if cost_usd.is_finite() && cost_usd > 0.0 {
            self.subagent_costs.insert(key.to_string(), cost_usd);
        }
        self.subagent_cost_usd =
            self.subagent_anon_cost_usd + self.subagent_costs.values().sum::<f64>();
        self.subagent_input_tokens = self.subagent_input_tokens.saturating_add(input_tokens);
        self.subagent_output_tokens = self.subagent_output_tokens.saturating_add(output_tokens);
    }

    pub fn effective_budget(&self, cfg: &Value) -> BudgetConfig {
        let schema = self.orchestrator.as_ref().map(|o| o.schema_snapshot().1);
        effective_budget(&self.budget, schema.as_ref(), cfg)
    }

    pub fn is_budget_exceeded(&self) -> bool {
        self.budget.exceeded && !self.budget.override_granted
    }

    pub(super) fn sync_orchestrator_budget(&self) {
        if let Some(orch) = &self.orchestrator {
            orch.set_budget_exceeded(self.is_budget_exceeded());
        }
    }

    pub fn evaluate_budget(&mut self, cfg: &Value, emit: &Emit) -> BudgetStatus {
        if self.budget.override_granted {
            self.budget.exceeded = false;
            self.sync_orchestrator_budget();
            return BudgetStatus::Ok;
        }
        let eff = self.effective_budget(cfg);
        let status = eff.evaluate(self.total_cost_usd(), self.total_billed_tokens());
        match &status {
            BudgetStatus::Ok => {
                if self.budget.exceeded {
                    self.budget.exceeded = false;
                    self.sync_orchestrator_budget();
                }
            }
            BudgetStatus::Warn(msg) => {
                if self.budget.exceeded {
                    self.budget.exceeded = false;
                    self.sync_orchestrator_budget();
                }
                if !self.budget.warned {
                    self.budget.warned = true;
                    emit(json!({"kind": "note", "text": msg}));
                }
            }
            BudgetStatus::Exceeded(msg) => {
                let was_exceeded = self.budget.exceeded;
                self.budget.exceeded = true;
                self.sync_orchestrator_budget();
                self.unqueue();
                if !was_exceeded {
                    emit(json!({"kind": "error", "text": msg}));
                }
            }
        }
        status
    }

    pub fn set_budget(
        &mut self,
        warn_cost_usd: Option<f64>,
        max_cost_usd: Option<f64>,
        warn_tokens: Option<u64>,
        max_tokens: Option<u64>,
    ) {
        self.budget.warn_cost_usd = warn_cost_usd.filter(|v| v.is_finite() && *v > 0.0);
        self.budget.max_cost_usd = max_cost_usd.filter(|v| v.is_finite() && *v > 0.0);
        self.budget.warn_tokens = warn_tokens.filter(|v| *v > 0);
        self.budget.max_tokens = max_tokens.filter(|v| *v > 0);
        self.budget.warned = false;
        self.budget.override_granted = false;
        let status = self
            .budget
            .evaluate(self.total_cost_usd(), self.total_billed_tokens());
        self.budget.exceeded = matches!(status, BudgetStatus::Exceeded(_));
        self.sync_orchestrator_budget();
    }

    pub fn clear_budget_cap(&mut self) {
        self.budget.max_cost_usd = None;
        self.budget.max_tokens = None;
        self.budget.exceeded = false;
        self.budget.override_granted = true;
        self.sync_orchestrator_budget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn budget_guardrails_warn_cap_subagent_usage_orch_sync_and_override() {
        let tmp = temp_session_dir("budget");
        let sock = tmp.join("orch.sock");

        // 1. Precedence: session > schema > cfg
        let schema = MultiAgentSchema {
            warn_cost_usd: Some(2.0),
            max_cost_usd: Some(5.0),
            warn_tokens: Some(500),
            max_tokens: Some(1000),
            ..Default::default()
        };
        let cfg = json!({
            "warn_cost_usd": 10.0,
            "max_cost_usd": 20.0,
            "warn_tokens": 9000,
            "max_tokens": 18000,
        });
        let sess_budget = BudgetConfig {
            warn_cost_usd: Some(0.50),
            max_cost_usd: None,
            warn_tokens: None,
            max_tokens: Some(300),
            ..Default::default()
        };
        let eff = effective_budget(&sess_budget, Some(&schema), &cfg);
        assert_eq!(eff.warn_cost_usd, Some(0.50));
        assert_eq!(eff.max_cost_usd, Some(5.0));
        assert_eq!(eff.warn_tokens, Some(500));
        assert_eq!(eff.max_tokens, Some(300));

        // 2. Wire real Orchestrator to verify set_budget_exceeded sync
        let orch = Arc::new(
            Orchestrator::start_with_options(crate::orchestrator::OrchestratorOptions {
                tab_id: 99,
                schema_slug: "budget-test".into(),
                schema,
                parent_ctx: ParentContext {
                    cwd: tmp.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                parent_emit: Arc::new(|_| {}),
                sock_path_override: Some(sock),
                worktree_base_override: Some(tmp.join("wt")),
                spawner: Some(Arc::new(|_, _| Ok(MockBackend::new(false)))),
                ..Default::default()
            })
            .unwrap(),
        );

        let mut tab = Session::new(&cfg);
        tab.orchestrator = Some(orch.clone());
        tab.live = Some(MockBackend::new(false));
        tab.set_budget(Some(0.50), Some(1.00), Some(100), Some(250));

        let emitted = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let e_clone = emitted.clone();
        let emit: Emit = Arc::new(move |v| e_clone.lock().unwrap().push(v));

        // Main result crosses warn threshold ($0.60, 120 billed tokens)
        tab.event(
            &json!({
                "kind": "result",
                "cost": 0.60,
                "usage": {"input_tokens": 80, "output_tokens": 40, "cache_read_input_tokens": 500}
            }),
            &cfg,
            emit.clone(),
        );
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());
        assert_eq!(
            emitted
                .lock()
                .unwrap()
                .iter()
                .filter(|v| v["kind"] == "note")
                .count(),
            1
        );

        // Queue a pending draft while running, then subagent result pushes over max threshold
        tab.running = true;
        tab.draft = "queued prompt".into();
        tab.send(&cfg, emit.clone()).unwrap();
        assert_eq!(tab.queue.len(), 1);

        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.45,
                "usage": {"input_tokens": 100, "output_tokens": 40},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.total_cost_usd() - 1.05).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 260);
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());
        assert!(tab.queue.is_empty());
        assert_eq!(tab.draft, "queued prompt");
        assert!(emitted.lock().unwrap().iter().any(|v| v["kind"] == "error"));

        // Subsequent send is blocked while preserving draft
        let err = tab.send(&cfg, emit.clone()).unwrap_err();
        assert!(err.contains("budget cap"));
        assert_eq!(tab.draft, "queued prompt");

        // Clearing cap unlocks Session::send and Orchestrator
        tab.clear_budget_cap();
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());
        tab.running = false;
        tab.send(&cfg, emit).unwrap();
        assert!(tab.draft.is_empty());

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn raising_cap_via_schema_switch_clears_exceeded_flag_and_unblocks_orch() {
        let tmp = temp_session_dir("schema-switch-budget");
        let sock = tmp.join("orch.sock");

        let capped_schema = MultiAgentSchema {
            max_cost_usd: Some(1.0),
            ..Default::default()
        };
        let orch = Arc::new(
            Orchestrator::start_with_options(crate::orchestrator::OrchestratorOptions {
                tab_id: 101,
                schema_slug: "capped".into(),
                schema: capped_schema,
                parent_ctx: ParentContext {
                    cwd: tmp.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                parent_emit: Arc::new(|_| {}),
                sock_path_override: Some(sock),
                worktree_base_override: Some(tmp.join("wt")),
                spawner: Some(Arc::new(|_, _| Ok(MockBackend::new(false)))),
                ..Default::default()
            })
            .unwrap(),
        );

        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.orchestrator = Some(orch.clone());
        tab.live = Some(MockBackend::new(false));
        let emit: Emit = Arc::new(|_| {});

        // Exceed the $1.00 schema cap
        tab.event(
            &json!({"kind": "result", "cost": 1.25, "usage": {"input_tokens": 10, "output_tokens": 10}}),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({"kind": "state", "state": "idle"}),
            &cfg,
            emit.clone(),
        );
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());

        // 1. Switch to a schema with a higher cap that puts us in Warn ($1.25 >= $1.10 warn, < $5.00 max)
        let higher_schema = MultiAgentSchema {
            warn_cost_usd: Some(1.10),
            max_cost_usd: Some(5.00),
            ..Default::default()
        };
        orch.update_schema("higher".into(), higher_schema);
        let status = tab.evaluate_budget(&cfg, &emit);
        assert!(matches!(status, BudgetStatus::Warn(_)));
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());

        // Re-exceed $5.00 cap, then switch to an uncapped schema (BudgetStatus::Ok)
        tab.event(
            &json!({"kind": "result", "cost": 5.50, "usage": {"input_tokens": 10, "output_tokens": 10}}),
            &cfg,
            emit.clone(),
        );
        assert!(tab.is_budget_exceeded());
        assert!(orch.is_budget_exceeded());

        orch.update_schema("uncapped".into(), MultiAgentSchema::default());
        let status = tab.evaluate_budget(&cfg, &emit);
        assert_eq!(status, BudgetStatus::Ok);
        assert!(!tab.is_budget_exceeded());
        assert!(!orch.is_budget_exceeded());

        // Session::send is unblocked again
        tab.draft = "Continue after schema switch".into();
        tab.send(&cfg, emit).unwrap();
        assert!(tab.draft.is_empty());

        orch.shutdown();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_turn_subagent_cumulative_cost_does_not_double_count() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});

        // Turn 1 of sub-1 reports cumulative $0.40
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.40,
                "usage": {"input_tokens": 100, "output_tokens": 50},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.subagent_cost_usd - 0.40).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 150);

        // Turn 2 of sub-1 (via message_subagent) reports cumulative $0.65 (not $0.40 + $0.65!)
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-1",
                "cost": 0.65,
                "usage": {"input_tokens": 80, "output_tokens": 20},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit.clone(),
        );
        assert!((tab.subagent_cost_usd - 0.65).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 250);

        // Separate subagent sub-2 adds its own cumulative $0.30 -> total $0.95
        tab.event(
            &json!({
                "kind": "orch_event",
                "subagent_id": "sub-2",
                "cost": 0.30,
                "usage": {"input_tokens": 40, "output_tokens": 10},
                "event": {"kind": "result"}
            }),
            &cfg,
            emit,
        );
        assert!((tab.subagent_cost_usd - 0.95).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 300);
    }

    #[test]
    fn cost_adds_up_across_processes_and_restarts() {
        let cfg = json!({"max_cost_usd": 1.0});
        let emit: Emit = Arc::new(|_| {});
        let cost = |tab: &mut Session, c: f64| {
            tab.event(
                &json!({"kind": "result", "cost": c, "usage": {"input_tokens": 10}}),
                &cfg,
                emit.clone(),
            )
        };
        // Claude reports a running total, which starts again with a new process.
        let mut tab = Session::new(&cfg);
        cost(&mut tab, 0.2);
        cost(&mut tab, 0.5);
        assert!((tab.total_cost_usd() - 0.5).abs() < 1e-9);
        cost(&mut tab, 0.1);
        assert!((tab.total_cost_usd() - 0.6).abs() < 1e-9);
        tab.record_subagent_usage_for("sub-1", 0.3, 1, 2);

        let snap = tab.snapshot();
        let mut tab = Session::restore(&snap, &cfg);
        assert!((tab.total_cost_usd() - 0.9).abs() < 1e-9);
        assert_eq!(tab.total_billed_tokens(), 33);
        // A new subagent with an old id adds to the old one instead of replacing it.
        tab.record_subagent_usage_for("sub-1", 0.05, 0, 0);
        cost(&mut tab, 0.04);
        assert!((tab.total_cost_usd() - 0.99).abs() < 1e-9);
        assert!(!tab.is_budget_exceeded());
        cost(&mut tab, 0.06);
        assert!(tab.is_budget_exceeded());

        let mut fork = snap.clone();
        fork["fork"] = json!(true);
        assert_eq!(Session::restore(&fork, &cfg).total_cost_usd(), 0.0);
        let mut old = snap;
        old.as_object_mut().unwrap().remove("usage");
        assert_eq!(Session::restore(&old, &cfg).total_cost_usd(), 0.0);

        // Gemini: one process, and so one separate cost, per turn.
        let mut tab = Session::new(&json!({"backend": "gemini"}));
        cost(&mut tab, 0.3);
        cost(&mut tab, 0.2);
        assert!((tab.total_cost_usd() - 0.5).abs() < 1e-9);
    }
}
