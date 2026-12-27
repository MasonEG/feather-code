//! Glue between subagents and `crate::worktrees`: creation, rollback, discard and cleanup.

use super::*;
use crate::git_ops::git_cmd;
use crate::platform::RealPath;

/// RAII guard cleaning up a newly created `git worktree` if spawn fails before commit.
pub(super) struct WorktreeGuard {
    pub(super) base: PathBuf,
    pub(super) record: Option<worktrees::Record>,
}

impl WorktreeGuard {
    pub(super) fn disarm(&mut self) {
        self.record = None;
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        if let Some(kept) = self
            .record
            .take()
            .and_then(|rec| worktrees::release(&self.base, rec, false))
        {
            eprintln!("warning: kept worktree {}: {}", kept.path, kept.reason);
        }
    }
}

/// Whether a role gets its own worktree when the spawn does not say. A slot that asks for one must get it. An agent
/// definition is written for any folder, so its wish counts only where there is a repository.
pub(super) fn wants_worktree(slot: &WorkerSlot, agent: Option<&AgentDef>, cwd: &str) -> bool {
    slot.worktree_isolation
        || agent.is_some_and(|a| a.isolation.eq_ignore_ascii_case("worktree"))
            && Path::new(cwd)
                .ancestors()
                .any(|dir| dir.join(".git").exists())
}

pub(super) fn create_git_worktree(
    parent_cwd: &str,
    worktree_base: &Path,
    tab_id: usize,
    subagent_id: &str,
) -> Result<(String, String, Option<String>), String> {
    let top_out = git_cmd(Path::new(parent_cwd))
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("Failed to run git rev-parse: {e}"))?;
    if !top_out.status.success() {
        let stderr = String::from_utf8_lossy(&top_out.stderr).trim().to_string();
        return Err(format!(
            "Worktree isolation requires a git repository ({}): {}",
            parent_cwd,
            if stderr.is_empty() {
                "not a git repository".to_string()
            } else {
                stderr
            }
        ));
    }
    let repo_root = String::from_utf8_lossy(&top_out.stdout).trim().to_string();
    if repo_root.is_empty() {
        return Err(format!(
            "Could not determine git repository root for {parent_cwd}"
        ));
    }

    let base_oid = git_cmd(Path::new(&repo_root))
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let wt_dir = worktrees::claim_dir(
        worktree_base,
        &format!("t{tab_id}-p{}-{subagent_id}", std::process::id()),
    )?;

    // Not `git_cmd`: the checkout hooks would inherit its literal-pathspec setting.
    let add_out = crate::platform::command("git")
        .args(["-C", &repo_root, "worktree", "add", "--detach"])
        .arg(&wt_dir)
        .arg("HEAD")
        .output()
        .map_err(|e| format!("Failed to run git worktree add: {e}"))?;
    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr).trim().to_string();
        let _ = std::fs::remove_dir(&wt_dir);
        return Err(format!("git worktree add failed: {stderr}"));
    }

    let wt_str = wt_dir
        .real_path()
        .unwrap_or(wt_dir)
        .to_string_lossy()
        .into_owned();
    Ok((repo_root, wt_str, base_oid))
}

impl Orchestrator {
    #[cfg(test)]
    /// Returns `(subagent_id, repo_root, worktree_path)` for all active/retained worktrees.
    pub fn worktree_paths(&self) -> Vec<(String, String, String)> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter_map(|r| Some((r.id.clone(), r.repo_root.clone()?, r.worktree_path.clone()?)))
            .collect()
    }

    /// Returns detailed [`WorktreeRecord`] entries for all active/retained worktrees.
    pub fn worktree_records(&self) -> Vec<WorktreeRecord> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .filter_map(|r| {
                Some(WorktreeRecord {
                    subagent_id: r.id.clone(),
                    label: r.label.clone(),
                    repo_root: r.repo_root.clone()?,
                    worktree_path: r.worktree_path.clone()?,
                    base_oid: r.base_oid.clone(),
                })
            })
            .collect()
    }

    /// Stop the subagent (if running), remove its git worktree checkout, clear worktree
    /// metadata on its record, and emit an updated `orch_subagent` snapshot.
    pub fn discard_worktree(&self, subagent_id: &str) -> Result<(), String> {
        let (should_stop, record) = {
            let (lock, _) = &*self.inner.state;
            let st = lock.lock().unwrap();
            let rec = st
                .subagents
                .iter()
                .find(|r| r.id == subagent_id)
                .ok_or_else(|| format!("Unknown subagent id: {subagent_id}"))?;
            let record = rec
                .worktree
                .clone()
                .ok_or_else(|| format!("Subagent '{subagent_id}' has no worktree"))?;
            (rec.status == "running" || rec.live.is_some(), record)
        };

        if should_stop {
            let _ = self.stop_subagent(subagent_id);
        }
        // An agent that is still exiting could write the folder back.
        worktrees::wait_for_exit(
            &self.inner.exiting_pids(subagent_id),
            Instant::now() + EXIT_WAIT,
        );
        worktrees::discard(&self.inner.worktree_base, &record)?;

        let snap = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            let idx = st.target(&Caller::default(), subagent_id)?;
            let rec = &mut st.subagents[idx];
            rec.repo_root = None;
            rec.worktree_path = None;
            rec.base_oid = None;
            rec.worktree = None;
            st.subagents[idx].snapshot(&st)
        };

        (self.inner.parent_emit)(json!({
            "kind": "orch_subagent",
            "subagent": snap,
        }));
        Ok(())
    }

    /// Removes the worktrees that are provably clean. The others stay on disk, are recorded so they can be found
    /// later, and are returned.
    pub fn cleanup_worktrees(&self) -> Vec<worktrees::Record> {
        let items: Vec<(worktrees::Record, Vec<u32>, bool)> = {
            let (lock, _) = &*self.inner.state;
            let mut st = lock.lock().unwrap();
            st.subagents
                .iter_mut()
                .filter_map(|r| {
                    r.repo_root = None;
                    r.worktree_path = None;
                    r.base_oid = None;
                    Some((r.worktree.take()?, r.last_pids.clone(), r.live.is_some()))
                })
                .collect()
        };
        let deadline = Instant::now() + EXIT_WAIT;
        let mut kept: Vec<worktrees::Record> = items
            .into_iter()
            .rev() // nested worktrees before the ones they were made from
            .filter_map(|(rec, pids, live)| {
                let busy = live || !worktrees::wait_for_exit(&pids, deadline);
                worktrees::release(&self.inner.worktree_base, rec, busy)
            })
            .collect();
        kept.reverse();
        kept
    }
}

impl OrchestratorInner {
    pub(super) fn exiting_pids(&self, id: &str) -> Vec<u32> {
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        st.subagents
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.last_pids.iter().copied().chain(r.check_pid).collect())
            .unwrap_or_default()
    }
}
