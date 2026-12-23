//! Worker slots: profile listing, lookup, usage counts and the summary given to agents.

use super::*;

/// Whether a backend reports what a turn cost in USD. For the others a USD budget cap cannot be enforced.
pub fn reports_cost(backend: &str) -> bool {
    backend == "claude" || backend == "openrouter" || backend.contains("openrouter")
}

/// Config-aware version of `reports_cost` (checks endpoint URL for OpenRouter).
pub fn reports_cost_for(backend: &str, cfg: &Value) -> bool {
    reports_cost(backend)
        || (crate::backends::api::is_api_backend(backend)
            && crate::backends::api::looks_like_openrouter(
                &crate::backends::api::resolve_base_url(backend, cfg),
            ))
}

pub(super) fn format_slot_summary(schema: &MultiAgentSchema) -> String {
    schema
        .workers
        .iter()
        .map(|w| {
            let role = if w.label.is_empty() {
                w.id.as_str()
            } else {
                w.label.as_str()
            };
            let backend = if w.inherit_parent || w.backend.trim().is_empty() {
                "inherit"
            } else {
                w.backend.trim()
            };
            format!(
                "- {} ({}, backend={}, limit={}): {}",
                w.id,
                role,
                backend,
                w.effective_session_limit(schema.session_limit.max(1)),
                w.purpose
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn resolve_slot<'a>(
    schema: &'a MultiAgentSchema,
    slot_id: &str,
) -> Result<&'a WorkerSlot, String> {
    let requested = slot_id.trim();
    if !requested.is_empty() {
        return schema
            .workers
            .iter()
            .find(|w| w.id == requested)
            .ok_or_else(|| format!("Unknown worker slot '{requested}'"));
    }
    if schema.workers.is_empty() {
        return Err("Active schema has no worker slots".to_string());
    }
    if schema.workers.len() == 1 {
        return Ok(&schema.workers[0]);
    }
    if let Some(w) = schema.workers.iter().find(|w| w.id == "worker") {
        return Ok(w);
    }
    Err("Multiple worker slots configured; specify slot_id".to_string())
}

impl Orchestrator {
    pub fn active_slot_counts(&self) -> Vec<SlotUsageSnapshot> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        let session_limit = st.schema.session_limit.max(1);
        st.schema
            .workers
            .iter()
            .map(|w| {
                let active = st
                    .subagents
                    .iter()
                    .filter(|r| r.active_counted && r.status == "running" && r.slot_id == w.id)
                    .count();
                SlotUsageSnapshot {
                    slot_id: w.id.clone(),
                    label: if w.label.is_empty() {
                        w.id.clone()
                    } else {
                        w.label.clone()
                    },
                    active,
                    limit: w.effective_session_limit(session_limit),
                    concurrent_limit: w.concurrent_limit,
                    worktree_isolation: w.worktree_isolation,
                }
            })
            .collect()
    }
}

impl OrchestratorInner {
    pub(super) fn list_subagent_profiles(&self) -> Result<Value, String> {
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let active_count = st
            .subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running")
            .count();
        let session_limit = st.schema.session_limit.max(1);
        let max_depth = st.schema.max_depth.max(1);
        let profiles: Vec<Value> = st
            .schema
            .workers
            .iter()
            .map(|w| {
                let slot_active = st
                    .subagents
                    .iter()
                    .filter(|r| r.active_counted && r.status == "running" && r.slot_id == w.id)
                    .count();
                let eff_backend = if w.inherit_parent || w.backend.trim().is_empty() {
                    st.parent_ctx.backend.clone()
                } else {
                    w.backend.trim().to_string()
                };
                let eff_perm = w
                    .permission_mode
                    .as_opt_str()
                    .or_else(|| st.schema.permission_mode.as_opt_str())
                    .unwrap_or("inherit");
                json!({
                    "id": w.id,
                    "label": w.label,
                    "inherit_parent": w.inherit_parent,
                    "backend": eff_backend,
                    "model": if w.inherit_parent { st.parent_ctx.model.as_str() } else { w.model.as_str() },
                    "effort": if w.inherit_parent { st.parent_ctx.effort.as_str() } else { w.effort.as_str() },
                    "purpose": w.purpose,
                    "session_limit": w.effective_session_limit(session_limit),
                    "concurrent_limit": w.concurrent_limit,
                    "active_count": slot_active,
                    "permission_mode": eff_perm,
                    "worktree_isolation": w.worktree_isolation,
                    "agent_def": w.agent_def,
                    "usd_cap_enforced": reports_cost_for(&eff_backend, &st.parent_ctx.cfg),
                })
            })
            .collect();

        Ok(json!({
            "schema_slug": st.schema_slug,
            "schema_name": st.schema.name,
            "max_depth": max_depth,
            "concurrent_cap_enabled": st.schema.concurrent_cap_enabled,
            "concurrent_cap": st.schema.concurrent_cap,
            "global_active": self.global_active.load(Ordering::Acquire),
            "session_limit": session_limit,
            "active_count": active_count,
            "profiles": profiles,
        }))
    }
}
