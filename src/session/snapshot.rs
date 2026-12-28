//! `SessionSnap`, the saved form of a tab.
use super::*;

fn no_team() -> String {
    teams::NONE.to_string()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SessionSnap {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub draft: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub resume: String,
    #[serde(default, rename = "historyPath")]
    pub history_path: String,
    #[serde(default)]
    pub selections: Value,
    #[serde(default)]
    pub fork: bool,
    #[serde(default)]
    pub fork_context: String,
    #[serde(default)]
    pub attachments: Vec<Value>,
    #[serde(default = "no_team")]
    pub team: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_sections: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_workspace_rules: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_group: Option<String>,
    #[serde(default)]
    pub broadcast: bool,
    #[serde(default)]
    pub budget: BudgetConfig,
    #[serde(default)]
    pub usage: UsageTotals,
    #[serde(default)]
    pub context: ContextUse,
}

impl Session {
    pub fn to_snap(&self) -> SessionSnap {
        let draft = self
            .queue
            .iter()
            .map(|(s, _)| s.as_str())
            .chain([self.draft.as_str()])
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        let attachments: Vec<_> = self
            .queue
            .iter()
            .flat_map(|(_, a)| a)
            .chain(&self.attachments)
            .map(|a| json!({"path":a.path, "mime":a.mime, "name":a.name}))
            .collect();
        let team = if self.team.trim().is_empty() {
            no_team()
        } else {
            self.team.clone()
        };
        SessionSnap {
            backend: self.backend.clone(),
            cwd: self.cwd.clone(),
            title: self.title.clone(),
            draft,
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: self.mode.clone(),
            agent: self.agent.clone(),
            resume: self.resume.clone(),
            history_path: self.history_path.clone(),
            selections: self.selections.clone(),
            fork: self.fork,
            fork_context: self.fork_context.clone(),
            attachments,
            team,
            open_sections: Some(self.open_sections.clone()),
            system_prompt: self.system_prompt.clone(),
            include_workspace_rules: self.include_workspace_rules,
            compare_group: self.compare_group.clone(),
            broadcast: self.broadcast,
            budget: self.budget.clone(),
            usage: UsageTotals {
                cost_usd: self.total_cost_usd,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                cache_read_tokens: self.cache_read_tokens,
                cache_write_tokens: self.cache_write_tokens,
                subagent_cost_usd: self.subagent_cost_usd,
                subagent_input_tokens: self.subagent_input_tokens,
                subagent_output_tokens: self.subagent_output_tokens,
            },
            context: self.context.clone(),
        }
    }

    // Unsent turns become drafts on restart. Never auto-submit a saved message.
    pub fn snapshot(&self) -> Value {
        serde_json::to_value(self.to_snap()).unwrap_or_else(|_| json!({}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_and_restore_preserves_the_team_and_loads_legacy_snapshots() {
        let cfg = json!({});

        // 1. The team survives snapshot() -> SessionSnap / Session::restore()
        let mut tab = Session::new(&cfg);
        assert_eq!(tab.team, teams::NONE);
        tab.team = "custom-team".to_string();
        tab.system_prompt = Some("Be terse and show diffs.".to_string());
        tab.include_workspace_rules = Some(false);
        let snap_val = tab.snapshot();
        assert_eq!(snap_val["team"], "custom-team");
        assert_eq!(snap_val["system_prompt"], "Be terse and show diffs.");
        assert_eq!(snap_val["include_workspace_rules"], false);

        let snap_struct: SessionSnap = serde_json::from_value(snap_val.clone()).unwrap();
        assert_eq!(snap_struct.team, "custom-team");
        assert_eq!(
            snap_struct.system_prompt.as_deref(),
            Some("Be terse and show diffs.")
        );
        assert_eq!(snap_struct.include_workspace_rules, Some(false));

        let restored = Session::restore(&snap_val, &cfg);
        assert_eq!(restored.team, "custom-team");
        assert_eq!(
            restored.system_prompt.as_deref(),
            Some("Be terse and show diffs.")
        );
        assert_eq!(restored.include_workspace_rules, Some(false));

        // 2. Legacy snapshot from before there were teams has none
        let legacy = json!({
            "backend": "claude",
            "cwd": "/tmp",
            "title": "Legacy chat",
            "draft": "hello",
            "model": "sonnet",
            "effort": "high",
            "mode": "acceptEdits",
            "agent": "",
            "resume": "abc-123",
            "historyPath": "/tmp/hist.jsonl",
            "selections": {},
            "fork": false,
            "attachments": [],
            "schema": "default-same-model"
        });
        let legacy_struct: SessionSnap = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(legacy_struct.team, teams::NONE);

        let restored_legacy = Session::restore(&legacy, &cfg);
        assert_eq!(restored_legacy.team, teams::NONE);
        assert_eq!(restored_legacy.resume, "abc-123");
    }

    #[test]
    fn each_chat_keeps_its_own_open_cards() {
        let cfg = json!({"inspector_folds": {"usage": false}});
        let names = |s: &Session| s.open_sections.iter().cloned().collect::<Vec<_>>();
        let mut a = Session::new(&cfg);
        assert_eq!(names(&a), ["session"]);
        a.toggle_section("usage_details");
        a.toggle_section("session");
        assert_eq!(names(&Session::new(&cfg)), ["session"]);
        assert_eq!(
            names(&Session::restore(&a.snapshot(), &cfg)),
            ["usage_details"]
        );
        // Legacy "controls" key migrates to unified "session" card.
        let legacy = json!({"open_sections": ["controls"]});
        assert_eq!(names(&Session::restore(&legacy, &cfg)), ["session"]);
        // All closed is a choice too, not a missing one.
        a.toggle_section("usage_details");
        let saved = a.snapshot();
        assert!(Session::restore(&saved, &cfg).open_sections.is_empty());
        let mut again = Session::new(&cfg);
        again.take_sections(&saved);
        assert!(again.open_sections.is_empty());
    }

    #[test]
    fn system_prompt_inherits_endpoint_default_and_supports_override_and_clear() {
        let cfg = json!({
            "api_endpoints": [{
                "id": "api-test",
                "name": "Test API",
                "base_url": "http://127.0.0.1:8080/v1",
                "system_prompt": "Endpoint default prompt.",
                "include_workspace_rules": false
            }]
        });
        let mut s = Session::new(&cfg);
        s.switch_backend("api-test", &cfg);

        // Inheriting endpoint default: editor sees it and preview includes it once.
        assert_eq!(s.system_prompt, None);
        assert_eq!(
            s.effective_custom_system_prompt(&cfg),
            "Endpoint default prompt."
        );
        assert!(s.has_custom_system_prompt(&cfg));
        let prev =
            s.preview_effective_system_prompt(&cfg, &s.effective_custom_system_prompt(&cfg), false);
        assert_eq!(prev.matches("Endpoint default prompt.").count(), 1);

        // Per-session override replaces the endpoint default cleanly without duplication.
        s.system_prompt = Some("Session override.".into());
        assert_eq!(s.effective_custom_system_prompt(&cfg), "Session override.");
        let prev2 = s.preview_effective_system_prompt(&cfg, "Session override.", false);
        assert!(prev2.contains("Session override."));
        assert!(!prev2.contains("Endpoint default prompt."));

        // Explicit per-session clear (Some("")) overrides the endpoint default to empty.
        s.system_prompt = Some(String::new());
        assert_eq!(s.effective_custom_system_prompt(&cfg), "");
        assert!(!s.has_custom_system_prompt(&cfg));

        // Structured model payload preview groups custom prompt & chat history into labeled sections.
        let sections = s.preview_model_payload(
            &cfg,
            "Be concise.",
            false,
            "User: hello\nAssistant: hi there",
        );
        assert!(sections
            .iter()
            .any(|sec| sec.title == "Base System Instructions"));
        assert!(sections
            .iter()
            .any(|sec| sec.title == "Custom System Prompt" && sec.body.contains("Be concise.")));
        let hist = sections
            .iter()
            .find(|sec| sec.title == "Chat History")
            .expect("chat history section");
        assert!(hist.default_collapsed);
        assert!(hist.body.contains("User: hello"));
        // What it is told about teams and questions is previewed even before the session starts.
        assert!(
            sections
                .iter()
                .any(|sec| sec.title.starts_with("Tools for questions")
                    && sec.body.contains("<orchestrator_instructions>")),
            "expected the section in {:?}",
            sections.iter().map(|s| &s.title).collect::<Vec<_>>()
        );
    }
}
