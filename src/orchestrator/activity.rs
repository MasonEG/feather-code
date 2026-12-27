//! What each subagent is doing right now: its log, the tools it is running and the approvals it waits for.

use super::*;
use std::collections::VecDeque;

/// How long an approval may stay open before it ends its starter's wait: someone at the keyboard is faster.
pub(super) const APPROVAL_NOTICE: Duration =
    Duration::from_millis(if cfg!(test) { 150 } else { 30_000 });
/// Lines `read_subagent_log` returns by default, and at most.
const LOG_LINES: (u64, u64) = (50, 200);
/// Longest text returned of one line.
const LOG_TEXT: usize = 2 << 10;
/// Longest description of a tool call.
const TOOL_TEXT: usize = 200;

/// One line of a subagent's log. A streamed reply is one line that grows.
pub(super) struct LogLine {
    pub(super) seq: u64,
    pub(super) at: Instant,
    pub(super) text: String,
}

#[derive(Default)]
pub(super) struct LiveLog {
    lines: VecDeque<LogLine>,
    next: u64,
}

impl LiveLog {
    pub(super) fn push(&mut self, text: String) {
        if self.lines.len() >= MAX_LIVE_LINES {
            self.lines.pop_front();
        }
        self.next += 1;
        self.lines.push_back(LogLine {
            seq: self.next,
            at: Instant::now(),
            text,
        });
    }

    /// Adds to the last line. It gets a new place, so that a reader who saw its start also sees the rest.
    pub(super) fn append(&mut self, text: &str) {
        let Some(last) = self.lines.back_mut() else {
            return self.push(text.to_string());
        };
        self.next += 1;
        last.seq = self.next;
        last.at = Instant::now();
        last.text.push_str(text);
    }

    pub(super) fn texts(&self) -> Vec<String> {
        self.lines.iter().map(|l| l.text.clone()).collect()
    }
}

pub(super) struct RunningTool {
    pub(super) id: String,
    pub(super) text: String,
    pub(super) since: Instant,
}

fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    format!("{}…", &text[..text.floor_char_boundary(max)])
}

/// A tool call in one line: its name and the part of its input that says most.
pub fn describe_tool(name: &str, input: &Value) -> String {
    let said = match input {
        Value::String(s) => Some(s.as_str()),
        _ => [
            "command",
            "file_path",
            "path",
            "notebook_path",
            "pattern",
            "query",
            "url",
            "description",
            "prompt",
            "id",
        ]
        .iter()
        .find_map(|k| input[*k].as_str()),
    };
    match said.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!(
            "{name}: {}",
            cut(
                &s.split_whitespace().collect::<Vec<_>>().join(" "),
                TOOL_TEXT
            )
        ),
        None => name.to_string(),
    }
}

impl PendingPermission {
    pub fn waited(&self) -> Duration {
        Duration::from_millis(run_log::now_ms().saturating_sub(self.since_ms))
    }

    fn to_agent(&self) -> Value {
        json!({
            "id": self.subagent_id,
            "label": self.subagent_label,
            "request": describe_tool(&self.tool, &self.input),
            "reason": self.reason,
            "waiting_s": self.waited().as_secs(),
        })
    }
}

