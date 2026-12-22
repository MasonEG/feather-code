//! Interrupting, stopping and dropping a tab's agents.
use super::*;

impl Session {
    /// Stops all subagents and returns the worktrees that had to be kept.
    pub fn shutdown_orchestrator(&mut self) -> Vec<crate::worktrees::Record> {
        let Some(orch) = self.orchestrator.take() else {
            return Vec::new();
        };
        orch.shutdown();
        orch.cleanup_worktrees()
    }

    pub fn interrupt(&mut self) -> Result<(), String> {
        self.unqueue();
        if let Some(b) = &self.live {
            b.interrupt()?;
        }
        // The interrupted turn no longer waits for an answer.
        self.pending_main_perms.clear();
        Ok(())
    }

    /// Whether agents of this chat work, or have not exited yet after a stop.
    pub fn busy(&self) -> bool {
        self.running
            || self
                .orchestrator
                .as_ref()
                .is_some_and(|o| o.subagent_snapshots().iter().any(|s| s.status == "running"))
            || !crate::sys::wait_stopped(&self.stopping_pids(), &[], Duration::ZERO).0
    }

    /// Agents stopped lately. A stop kills them within two seconds, and later their ids may belong to others.
    fn stopping_pids(&self) -> Vec<u32> {
        self.stopping
            .iter()
            .filter(|(_, t)| t.elapsed() < Duration::from_secs(10))
            .map(|(p, _)| *p)
            .collect()
    }

    /// Stops the chat and its subagents and waits until they are gone, so that none writes files any more. Returns how
    /// many processes they started run on by themselves.
    pub fn stop_and_wait(&mut self) -> Result<usize, String> {
        let mut pids = self
            .live
            .as_ref()
            .map(|b| b.stop_groups())
            .unwrap_or_default();
        if let Some(orch) = &self.orchestrator {
            pids.extend(orch.live_pids());
        }
        let below = crate::sys::descendants(&pids);
        self.stop();
        if let Some(orch) = &self.orchestrator {
            orch.stop_all();
        }
        self.stopping
            .extend(pids.into_iter().map(|p| (p, Instant::now())));
        match crate::sys::wait_stopped(&self.stopping_pids(), &below, Duration::from_secs(4)) {
            (true, left) => Ok(left),
            _ => Err(
                "The agent has not exited yet, so no files were changed. Try again in a moment."
                    .into(),
            ),
        }
    }

    pub fn stop(&mut self) {
        self.flush_archive_deltas();
        self.generation += 1;
        self.acp_effort = Value::Null;
        self.claude_efforts = Value::Null;
        self.running = false;
        self.turn_started_at = None;
        self.turns_sent = 0;
        self.preamble_due = false;
        self.compact_command = None;
        self.bg_tasks.clear();
        self.pending_main_perms.clear();
        for trace in self.native_subagents.values_mut() {
            if trace.status == "running" {
                trace.status = "stopped".to_string();
            }
        }
        self.unqueue();
        if let Some(b) = self.live.take() {
            if let Some(reg) = self.plugin_registry.take() {
                crate::plugin_bridge::fire_session_end(
                    &reg,
                    &self.backend,
                    &self.cwd,
                    self.trusted_project,
                );
            }
            self.stopping
                .retain(|(_, t)| t.elapsed() < Duration::from_secs(10));
            self.stopping
                .extend(b.stop_groups().into_iter().map(|p| (p, Instant::now())));
            b.stop();
        } else {
            self.plugin_registry = None;
        }
        crate::mcp::remove_generated(&std::mem::take(&mut self.mcp_file));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(b) = self.live.take() {
            b.stop();
        }
        crate::mcp::remove_generated(&self.mcp_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests_support::*;

    #[test]
    fn session_end_hooks_run_when_the_agent_exits_by_itself() {
        let tmp = temp_session_dir("session-end");
        let marker = tmp.join("ended");
        let cfg = json!({});
        let mut tab = Session::new(&cfg);
        tab.cwd = tmp.to_string_lossy().into_owned();
        tab.live = Some(MockBackend::new(false));
        let hook = crate::plugins::HookEntry {
            event: "SessionEnd".into(),
            matcher: "*".into(),
            plugin_root: tmp.clone(),
            hooks: vec![crate::plugins::HookCommand {
                kind: "command".into(),
                command: format!("touch '{}'", marker.display()),
                timeout_secs: 5,
            }],
            ..Default::default()
        };
        tab.plugin_registry = Some(crate::plugins::PluginRegistry {
            plugins: vec![crate::plugins::Plugin {
                enabled: true,
                hooks: vec![hook],
                ..Default::default()
            }],
            ..Default::default()
        });
        tab.trusted_project = true;
        tab.event(
            &json!({"kind": "state", "state": "exited"}),
            &cfg,
            Arc::new(|_| {}),
        );
        let end = Instant::now() + Duration::from_secs(5);
        while !marker.exists() {
            assert!(Instant::now() < end, "SessionEnd hook did not run");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_stop_waits_for_servers_of_earlier_turns() {
        use std::os::unix::process::CommandExt;
        struct Idle(u32);
        impl Backend for Idle {
            fn send(&self, _: &str, _: &[Attachment]) -> Result<(), String> {
                Ok(())
            }
            fn respond(&self, _: &str, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn interrupt(&self) -> Result<(), String> {
                Ok(())
            }
            fn stop(&self) {}
            fn pids(&self) -> Vec<u32> {
                Vec::new()
            }
            fn stop_groups(&self) -> Vec<u32> {
                vec![self.0]
            }
        }
        let mut server = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut tab = Session::new(&json!({}));
        tab.live = Some(Arc::new(Idle(server.id())));
        tab.stop();
        let busy = tab.busy();
        server.kill().unwrap();
        server.wait().unwrap();
        assert!(busy, "the server still runs");
        assert!(!tab.busy());
    }
}
