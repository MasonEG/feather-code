//! Permission modes across backends, and relaying children's permission requests.

use super::*;
use crate::backends::NOT_WAITING;

/// How much a mode lets an agent do without asking, comparable across backends.
fn permission_rank(backend: &str, mode: &str) -> Option<u8> {
    Some(match mode {
        "chat" => 0,
        "plan" | "read-only" => 1,
        "dontAsk" => 2,
        "default" => 3,
        "acceptEdits" | "accept-edits" | "workspace-write" => 4,
        "auto" if backend == "claude" => 5,
        "auto" | "bypassPermissions" | "danger-full-access" => 6,
        _ => return None,
    })
}

/// `mode` for `backend`, lowered to the broadest one that is no broader than what the calling subagent has.
pub(super) fn cap_permission_mode(
    backend: &str,
    mode: String,
    caller_backend: &str,
    caller_mode: &str,
) -> String {
    let limit = permission_rank(caller_backend, caller_mode).unwrap_or(0);
    if permission_rank(backend, &mode).is_some_and(|r| r <= limit) {
        return mode;
    }
    let broadest_first: &[&str] = match backend {
        "codex" => &["danger-full-access", "workspace-write", "read-only"],
        "claude" => &[
            "bypassPermissions",
            "auto",
            "acceptEdits",
            "default",
            "dontAsk",
            "plan",
        ],
        b if crate::backends::api::is_api_backend(b) => {
            &["auto", "accept-edits", "default", "plan", "chat"]
        }
        _ => &["auto", "accept-edits", "default", "plan"],
    };
    let fallback = broadest_first.last().copied().unwrap_or("plan");
    broadest_first
        .iter()
        .find(|m| permission_rank(backend, m).is_some_and(|r| r <= limit))
        .unwrap_or(&fallback)
        .to_string()
}

impl Orchestrator {
    /// Badges and pane layout only need the count, not a copy of each tool input.
    pub fn pending_permission_count(&self) -> usize {
        let (lock, _) = &*self.inner.state;
        lock.lock().unwrap().pending_permissions.len()
    }

    pub fn pending_permissions(&self) -> Vec<PendingPermission> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.pending_permissions.clone()
    }

    pub fn respond_permission(
        &self,
        subagent_id: &str,
        request_id: &str,
        decision: &str,
    ) -> Result<(), String> {
        let live = {
            let (lock, _) = &*self.inner.state;
            let st = lock.lock().unwrap();
            let pending = st
                .pending_permissions
                .iter()
                .find(|p| p.subagent_id == subagent_id && p.request_id == request_id)
                .ok_or_else(|| NOT_WAITING.to_string())?;
            if !pending.options.iter().any(|o| o == decision) {
                return Err("That permission choice is unavailable".into());
            }
            let rec = st
                .subagents
                .iter()
                .find(|r| r.id == subagent_id)
                .ok_or_else(|| format!("Unknown subagent id: {subagent_id}"))?;
            rec.live
                .clone()
                .ok_or_else(|| format!("Subagent '{subagent_id}' is not running"))?
        };
        // Not with the state locked: the backend may emit while it answers.
        let res = live.respond(request_id, decision);
        if res.as_ref().is_err_and(|e| e != NOT_WAITING) {
            // The answer did not get through, so the request stays for another try.
            return res;
        }
        let mut waited_ms = 0;
        {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            let at = st
                .pending_permissions
                .iter()
                .position(|p| p.subagent_id == subagent_id && p.request_id == request_id);
            if let Some(at) = at {
                waited_ms =
                    run_log::now_ms().saturating_sub(st.pending_permissions.remove(at).since_ms);
            }
            if let Some(r) = st.subagents.iter_mut().find(|r| r.id == subagent_id) {
                r.approval_wait_ms += waited_ms;
                r.last_event = Instant::now();
                r.streaming_delta = false;
                r.push_live_line(format!(
                    "[approval] {decision}, after {} s",
                    waited_ms / 1000
                ));
            }
        }
        self.inner.log(
            "permission_answer",
            json!({"id": subagent_id, "request_id": request_id, "decision": decision,
                "waited_ms": waited_ms}),
        );
        self.inner.emit_snapshot(subagent_id);
        (self.inner.parent_emit)(json!({
            "kind": "orch_permission_resolved",
            "subagent_id": subagent_id,
            "request_id": request_id,
            "decision": decision,
        }));
        res
    }
}
