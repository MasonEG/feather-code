//! `SessionSnap`, the saved form of a tab.
use super::*;

fn default_schema_slug() -> String {
    DEFAULT_SCHEMA_SLUG.to_string()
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
    #[serde(default = "default_schema_slug")]
    pub schema: String,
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
        let schema = if self.schema.trim().is_empty() {
            DEFAULT_SCHEMA_SLUG.to_string()
        } else {
            self.schema.clone()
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
            schema,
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
    fn snapshot_and_restore_preserves_schema_and_loads_legacy_snapshots() {
        let cfg = json!({});

        // 1. Custom schema survives snapshot() -> SessionSnap / Session::restore()
        let mut tab = Session::new(&cfg);
        assert_eq!(tab.schema, DEFAULT_SCHEMA_SLUG);
        tab.schema = "custom-team".to_string();
        let snap_val = tab.snapshot();
        assert_eq!(snap_val["schema"], "custom-team");

        let snap_struct: SessionSnap = serde_json::from_value(snap_val.clone()).unwrap();
        assert_eq!(snap_struct.schema, "custom-team");

        let restored = Session::restore(&snap_val, &cfg);
        assert_eq!(restored.schema, "custom-team");

        // 2. Legacy snapshot without `schema` field deserializes cleanly with default-same-model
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
            "attachments": []
        });
        let legacy_struct: SessionSnap = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(legacy_struct.schema, DEFAULT_SCHEMA_SLUG);

        let restored_legacy = Session::restore(&legacy, &cfg);
        assert_eq!(restored_legacy.schema, DEFAULT_SCHEMA_SLUG);
        assert_eq!(restored_legacy.resume, "abc-123");
    }
}
