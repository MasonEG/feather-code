//! Permission requests that agents no longer wait for.
//!
//! While a permission dialog is open the main loop handles no actions, so the dialog learns this from here.
use super::*;

/// Tab, the session's generation, and the request, or `None` for all of them because the agent exited.
type Entry = (usize, Option<u64>, Option<String>);

pub(super) struct Withdrawn(Mutex<Vec<Entry>>);

pub(super) static WITHDRAWN: Withdrawn = Withdrawn(Mutex::new(Vec::new()));

fn entry(tab: usize, ev: &Value) -> Option<Entry> {
    let request = match ev["kind"].as_str()? {
        "permission_cancelled" => Some(ev["request_id"].as_str()?.to_owned()),
        "state" if ev["state"] == "exited" => None,
        _ => return None,
    };
    Some((tab, ev["generation"].as_u64(), request))
}

impl Withdrawn {
    /// An agent sent this event; it is about to be queued for the main loop.
    pub(super) fn sent(&self, tab: usize, ev: &Value) {
        if let Some(e) = entry(tab, ev) {
            self.0.lock().unwrap().push(e);
        }
    }

    /// The main loop got to this event: later requests are not affected by it.
    pub(super) fn handled(&self, tab: usize, ev: &Value) {
        if let Some(e) = entry(tab, ev) {
            let mut all = self.0.lock().unwrap();
            if let Some(i) = all.iter().position(|a| *a == e) {
                all.remove(i);
            }
        }
    }

    /// Whether the agent stopped waiting for an answer to this `permission` event.
    pub(super) fn contains(&self, tab: usize, permission: &Value) -> bool {
        let id = permission["request_id"].as_str();
        let generation = permission["generation"].as_u64();
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|(t, g, r)| *t == tab && *g == generation && (r.is_none() || r.as_deref() == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_gone_from_its_cancellation_until_that_is_handled() {
        let w = Withdrawn(Mutex::new(vec![]));
        let ask =
            |id: &str, g: u64| json!({"kind": "permission", "request_id": id, "generation": g});
        let cancel = json!({"kind": "permission_cancelled", "request_id": "r1", "generation": 2});
        w.sent(1, &ask("r1", 2));
        assert!(!w.contains(1, &ask("r1", 2)));
        w.sent(1, &cancel);
        assert!(w.contains(1, &ask("r1", 2)));
        // Another request, another run of the agent, another tab.
        assert!(!w.contains(1, &ask("r2", 2)));
        assert!(!w.contains(1, &ask("r1", 3)));
        assert!(!w.contains(2, &ask("r1", 2)));
        w.handled(1, &cancel);
        assert!(!w.contains(1, &ask("r1", 2)));
    }

    #[test]
    fn an_exit_withdraws_every_request_of_that_run() {
        let w = Withdrawn(Mutex::new(vec![]));
        let ask = json!({"kind": "permission", "request_id": "r1", "generation": 2});
        w.sent(
            1,
            &json!({"kind": "state", "state": "idle", "generation": 2}),
        );
        w.sent(
            1,
            &json!({"kind": "state", "state": "exited", "generation": 1}),
        );
        assert!(!w.contains(1, &ask));
        w.sent(
            1,
            &json!({"kind": "state", "state": "exited", "generation": 2}),
        );
        assert!(w.contains(1, &ask));
    }
}
