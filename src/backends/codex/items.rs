//! Converts app-server item notifications into transcript events.

use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

const MAX_PENDING: usize = 64;
const MAX_RECENT: usize = 128;
const MAX_ID_BYTES: usize = 512;
const MAX_PREFIX_BYTES: usize = 64 * 1024;

enum Pending {
    Text(Option<String>),
    Tool,
}

#[derive(Default)]
pub(super) struct Items {
    turn: u64,
    pending: HashMap<String, Pending>,
    completed: VecDeque<String>,
}

impl Items {
    pub(super) fn notify(&mut self, method: &str, params: &Value, turn: u64, emit: &dyn Fn(Value)) {
        if self.turn != turn {
            self.turn = turn;
            self.pending.clear();
            self.completed.clear();
        }
        let item = &params["item"];
        let id = match method {
            "item/started" | "item/completed" => &item["id"],
            "item/agentMessage/delta" | "item/plan/delta" => &params["itemId"],
            "turn/plan/updated" => {
                update_plan(&params["plan"], emit);
                return;
            }
            _ => return,
        };
        let Some(id) = id
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= MAX_ID_BYTES)
        else {
            return;
        };
        if self.completed.iter().any(|recent| recent == id) {
            return;
        }
        if matches!(method, "item/agentMessage/delta" | "item/plan/delta") {
            if let Some(text) = params["delta"].as_str() {
                self.stream_text(id, text, emit);
            }
            return;
        }

