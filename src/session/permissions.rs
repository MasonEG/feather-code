//! Permission requests of the main agent that wait for an answer.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingMainPermission {
    pub request_id: String,
    pub tool: String,
    pub reason: String,
    pub input: Value,
    pub options: Vec<String>,
    pub grant_scope: String,
}

impl Session {
    pub fn queue_main_permission(&mut self, ev: &Value) {
        let request_id = ev["request_id"].as_str().unwrap_or("").to_string();
        let tool = ev["tool"].as_str().unwrap_or("tool").to_string();
        let reason = ev["reason"].as_str().unwrap_or("").to_string();
        let input = ev["input"].clone();
        if !request_id.is_empty()
            && self
                .pending_main_perms
                .iter()
                .any(|p| p.request_id == request_id)
        {
            return;
        }
        let (options, grant_scope) = crate::permission_modes::request_choices(ev);
        self.pending_main_perms.push(PendingMainPermission {
            request_id,
            tool,
            reason,
            input,
            options,
            grant_scope,
        });
    }

    pub fn resolve_main_permission(
        &mut self,
        request_id: &str,
        decision: &str,
    ) -> Result<(), String> {
        let live = self
            .live
            .clone()
            .ok_or_else(|| "No live agent".to_string())?;
        let idx = self
            .pending_main_perms
            .iter()
            .position(|p| p.request_id == request_id)
            .ok_or_else(|| format!("Unknown permission request: {request_id}"))?;
        if !self.pending_main_perms[idx]
            .options
            .iter()
            .any(|o| o == decision)
        {
            return Err("That permission choice is unavailable".into());
        }
        match live.respond(request_id, decision) {
            Ok(()) => {
                self.pending_main_perms.remove(idx);
                Ok(())
            }
            Err(e) if e == crate::backends::NOT_WAITING => {
                self.pending_main_perms.remove(idx);
                Err(e)
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn pending_main_permissions_queue_resolve_and_clear_on_stop() {
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        let mock = MockBackend::new(false);
        tab.live = Some(mock.clone());

        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-1",
            "tool": "Bash",
            "reason": "Run tests",
            "input": {"command": "cargo test"}
        }));
        // Duplicate request_id is ignored
        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-1",
            "tool": "Bash",
        }));
        tab.queue_main_permission(&json!({
            "kind": "permission",
            "request_id": "req-2",
            "tool": "Edit",
        }));
        assert_eq!(tab.pending_main_perms.len(), 2);

        assert!(tab.resolve_main_permission("req-1", "always").is_err());
        tab.resolve_main_permission("req-1", "allow").unwrap();
        assert_eq!(
            mock.perm_responses(),
            vec![("req-1".into(), "allow".into())]
        );
        assert_eq!(tab.pending_main_perms.len(), 1);
        assert!(tab.resolve_main_permission("missing", "deny").is_err());

        tab.stop();
        assert!(tab.pending_main_perms.is_empty());
        assert!(tab.turn_started_at.is_none());
    }

    #[test]
    fn interrupt_clears_pending_permissions() {
        let mut tab = Session::new(&json!({}));
        tab.queue_main_permission(&json!({"request_id": "r1", "tool": "Bash"}));
        tab.interrupt().unwrap();
        assert!(tab.pending_main_perms.is_empty());
    }
}
