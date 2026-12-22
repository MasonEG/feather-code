//! Traces of a backend's own subagents, and its background tasks.
use super::*;

/// Most text kept of one subagent's transcript, and of its output.
const MAX_TRACE_TEXT: usize = 256 << 10;

/// Drops the oldest part of `text` once it passes the limit; a quarter at a time, so it is not done per token.
fn keep_tail(text: &mut String) {
    const CUT: &str = "[earlier text dropped]\n";
    if text.len() <= MAX_TRACE_TEXT {
        return;
    }
    let mut from = text.len() - MAX_TRACE_TEXT / 4 * 3;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    text.replace_range(..from, CUT);
}

impl NativeSubagentTrace {
    pub(super) fn trim(&mut self) {
        keep_tail(&mut self.transcript);
        keep_tail(&mut self.output);
    }
}

#[derive(Clone, Debug, Default)]
pub struct NativeSubagentTrace {
    pub id: String,
    pub tool_use_id: String,
    pub task_id: String,
    pub label: String,
    pub subagent_type: String,
    pub status: String,
    pub model: String,
    pub transcript: String,
    pub output: String,
    pub error: Option<String>,
    pub tool_count: usize,
    pub duration_ms: u64,
    pub files_touched: Vec<String>,
    pub(super) streaming_delta: bool,
}

#[derive(Clone, Debug)]
pub struct BgTask {
    pub id: String,
    pub label: String,
    pub status: String,
    pub tool_use_id: String,
}

impl Session {
    pub(super) fn record_native_subagent(&mut self, trace: NativeSubagentTrace) {
        let key = trace.tool_use_id.clone();
        if key.is_empty() {
            return;
        }
        if !self.native_subagents.contains_key(&key) {
            self.native_subagent_order.push(key.clone());
        }
        self.native_subagents.insert(key, trace);
    }

    pub fn native_subagent_list(&self) -> Vec<&NativeSubagentTrace> {
        self.native_subagent_order
            .iter()
            .filter_map(|k| self.native_subagents.get(k))
            .collect()
    }

    pub fn find_native_subagent(&self, id: &str) -> Option<&NativeSubagentTrace> {
        self.native_subagents.get(id).or_else(|| {
            self.native_subagents
                .values()
                .find(|t| t.task_id == id || t.id == id)
        })
    }

    pub fn running_bg(&self) -> usize {
        self.bg_tasks
            .iter()
            .filter(|t| t.status == "running")
            .count()
    }

    pub fn task_action(&self, action: &str, task_id: &str) -> Result<(), String> {
        self.live
            .as_ref()
            .ok_or_else(|| "No live agent".to_string())?
            .task(action, task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_subagent_trace_tracks_agent_tool_children_and_tasks() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});

        // 1. Start native Agent tool
        tab.event(
            &json!({
                "kind": "tool",
                "id": "toolu_1",
                "name": "Agent",
                "input": {
                    "subagent_type": "reviewer",
                    "description": "Audit auth module",
                    "prompt": "Check auth.rs",
                    "model": "sonnet"
                }
            }),
            &cfg,
            emit.clone(),
        );
        let tr = tab.native_subagents.get("toolu_1").unwrap();
        assert_eq!(tr.status, "running");
        assert_eq!(tr.subagent_type, "reviewer");
        assert!(tr.label.contains("Audit auth module"));

        // 2. Child delta, tool, tool_result, and task progress
        tab.event(
            &json!({
                "kind": "delta",
                "parent": "toolu_1",
                "block": "text",
                "text": "Scanning files..."
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "tool",
                "id": "child_t1",
                "parent": "toolu_1",
                "name": "Edit",
                "input": {"file_path": "src/auth.rs"}
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "tool_result",
                "id": "child_t1",
                "parent": "toolu_1",
                "is_error": false,
                "content": "Edited src/auth.rs"
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "task",
                "op": "progress",
                "task_id": "task_99",
                "tool_use_id": "toolu_1",
                "tools": 2,
                "ms": 420,
                "summary": "Reviewed auth.rs"
            }),
            &cfg,
            emit.clone(),
        );
        tab.event(
            &json!({
                "kind": "task",
                "op": "end",
                "task_id": "task_99",
                "tool_use_id": "toolu_1",
                "status": "completed",
                "tools": 2,
                "ms": 500,
                "summary": "All good"
            }),
            &cfg,
            emit,
        );

        let tr = tab.native_subagents.get("toolu_1").unwrap();
        assert_eq!(tr.task_id, "task_99");
        assert_eq!(tr.status, "completed");
        assert_eq!(tr.tool_count, 2);
        assert_eq!(tr.duration_ms, 500);
        assert!(tr.output.contains("Scanning files..."));
        assert!(tr.transcript.contains("[tool] Edit"));
        assert_eq!(tr.files_touched, vec!["src/auth.rs".to_string()]);
        assert_eq!(
            tab.attribution
                .attribute(&Path::new(&tab.cwd).join("src/auth.rs"), None),
            "Task:reviewer"
        );
    }

    #[test]
    fn subagent_text_is_bounded_and_keeps_the_newest() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let emit: Emit = Arc::new(|_| {});
        tab.event(
            &json!({"kind": "tool", "id": "a", "name": "Agent", "input": {}}),
            &cfg,
            emit.clone(),
        );
        let chunk = "é".repeat(50_000);
        for _ in 0..20 {
            tab.event(
                &json!({"kind": "delta", "parent": "a", "block": "text", "text": chunk}),
                &cfg,
                emit.clone(),
            );
        }
        tab.event(
            &json!({"kind": "delta", "parent": "a", "block": "text", "text": "the end"}),
            &cfg,
            emit,
        );
        let t = &tab.native_subagents["a"];
        for s in [&t.transcript, &t.output] {
            assert!(s.len() <= MAX_TRACE_TEXT, "{}", s.len());
            assert!(s.starts_with("[earlier text dropped]") && s.ends_with("the end"));
        }
    }
}