        let done = method == "item/completed";
        match item["type"].as_str() {
            Some("agentMessage" | "plan") => {
                let Some(text) = item["text"].as_str() else {
                    return;
                };
                if done {
                    self.finish_text(id, text, emit);
                } else if !self.pending.contains_key(id) {
                    self.stream_text(id, text, emit);
                }
            }
            Some("reasoning") if done => {
                let summary = reasoning_text(&item["summary"]);
                let text = if summary.is_empty() {
                    reasoning_text(&item["content"])
                } else {
                    summary
                };
                if !text.is_empty() {
                    emit(
                        json!({"kind": "block", "key": self.key(id), "block": "thinking", "text": text}),
                    );
                }
            }
            Some("commandExecution") => {
                let Some(command) = item["command"].as_str() else {
                    return;
                };
                if self.start_tool(id, done) {
                    map_exec(
                        "item.started",
                        json!({"type": "command_execution", "id": id, "command": command}),
                        turn,
                        emit,
                    );
                }
                if done {
                    map_exec(
                        "item.completed",
                        json!({
                            "type": "command_execution",
                            "id": id,
                            "aggregated_output": item["aggregatedOutput"].as_str().unwrap_or(""),
                            "exit_code": item["exitCode"],
                            "status": exec_status(item),
                        }),
                        turn,
                        emit,
                    );
                }
            }
            Some("fileChange") if done => {
                let changes: Vec<_> = item["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|change| {
                        let path = change["path"].as_str()?;
                        let kind = &change["kind"];
                        Some(json!({
                            "path": path,
                            "kind": kind.as_str().or_else(|| kind["type"].as_str()).unwrap_or("?"),
                            "move_path": kind["move_path"],
                            "diff": change["diff"],
                        }))
                    })
                    .collect();
                // At completion the patch has its definitive changes for file attribution.
                map_exec(
                    "item.completed",
                    json!({
                        "type": "file_change",
                        "id": id,
                        "changes": changes,
                        "status": exec_status(item),
                    }),
                    turn,
                    emit,
                );
            }
            Some("mcpToolCall") => {
                let (Some(server), Some(tool)) = (item["server"].as_str(), item["tool"].as_str())
                else {
                    return;
                };
                if self.start_tool(id, done) {
                    map_exec(
                        "item.started",
                        json!({
                            "type": "mcp_tool_call",
                            "id": id,
                            "server": server,
                            "tool": tool,
                            "arguments": item["arguments"],
                        }),
                        turn,
                        emit,
                    );
                }
                if done {
                    mcp_result(item, &self.key(id), emit);
                }
            }
            Some("webSearch") if done => {
                let Some(query) = item["query"].as_str() else {
                    return;
                };
                map_exec(
                    "item.completed",
                    json!({"type": "web_search", "id": id, "query": query}),
                    turn,
                    emit,
                );
            }
            _ => return,
        }
        if done {
            if self.completed.len() == MAX_RECENT {
                self.completed.pop_front();
            }
            self.completed.push_back(id.into());
        }
    }

    fn key(&self, id: &str) -> String {
        format!("{}:{id}", self.turn)
    }

    fn stream_text(&mut self, id: &str, text: &str, emit: &dyn Fn(Value)) {
        if text.is_empty() {
            return;
        }
        if self.pending.len() < MAX_PENDING && !self.pending.contains_key(id) {
            self.pending
                .insert(id.into(), Pending::Text(Some(String::new())));
        }
        let Some(Pending::Text(prefix)) = self.pending.get_mut(id) else {
            // When the pending limit is reached, the completed item still shows the full text.
            return;
        };
        if let Some(buffer) = prefix {
            if text.len() <= MAX_PREFIX_BYTES - buffer.len() {
                buffer.push_str(text);
            } else {
                // Deltas can continue. The completion will replace the block by key.
                *prefix = None;
            }
        }
        emit(json!({"kind": "delta", "key": self.key(id), "block": "text", "text": text}));
    }

    fn finish_text(&mut self, id: &str, text: &str, emit: &dyn Fn(Value)) {
        let pending = self.pending.remove(id);
        if let Some(suffix) = match &pending {
            Some(Pending::Text(Some(prefix))) => text.strip_prefix(prefix),
            _ => None,
        } {
            if !suffix.is_empty() {
                emit(
                    json!({"kind": "delta", "key": self.key(id), "block": "text", "text": suffix}),
                );
            }
        } else if !text.is_empty() || matches!(pending, Some(Pending::Text(_))) {
            emit(json!({"kind": "block", "key": self.key(id), "block": "text", "text": text}));
        }
    }

    fn start_tool(&mut self, id: &str, done: bool) -> bool {
        if done {
            // Supply a start if the server sent only a completed item.
            return !matches!(self.pending.remove(id), Some(Pending::Tool));
        }
        if self.pending.len() == MAX_PENDING || self.pending.contains_key(id) {
            return false;
        }
        self.pending.insert(id.into(), Pending::Tool);
        true
    }
}

fn map_exec(kind: &str, item: Value, turn: u64, emit: &dyn Fn(Value)) {
    // Only the legacy mapper's thread-start branch uses the thread, model, and directory.
    super::map(
        &json!({"type": kind, "item": item}),
        emit,
        &Mutex::default(),
        "",
        "",
        turn,
    );
}

fn exec_status(item: &Value) -> &str {
    match item["status"].as_str() {
        Some("declined") => "failed",
        Some(status) => status,
        None => "",
    }
}

