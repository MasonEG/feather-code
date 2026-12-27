//! Waiting for, listing and taking back children's results.

use super::messaging::MAIN;
use super::*;

const APPROVAL_NOTE: &str = "These subagents can do nothing until the user answers, in the Inspector's Status tab. \
    You cannot answer for them. Tell the user now which one asks for what, then wait again: an approval ends a wait \
    only once.";

impl OrchState {
    /// The agents a worker may message besides its siblings and its own subagents (`below`).
    fn contacts(&self, id: &str, below: &[String]) -> Value {
        let siblings = self.siblings(id);
        let others = self.subagents.iter().filter(|r| {
            r.id != id
                && !matches!(r.status.as_str(), "stopped" | "exited")
                && !below.contains(&r.id)
                && !siblings.iter().any(|s| s.id == r.id)
        });
        let entry = |r: &SubagentRecord| {
            let slot = self.schema.workers.iter().find(|w| w.id == r.slot_id);
            json!({
                "id": r.id,
                "label": r.label,
                "slot_id": r.slot_id,
                "purpose": slot.map_or("", |w| w.purpose.as_str()),
                "status": r.status,
                "parent": r.parent_id.as_deref().unwrap_or(MAIN),
            })
        };
        std::iter::once(json!({"id": MAIN, "label": "main session"}))
            .chain(others.map(entry))
            .collect()
    }
}

impl OrchestratorInner {
    /// Takes back results that a disconnected or cancelled caller never received.
    pub(super) fn undeliver(&self, caller: &Caller, result: &Value) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        for done in result["completed"].as_array().into_iter().flatten() {
            if let Some(r) = st
                .subagents
                .iter_mut()
                .find(|r| done["id"] == r.id.as_str())
            {
                r.delivered_to.remove(caller.key());
            }
        }
        for told in result["waiting_for_approval"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for p in &mut st.pending_permissions {
                if told["id"] == p.subagent_id.as_str()
                    && told["request_id"] == p.request_id.as_str()
                {
                    p.told.remove(caller.key());
                }
            }
        }
        if let Some(first) = result["posts"][0]["seq"].as_u64() {
            let seen = st.chat_seen(caller.key());
            *seen = (*seen).min(first - 1);
        }
        cvar.notify_all();
        drop(st);
        let messages: Vec<AgentMessage> =
            serde_json::from_value(result["messages"].clone()).unwrap_or_default();
        if !messages.is_empty() {
            self.put_back(caller.key(), messages);
        }
    }

    pub(super) fn wait_subagents(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let explicit_ids: Option<Vec<String>> = params
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        let wait_all = params
            .get("wait_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS);

        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();

        // Without ids, "any" means any result this caller has not seen yet; otherwise every later wait would
        // return the first finished subagent again at once.
        let only_new = explicit_ids.is_none() && !wait_all;
        let target_ids: Vec<String> = match explicit_ids {
            Some(ids) => {
                for id in &ids {
                    st.target(caller, id)?;
                }
                ids
            }
            None => st.permitted(caller),
        };
        let running = |st: &OrchState| -> Vec<String> {
            st.subagents
                .iter()
                .filter(|r| r.status == "running" && target_ids.contains(&r.id))
                .map(|r| r.id.clone())
                .collect()
        };
        let is_ready = |r: &SubagentRecord| {
            r.status != "running"
                && target_ids.contains(&r.id)
                && !(only_new && r.delivered_to.contains(caller.key()))
        };

        // A day at most: a larger number of milliseconds could overflow the clock.
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(86_400_000));
        let timed_out = loop {
            // A subagent may wait for an answer to its message, so that ends the wait too.
            if running(&st).is_empty()
                || !st.inbox(caller.key()).is_empty()
                || (!wait_all && st.subagents.iter().any(&is_ready))
            {
                break false;
            }
            let due = st.approval_due(caller.key(), &target_ids);
            if due.is_some_and(|d| d.is_zero()) {
                break false;
            }
            let now = Instant::now();
            if now >= deadline || self.shutdown.load(Ordering::Acquire) {
                break true;
            }
            let nap = due.map_or(deadline - now, |d| d.min(deadline - now));
            st = cvar.wait_timeout(st, nap).unwrap().0;
        };

        let still_running = running(&st);
        let mut completed = Vec::new();
        for id in &target_ids {
            if let Some(rec) = st.subagents.iter_mut().find(|r| &r.id == id) {
                if is_ready(rec) {
                    completed.push(rec.wait_result_json());
                    rec.delivered_to.insert(caller.key().to_string());
                }
            }
        }

        let mut res = json!({
            "timed_out": timed_out,
            "completed": completed,
            "still_running": still_running,
        });
        let progress: Vec<Value> = still_running
            .iter()
            .filter_map(|id| st.record(id).map(|r| st.progress(r)))
            .collect();
        if !progress.is_empty() {
            res["progress"] = json!(progress);
        }
        let approvals = st.tell_approvals(caller.key(), &target_ids);
        if !approvals.is_empty() {
            res["waiting_for_approval"] = json!(approvals);
            res["note"] = json!(APPROVAL_NOTE);
        }
        let messages = std::mem::take(st.inbox(caller.key()));
        if !messages.is_empty() {
            res["messages"] = json!(messages);
        }
        Ok(res)
    }

    pub(super) fn list_subagents(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let include_completed = params
            .get("include_completed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let permitted = st.permitted(caller);
        let active_count = st
            .subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running" && permitted.contains(&r.id))
            .count();
        let subagents: Vec<Value> = st
            .subagents
            .iter()
            .filter(|r| permitted.contains(&r.id))
            .filter(|r| include_completed || r.status == "running")
            .map(|r| {
                let mut v = r.summary_json();
                if let Value::Object(progress) = st.progress(r) {
                    for (key, value) in progress {
                        v[key] = value;
                    }
                }
                v
            })
            .collect();
        let mut res = json!({
            "active_count": active_count,
            "global_active": self.global_active.load(Ordering::Acquire),
            "session_count": permitted.len(),
            "concurrent_cap_enabled": st.schema.concurrent_cap_enabled,
            "concurrent_cap": st.schema.concurrent_cap,
            "session_limit": st.schema.session_limit.max(1),
            "subagents": subagents,
        });
        if let Some(id) = caller.id.as_deref().filter(|_| st.schema.peer_messaging) {
            res["you"] = json!(id);
            res["peers"] = st
                .siblings(id)
                .iter()
                .map(|r| {
                    json!({"id": r.id, "label": r.label, "slot_id": r.slot_id, "status": r.status})
                })
                .collect();
            if st.record(id).is_some_and(|r| r.contacts_everyone) {
                res["contacts"] = st.contacts(id, &permitted);
            }
        }
        Ok(res)
    }
}