impl OrchState {
    /// "waiting_for_approval", "running_check", "running_tool" or "working"; for one that is not running, its status.
    pub(super) fn activity<'a>(&self, r: &'a SubagentRecord) -> &'a str {
        if r.status != "running" {
            &r.status
        } else if self
            .pending_permissions
            .iter()
            .any(|p| p.subagent_id == r.id)
        {
            "waiting_for_approval"
        } else if r.finishing {
            "running_check"
        } else if !r.running_tools.is_empty() {
            "running_tool"
        } else {
            "working"
        }
    }

    pub(super) fn progress(&self, r: &SubagentRecord) -> Value {
        let mut v = json!({
            "id": r.id,
            "label": r.label,
            "activity": self.activity(r),
            "tool_count": r.tool_count,
        });
        if r.status == "running" {
            v["running_s"] = json!(r.started_at.elapsed().as_secs());
            v["quiet_s"] = json!(r.last_event.elapsed().as_secs());
        }
        if let Some(t) = r.running_tools.first() {
            v["tool"] = json!(t.text);
            v["tool_s"] = json!(t.since.elapsed().as_secs());
        }
        v
    }

    /// Whether an approval belongs to one of `ids` or to a subagent below them.
    fn concerns(&self, p: &PendingPermission, ids: &[String]) -> bool {
        let mut at = Some(p.subagent_id.as_str());
        while let Some(id) = at {
            if ids.iter().any(|i| i == id) {
                return true;
            }
            at = self.record(id).and_then(|r| r.parent_id.as_deref());
        }
        false
    }

    /// When the first approval that `caller` has not been told of is due to end its wait.
    pub(super) fn approval_due(&self, caller: &str, ids: &[String]) -> Option<Duration> {
        self.pending_permissions
            .iter()
            .filter(|p| !p.told.contains(caller) && self.concerns(p, ids))
            .map(|p| APPROVAL_NOTICE.saturating_sub(p.waited()))
            .min()
    }

    /// The open approvals below `ids`, which `caller` has been told of from now on.
    pub(super) fn tell_approvals(&mut self, caller: &str, ids: &[String]) -> Vec<Value> {
        let open: Vec<usize> = (0..self.pending_permissions.len())
            .filter(|i| self.concerns(&self.pending_permissions[*i], ids))
            .collect();
        open.into_iter()
            .map(|i| {
                let p = &mut self.pending_permissions[i];
                p.told.insert(caller.to_string());
                let mut v = p.to_agent();
                v["request_id"] = json!(p.request_id);
                v
            })
            .collect()
    }

    /// Forgets the approvals that `gone` picks. Returns what to tell the UI once the state is unlocked.
    pub(super) fn drop_approvals(
        &mut self,
        gone: impl Fn(&PendingPermission) -> bool,
    ) -> Vec<Value> {
        let (dropped, kept) = std::mem::take(&mut self.pending_permissions)
            .into_iter()
            .partition::<Vec<_>, _>(gone);
        self.pending_permissions = kept;
        dropped
            .iter()
            .map(|p| {
                self.push_line(&p.subagent_id, "[approval] no longer needed".into());
                if let Some(r) = self.subagents.iter_mut().find(|r| r.id == p.subagent_id) {
                    r.approval_wait_ms += p.waited().as_millis() as u64;
                }
                json!({
                    "kind": "orch_permission_resolved",
                    "subagent_id": p.subagent_id,
                    "request_id": p.request_id,
                    "decision": "cancelled",
                })
            })
            .collect()
    }
}

impl OrchestratorInner {
    /// Reports approvals that ended without an answer.
    pub(super) fn report_dropped(&self, events: Vec<Value>) {
        for e in events {
            self.log(
                "permission_cancelled",
                json!({"id": e["subagent_id"], "request_id": e["request_id"]}),
            );
            (self.parent_emit)(e);
        }
    }

    pub(super) fn read_subagent_log(
        &self,
        caller: &Caller,
        params: &Value,
    ) -> Result<Value, String> {
        let id = params["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Missing required 'id' parameter")?;
        let limit = params["limit"].as_u64().unwrap_or(LOG_LINES.0);
        let limit = limit.clamp(1, LOG_LINES.1) as usize;
        let after = params["after"].as_u64();
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let r = &st.subagents[st.target(caller, id)?];
        let new: Vec<&LogLine> = r
            .live_lines
            .lines
            .iter()
            .filter(|l| l.seq > after.unwrap_or(0))
            .collect();
        // With `after` a reader goes on from there; without it the newest lines matter.
        let from = match after {
            Some(_) => 0,
            None => new.len().saturating_sub(limit),
        };
        let shown = &new[from..new.len().min(from + limit)];
        let mut res = st.progress(r);
        res["status"] = json!(r.status);
        res["error"] = json!(r.error);
        res["lines"] = shown
            .iter()
            .map(|l| json!({"seq": l.seq, "ago_s": l.at.elapsed().as_secs(), "text": cut(&l.text, LOG_TEXT)}))
            .collect();
        res["next_after"] = json!(shown.last().map_or(after.unwrap_or(0), |l| l.seq));
        res["more"] = json!(from + shown.len() < new.len());
        let approvals: Vec<Value> = st
            .pending_permissions
            .iter()
            .filter(|p| p.subagent_id == id)
            .map(PendingPermission::to_agent)
            .collect();
        if !approvals.is_empty() {
            res["waiting_for_approval"] = json!(approvals);
        }
        Ok(res)
    }
}