fn reasoning_text(parts: &Value) -> String {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn update_plan(plan: &Value, emit: &dyn Fn(Value)) {
    let Some(steps) = plan.as_array() else {
        return;
    };
    let entries: Vec<_> = steps
        .iter()
        .filter_map(|step| {
            let content = step["step"].as_str()?;
            let status = match step["status"].as_str() {
                Some("completed") => "completed",
                Some("inProgress") => "in_progress",
                _ => "pending",
            };
            Some(json!({"content": content, "status": status}))
        })
        .collect();
    emit(json!({"kind": "plan", "entries": entries}));
}

fn mcp_result(item: &Value, id: &str, emit: &dyn Fn(Value)) {
    use super::super::{extract_images, flatten_text};

    let error = &item["error"];
    let result = &item["result"];
    let body = &result["content"];
    let content = if !error.is_null() {
        error["message"]
            .as_str()
            .map_or_else(|| flatten_text(error), str::to_owned)
    } else if body.as_array().is_some_and(|parts| !parts.is_empty()) {
        flatten_text(body)
    } else {
        flatten_text(&result["structuredContent"])
    };
    let failed = !error.is_null() || exec_status(item) == "failed" || result["isError"] == true;
    let mut event =
        json!({"kind": "tool_result", "id": id, "content": content, "is_error": failed});
    let images = extract_images(body);
    if !images.is_empty() {
        event["images"] = json!(images);
    }
    emit(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Trace {
        turn: u64,
        items: Items,
        events: RefCell<Vec<Value>>,
    }

    impl Trace {
        fn notify(&mut self, method: &str, params: Value) {
            self.items.notify(method, &params, self.turn, &|event| {
                self.events.borrow_mut().push(event);
            });
        }

        fn start(&mut self, item: Value) {
            self.notify("item/started", json!({"item": item}));
        }

        fn complete(&mut self, item: Value) {
            self.notify("item/completed", json!({"item": item}));
        }

        fn delta(&mut self, id: &str, text: &str) {
            self.notify(
                "item/agentMessage/delta",
                json!({"itemId": id, "delta": text}),
            );
        }

        fn take(&self) -> Vec<Value> {
            self.events.take()
        }
    }

    fn message(id: &str, text: &str) -> Value {
        json!({"type": "agentMessage", "id": id, "text": text})
    }

    #[test]
    fn assistant_completion_ignores_matching_text_and_appends_only_the_suffix() {
        let mut trace = Trace::default();
        trace.start(message("a", ""));
        trace.delta("a", "é");
        trace.delta("b", "Hello 🐈");
        trace.complete(message("a", "é"));
        trace.complete(message("b", "Hello 🐈!"));
        trace.complete(message("b", "Hello 🐈!"));
        trace.delta("b", "late");
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "delta", "key": "0:a", "block": "text", "text": "é"}),
                json!({"kind": "delta", "key": "0:b", "block": "text", "text": "Hello 🐈"}),
                json!({"kind": "delta", "key": "0:b", "block": "text", "text": "!"}),
            ]
        );
        assert!(trace.items.pending.is_empty());
    }

    #[test]
    fn assistant_completion_replaces_a_corrected_prefix_on_the_same_key() {
        let mut trace = Trace::default();
        trace.start(message("a", "Draft"));
        trace.start(message("a", "Draft"));
        trace.complete(message("a", "Final"));
        trace.delta("b", "Prefix");
        trace.complete(message("b", ""));
        trace.complete(message("c", ""));
        trace.complete(message("d", "Final only"));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "delta", "key": "0:a", "block": "text", "text": "Draft"}),
                json!({"kind": "block", "key": "0:a", "block": "text", "text": "Final"}),
                json!({"kind": "delta", "key": "0:b", "block": "text", "text": "Prefix"}),
                json!({"kind": "block", "key": "0:b", "block": "text", "text": ""}),
                json!({"kind": "block", "key": "0:d", "block": "text", "text": "Final only"}),
            ]
        );
    }

    #[test]
    fn new_turn_reuses_item_ids_without_retaining_streams() {
        let mut trace = Trace::default();
        trace.delta("a", "Old");
        trace.complete(message("b", "Old"));
        trace.take();
        trace.turn = 1;
        trace.delta("b", "New");
        trace.complete(message("b", "New"));
        trace.complete(message("a", "Older"));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "delta", "key": "1:b", "block": "text", "text": "New"}),
                json!({"kind": "block", "key": "1:a", "block": "text", "text": "Older"}),
            ]
        );
    }

    #[test]
    fn limits_release_large_prefixes_and_keep_later_completions() {
        let mut trace = Trace::default();
        let prefix = "é".repeat(MAX_PREFIX_BYTES / 2);
        trace.delta("long", &prefix);
        trace.delta("long", "!");
        assert!(matches!(
            trace.items.pending.get("long"),
            Some(Pending::Text(None))
        ));
        trace.take();
        let full = format!("{prefix}! Done");
        trace.complete(message("long", &full));
        assert_eq!(
            trace.take(),
            [json!({"kind": "block", "key": "0:long", "block": "text", "text": full})]
        );

        for n in 0..=MAX_PENDING {
            trace.delta(&n.to_string(), "Pending");
        }
        assert_eq!(trace.items.pending.len(), MAX_PENDING);
        assert_eq!(trace.take().len(), MAX_PENDING);
        trace.complete(message(&MAX_PENDING.to_string(), "Still visible"));
        assert_eq!(trace.take()[0]["text"], "Still visible");
        for n in 0..=MAX_RECENT {
            trace.complete(message(&n.to_string(), "Complete"));
        }
        assert!(trace.items.pending.is_empty());
        assert_eq!(trace.items.completed.len(), MAX_RECENT);
    }

    #[test]
    fn reasoning_prefers_the_summary_and_falls_back_to_content() {
        let mut trace = Trace::default();
        trace.start(json!({"id": "a", "type": "reasoning", "summary": [], "content": []}));
        assert!(trace.take().is_empty());
        trace.complete(json!({
            "id": "a", "type": "reasoning",
            "summary": ["First", "Second"], "content": ["Raw reasoning"]
        }));
        trace.complete(json!({
            "id": "b", "type": "reasoning", "summary": [], "content": ["Raw reasoning"]
        }));
        trace.complete(json!({"id": "c", "type": "reasoning", "summary": [], "content": []}));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "block", "key": "0:a", "block": "thinking", "text": "First\n\nSecond"}),
                json!({"kind": "block", "key": "0:b", "block": "thinking", "text": "Raw reasoning"}),
            ]
        );
    }

    #[test]
    fn command_lifecycle_pairs_calls_with_outputs_and_marks_failures() {
        let mut trace = Trace::default();
        let start = json!({"type": "commandExecution", "id": "a", "command": "false", "status": "inProgress"});
        trace.start(start.clone());
        trace.start(start);
        trace.complete(json!({
            "type": "commandExecution", "id": "a", "command": "false",
            "status": "completed", "exitCode": 1, "aggregatedOutput": "failed\n"
        }));
        trace.complete(json!({
            "type": "commandExecution", "id": "b", "command": "true",
            "status": "declined", "exitCode": null, "aggregatedOutput": null
        }));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "tool", "id": "0:a", "name": "shell", "input": {"command": "false"}}),
                json!({"kind": "tool_result", "id": "0:a", "content": "failed\n", "is_error": true}),
                json!({"kind": "tool", "id": "0:b", "name": "shell", "input": {"command": "true"}}),
                json!({"kind": "tool_result", "id": "0:b", "content": "", "is_error": true}),
            ]
        );
    }

    #[test]
    fn file_changes_use_completed_paths_and_preserve_diff_and_move_information() {
        let mut trace = Trace::default();
        trace.start(
            json!({"type": "fileChange", "id": "patch", "changes": [], "status": "inProgress"}),
        );
        assert!(trace.take().is_empty());
        let completed = json!({
            "type": "fileChange", "id": "patch", "status": "declined", "changes": [
                {"kind": {"type": "update", "move_path": "new.rs"}, "path": "old.rs", "diff": "diff"},
                {"kind": {"type": "add"}, "path": "added.rs", "diff": "contents"}
            ]
        });
        trace.complete(completed.clone());
        trace.complete(completed);
        let events = trace.take();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["name"], "apply_patch");
        assert_eq!(
            events[0]["input"]["changes"][0],
            json!({"kind": "update", "path": "old.rs", "move_path": "new.rs", "diff": "diff"})
        );
        assert_eq!(
            events[1],
            json!({"kind": "tool_result", "id": "0:patch", "content": "update old.rs\nadd added.rs", "is_error": true})
        );
    }

    #[test]
    fn mcp_calls_flatten_success_and_error_bodies() {
        let mut trace = Trace::default();
        let start = |id| {
            json!({
                "type": "mcpToolCall", "id": id, "server": "files", "tool": "read",
                "arguments": {"path": "a.txt"}, "status": "inProgress"
            })
        };
        let mut ok = start("ok");
        trace.start(ok.clone());
        ok["status"] = json!("completed");
        ok["result"] = json!({"content": [{"type": "text", "text": "read result"}]});
        trace.complete(ok);
        let mut error = start("err");
        error["status"] = json!("failed");
        error["error"] = json!({"message": "read failed"});
        trace.complete(error);
        let mut failed_status_only = start("status");
        failed_status_only["status"] = json!("failed");
        failed_status_only["result"] = json!({"content": [], "structuredContent": {"ok": false}});
        trace.complete(failed_status_only);
        let events = trace.take();
        assert_eq!(events.len(), 6);
        assert_eq!(
            events[0],
            json!({"kind": "tool", "id": "0:ok", "name": "mcp:files:read", "input": {"path": "a.txt"}})
        );
        assert_eq!(
            events[1],
            json!({"kind": "tool_result", "id": "0:ok", "content": "read result", "is_error": false})
        );
        assert_eq!(
            events[3],
            json!({"kind": "tool_result", "id": "0:err", "content": "read failed", "is_error": true})
        );
        assert_eq!(events[5]["is_error"], true);
        assert_eq!(
            serde_json::from_str::<Value>(events[5]["content"].as_str().unwrap()).unwrap(),
            json!({"ok": false})
        );
    }

    #[test]
    fn plans_map_checklist_updates_and_stream_prose() {
        let mut trace = Trace::default();
        trace.notify(
            "turn/plan/updated",
            json!({"plan": [
                {"step": "Inspect", "status": "completed"},
                {"step": "Build", "status": "inProgress"},
                {"step": "Verify", "status": "pending"}
            ]}),
        );
        trace.start(json!({"type": "plan", "id": "p", "text": ""}));
        trace.notify("item/plan/delta", json!({"itemId": "p", "delta": "# Plan"}));
        trace.complete(json!({"type": "plan", "id": "p", "text": "# Plan\n1. Inspect"}));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "plan", "entries": [
                    {"content": "Inspect", "status": "completed"},
                    {"content": "Build", "status": "in_progress"},
                    {"content": "Verify", "status": "pending"}
                ]}),
                json!({"kind": "delta", "key": "0:p", "block": "text", "text": "# Plan"}),
                json!({"kind": "delta", "key": "0:p", "block": "text", "text": "\n1. Inspect"}),
            ]
        );
    }

    #[test]
    fn web_search_and_irrelevant_notifications() {
        let mut trace = Trace::default();
        trace.notify("item/agentMessage/delta", json!({"delta": "missing id"}));
        trace.delta("", "empty id");
        trace.delta(&"a".repeat(MAX_ID_BYTES + 1), "oversized id");
        trace.notify(
            "item/agentMessage/delta",
            json!({"itemId": "bad", "delta": 9}),
        );
        trace.complete(json!({"type": "agentMessage", "id": "c", "text": 42}));
        trace.complete(json!({"type": "userMessage", "id": "c", "content": []}));
        trace.notify("turn/plan/updated", json!({}));
        trace.notify("turn/completed", json!({}));
        assert!(trace.take().is_empty());
        assert!(trace.items.pending.is_empty());
        assert!(trace.items.completed.is_empty());
        trace.complete(json!({"type": "webSearch", "id": "c", "query": "weather"}));
        assert_eq!(
            trace.take(),
            [
                json!({"kind": "tool", "id": "0:c", "name": "web_search", "input": {"query": "weather"}}),
                json!({"kind": "tool_result", "id": "0:c", "content": "", "is_error": false}),
            ]
        );
    }
}
