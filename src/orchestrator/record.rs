//! Per-child record keeping: snapshots, live lines, and which children a caller may control.

use super::*;

impl SubagentRecord {
    pub(super) fn stop_hook_payload(&self) -> StopHookPayload {
        StopHookPayload {
            subagent_id: self.id.clone(),
            slot_id: self.slot_id.clone(),
            hook_target: self.hook_target.clone(),
            label: self.label.clone(),
            backend: self.backend.clone(),
            model: self.model.clone(),
            cwd: self.cwd.clone(),
            parent_cwd: self.parent_cwd.clone(),
            trusted_project: self.trusted_project,
            cfg: self.cfg.clone(),
            status: self.status.clone(),
            duration_ms: self.effective_duration_ms(),
        }
    }

    pub(super) fn snapshot(&self, st: &OrchState) -> SubagentSnapshot {
        SubagentSnapshot {
            id: self.id.clone(),
            slot_id: self.slot_id.clone(),
            label: self.label.clone(),
            parent_id: self.parent_id.clone(),
            depth: self.depth,
            backend: self.backend.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            permission_mode: self.permission_mode.clone(),
            cwd: self.cwd.clone(),
            worktree_path: self.worktree_path.clone(),
            repo_root: self.repo_root.clone(),
            base_oid: self.base_oid.clone(),
            status: self.status.clone(),
            activity: st.activity(self).to_string(),
            resumable: self.resumable(),
            tool_count: self.tool_count,
            duration_ms: self.effective_duration_ms(),
            output: self.output.clone(),
            live_lines: self.live_lines.texts(),
            files_touched: self.files_touched.clone(),
            error: self.error.clone(),
            cost_usd: self.cost_usd(),
            check: self.check.clone(),
            unread: self.inbox.len(),
        }
    }

    fn cost_usd(&self) -> Option<f64> {
        (self.cost_seen > 0.0).then_some(self.cost_seen)
    }

    fn effective_duration_ms(&self) -> u64 {
        if self.duration_ms > 0 {
            self.duration_ms
        } else if let Some(fin) = self.finished_at {
            fin.saturating_duration_since(self.started_at).as_millis() as u64
        } else {
            self.started_at.elapsed().as_millis() as u64
        }
    }

    pub(super) fn push_live_line(&mut self, line: String) {
        if line.is_empty() {
            return;
        }
        self.live_lines.push(line);
    }

    pub(super) fn add_touched_file(&mut self, path: &str) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self.files_touched.iter().any(|p| p == trimmed) {
            self.files_touched.push(trimmed.to_string());
        }
    }

    pub(super) fn summary_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "slot_id": self.slot_id,
            "label": self.label,
            "parent_id": self.parent_id,
            "depth": self.depth,
            "backend": self.backend,
            "model": self.model,
            "effort": self.effort,
            "permission_mode": self.permission_mode,
            "cwd": self.cwd,
            "status": self.status,
            "tool_count": self.tool_count,
            "duration_ms": self.effective_duration_ms(),
            "files_touched": self.files_touched,
            "error": self.error,
            "cost_usd": self.cost_usd(),
            "approval_wait_ms": self.approval_wait_ms,
            "resumable": self.resumable(),
        });
        if let Some(by) = &self.stopped_by {
            obj["stopped_by"] = json!(by);
        }
        if let Some(check) = &self.check {
            obj["check"] = json!(check);
        }
        if let Some(wt) = &self.worktree_path {
            obj["worktree_path"] = json!(wt);
        }
        obj
    }

    pub(super) fn wait_result_json(&self) -> Value {
        let mut obj = json!({
            "id": self.id,
            "slot_id": self.slot_id,
            "label": self.label,
            "status": self.status,
            "output": self.output,
            "error": self.error,
            "duration_ms": self.effective_duration_ms(),
            "files_touched": self.files_touched,
        });
        if let Some(by) = &self.stopped_by {
            obj["stopped_by"] = json!(by);
            obj["resumable"] = json!(self.resumable());
        }
        if let Some(wt) = &self.worktree_path {
            obj["worktree_path"] = json!(wt);
        }
        obj
    }
}

impl Caller {
    pub(super) fn key(&self) -> &str {
        self.id.as_deref().unwrap_or("")
    }
}

/// `id` and everything spawned below it, parents before children.
pub(super) fn subtree(subagents: &[SubagentRecord], id: &str) -> Vec<String> {
    let mut out = vec![id.to_string()];
    // A parent is always recorded before its children, so one pass finds every level.
    for r in subagents {
        if r.parent_id.as_ref().is_some_and(|p| out.contains(p)) {
            out.push(r.id.clone());
        }
    }
    out
}

impl OrchState {
    /// The role of the caller, or `None` for the main chat.
    pub(super) fn caller_slot(&self, caller: &Caller) -> Option<&str> {
        let id = caller.id.as_ref()?;
        // An unknown caller gets a role that no schema has, and with it no rights.
        let rec = self.subagents.iter().find(|r| &r.id == id);
        Some(rec.map_or("", |r| r.slot_id.as_str()))
    }

    /// The tools the caller is limited to and those it is denied, which bind its workers too.
    pub(super) fn caller_limits(&self, caller: &Caller) -> (Vec<String>, Vec<String>) {
        self.subagents
            .iter()
            .find(|r| Some(&r.id) == caller.id.as_ref())
            .map(|r| {
                let o = &r.start_opts;
                (o.tools.clone(), o.disallowed_tools.clone())
            })
            .unwrap_or_default()
    }

    /// Profiles and spawns must agree on whose settings a nested worker inherits.
    pub(super) fn caller_context(
        &self,
        caller: &Caller,
    ) -> Result<std::borrow::Cow<'_, ParentContext>, String> {
        let Some(id) = &caller.id else {
            return Ok(std::borrow::Cow::Borrowed(&self.parent_ctx));
        };
        let rec = self
            .subagents
            .iter()
            .find(|r| &r.id == id)
            .ok_or_else(|| format!("Unknown subagent id: {id}"))?;
        if !rec.can_orchestrate {
            return Err(profiles::LEAF.into());
        }
        Ok(std::borrow::Cow::Owned(ParentContext {
            backend: rec.backend.clone(),
            model: rec.model.clone(),
            effort: rec.effort.clone(),
            mode: rec.permission_mode.clone(),
            cwd: rec.cwd.clone(),
            system_prompt: rec.system_prompt.clone(),
            ..self.parent_ctx.clone()
        }))
    }

    /// Subagents the caller may see and control: all of them for the main session, else its own descendants.
    pub(super) fn permitted(&self, caller: &Caller) -> Vec<String> {
        match &caller.id {
            None => self.subagents.iter().map(|r| r.id.clone()).collect(),
            Some(id) => subtree(&self.subagents, id).split_off(1),
        }
    }

    /// Position of a subagent the caller may control. Others look the same as unknown ones.
    pub(super) fn target(&self, caller: &Caller, id: &str) -> Result<usize, String> {
        self.subagents
            .iter()
            .position(|r| r.id == id)
            .filter(|_| caller.id.is_none() || self.permitted(caller).iter().any(|p| p == id))
            .ok_or_else(|| format!("Unknown subagent id: {id}"))
    }
}

impl Orchestrator {
    pub fn subagent_snapshots(&self) -> Vec<SubagentSnapshot> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents.iter().map(|r| r.snapshot(&st)).collect()
    }
}
