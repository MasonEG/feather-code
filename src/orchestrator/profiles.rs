//! Worker slots: profile listing, lookup, usage counts and the summary given to agents.

use super::*;
use crate::agent_catalog::{self, AgentSource, Pick, Request, Spawner};

pub(super) const LEAF: &str =
    "This worker is configured as a leaf worker and cannot spawn subagents.";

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

/// The model and effort a worker runs with: what was picked for it, then its agent definition's, then the
/// connection's or the spawner's.
pub(super) fn worker_agent(
    slot: &WorkerSlot,
    pick: &Pick,
    parent: &ParentContext,
    agent: Option<&AgentDef>,
) -> (String, String) {
    let backend = pick.backend.as_str();
    let same_agent = slot.source == AgentSource::SameAgent;
    let same_connection = backend == spawner(parent).backend;
    let api_default = || {
        if crate::backends::api::is_api_backend(backend) {
            crate::backends::api::default_model_for_api(backend, &parent.cfg)
        } else {
            String::new()
        }
    };
    let def_model = agent
        .map(|a| a.model.trim())
        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("inherit") && !same_agent)
        .unwrap_or_default();
    // An agent definition written for another vendor must not break a role whose connection is up to the spawner.
    let def_model = if matches!(slot.source, AgentSource::Fixed)
        || agent_catalog::surely_offers_model(&parent.cfg, backend, def_model)
    {
        def_model
    } else {
        ""
    };

    let model = if !pick.model.is_empty() {
        pick.model.clone()
    } else if same_connection
        && matches!(
            slot.source,
            AgentSource::SameConnection | AgentSource::AnyConnection
        )
    {
        // The endpoint's default must not replace the model that the spawner runs.
        if !def_model.is_empty() {
            def_model.to_string()
        } else if parent.model.trim().is_empty() {
            api_default()
        } else {
            parent.model.clone()
        }
    } else {
        let default = api_default();
        if !default.is_empty() {
            default
        } else if !def_model.is_empty() {
            def_model.to_string()
        } else if same_connection {
            parent.model.clone()
        } else {
            String::new()
        }
    };

    let def_effort = agent.map(|a| a.effort.trim()).unwrap_or_default();
    let effort = if same_agent {
        parent.effort.clone()
    } else if !pick.effort.is_empty() {
        pick.effort.clone()
    } else if !def_effort.is_empty() {
        def_effort.to_string()
    } else if same_connection
        && (model == parent.model || agent_catalog::offers_effort(backend, &model, &parent.effort))
    {
        parent.effort.clone()
    } else {
        // Another connection may not know the spawner's level.
        String::new()
    };
    (model, effort)
}

pub(super) fn spawner(ctx: &ParentContext) -> Spawner<'_> {
    let backend = ctx.backend.trim();
    Spawner {
        backend: if backend.is_empty() {
            "claude"
        } else {
            backend
        },
        model: ctx.model.trim(),
        effort: ctx.effort.trim(),
    }
}

/// Whether a role may only run where tool limits are enforced. The lists of an agent definition count when the
/// spawner has a say in the connection: it must not shed them by choosing one that ignores them.
pub(super) fn needs_tool_limits(
    slot: &WorkerSlot,
    agent: Option<&AgentDef>,
    caller: &(Vec<String>, Vec<String>),
) -> bool {
    let set = |allow: &[String], deny: &[String]| !allow.is_empty() || !deny.is_empty();
    set(&slot.tools, &slot.disallowed_tools)
        || set(&caller.0, &caller.1)
        || (matches!(
            slot.source,
            AgentSource::Catalog | AgentSource::AnyConnection
        ) && agent.is_some_and(|a| set(&a.tools, &a.disallowed_tools)))
}

/// Why a role cannot run on a connection: its program or key is missing, or it cannot enforce the tool limits.
pub(super) fn unready(backend: &str, limited: bool, parent: &ParentContext) -> Option<String> {
    if limited && !enforces_tool_limits(backend) {
        return Some("it cannot enforce this role's tool limits".into());
    }
    // The spawner evidently runs. In tests, which programs this computer has must not matter.
    if cfg!(test) || backend == spawner(parent).backend {
        return None;
    }
    crate::connections::quick_warning(backend, &parent.cfg)
}

pub(super) fn enforces_tool_limits(backend: &str) -> bool {
    backend == "claude" || crate::backends::api::is_api_backend(backend)
}

/// The roles that the main chat (`None`) or an agent in the given role may start, one per line.
pub(super) fn format_slot_summary(schema: &MultiAgentSchema, spawner: Option<&str>) -> String {
    schema
        .spawnable(spawner)
        .into_iter()
        .map(|w| {
            let role = if w.label.is_empty() {
                w.id.as_str()
            } else {
                w.label.as_str()
            };
            format!(
                "- {} ({}, runs on: {}, limit={}): {}",
                w.id,
                role,
                agent_catalog::summary_for_agent(w),
                w.effective_session_limit(schema.session_limit.max(1)),
                w.purpose
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn resolve_slot<'a>(
    schema: &'a MultiAgentSchema,
    spawner: Option<&str>,
    slot_id: &str,
) -> Result<&'a WorkerSlot, String> {
    if schema.workers.is_empty() {
        return Err("Active schema has no worker slots".to_string());
    }
    let requested = slot_id.trim();
    let allowed = schema.spawnable(spawner);
    if allowed.is_empty() && spawner.is_some() {
        return Err(LEAF.into());
    }
    let ids = || {
        let ids: Vec<&str> = allowed.iter().map(|w| w.id.as_str()).collect();
        if ids.is_empty() {
            "none".to_string()
        } else {
            ids.join(", ")
        }
    };
    if !requested.is_empty() {
        if let Some(w) = allowed.iter().find(|w| w.id == requested) {
            return Ok(w);
        }
        return Err(if schema.workers.iter().any(|w| w.id == requested) {
            format!(
                "You may not start worker slot '{requested}'. You may start: {}",
                ids()
            )
        } else {
            format!(
                "Unknown worker slot '{requested}'. You may start: {}",
                ids()
            )
        });
    }
    match allowed.as_slice() {
        [] => Err("This schema lets you start no worker slots".to_string()),
        [only] => Ok(only),
        many => many
            .iter()
            .find(|w| w.id == "worker")
            .copied()
            .ok_or_else(|| {
                format!(
                    "Multiple worker slots configured; specify slot_id. You may start: {}",
                    ids()
                )
            }),
    }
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
    pub(super) fn list_subagent_profiles(
        &self,
        caller: &Caller,
        params: &Value,
    ) -> Result<Value, String> {
        let search = params["search"].as_str().unwrap_or_default().trim();
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        let parent = st.caller_context(caller)?.into_owned();
        let caller_limits = st.caller_limits(caller);
        let caller_slot = st.caller_slot(caller).map(str::to_string);
        let schema = st.schema.clone();
        let schema_slug = st.schema_slug.clone();
        let session = st.parent_ctx.clone();
        let mut active: HashMap<String, usize> = HashMap::new();
        for r in &st.subagents {
            if r.active_counted && r.status == "running" {
                *active.entry(r.slot_id.clone()).or_default() += 1;
            }
        }
        // What follows looks for programs and reads files, which the UI must not wait for.
        drop(st);
        let roles = schema.spawnable(caller_slot.as_deref());
        let registry = roles
            .iter()
            .any(|w| w.agent_def.is_some())
            .then(|| PluginRegistry::discover(&session.cwd, &session.cfg));
        let active_count: usize = active.values().sum();
        let session_limit = schema.session_limit.max(1);
        let max_depth = schema.max_depth.max(1);
        let profiles: Vec<Value> = roles
            .into_iter()
            .map(|w| {
                let slot_active = active.get(&w.id).copied().unwrap_or(0);
                let def = w
                    .agent_def
                    .as_deref()
                    .zip(registry.as_ref())
                    .and_then(|(name, reg)| reg.find_agent(&session.cwd, name.trim()));
                let limited = needs_tool_limits(w, def.as_ref(), &caller_limits);
                let unready = |b: &str| unready(b, limited, &parent);
                let me = spawner(&parent);
                let default =
                    agent_catalog::pick(w, me, &Request::default(), &parent.cfg, &unready);
                let (pick, problem) = match default {
                    Ok(p) => (p, None),
                    Err(e) => (Pick::default(), Some(e)),
                };
                let (model, effort) = if problem.is_some() {
                    Default::default()
                } else {
                    worker_agent(w, &pick, &parent, def.as_ref())
                };
                let eff_perm = w
                    .permission_mode
                    .as_opt_str()
                    .or_else(|| schema.permission_mode.as_opt_str())
                    .unwrap_or("inherit");
                let mut profile = json!({
                    "id": w.id,
                    "label": w.label,
                    "source": w.source,
                    "backend": pick.backend,
                    "model": model,
                    "effort": effort,
                    "purpose": w.purpose,
                    "session_limit": w.effective_session_limit(session_limit),
                    "concurrent_limit": w.concurrent_limit,
                    "active_count": slot_active,
                    "permission_mode": eff_perm,
                    "worktree_isolation": wants_worktree(w, def.as_ref(), &parent.cwd),
                    "agent_def": w.agent_def,
                    "tools": w.tools,
                    "disallowed_tools": w.disallowed_tools,
                    "check_command": w.check_command,
                    "usd_cap_enforced": reports_cost_for(&pick.backend, &parent.cfg),
                    "can_spawn": schema
                        .spawnable(Some(&w.id))
                        .iter()
                        .map(|c| c.id.as_str())
                        .collect::<Vec<_>>(),
                });
                let choices = agent_catalog::choices(w, me, &parent.cfg, search, &unready);
                if !choices.is_empty() {
                    profile["choices"] = json!(choices);
                }
                if let Some(e) = problem {
                    profile["default_unavailable"] = json!(e);
                }
                profile
            })
            .collect();

        Ok(json!({
            "schema_slug": schema_slug,
            "schema_name": schema.name,
            "max_depth": max_depth,
            "concurrent_cap_enabled": schema.concurrent_cap_enabled,
            "concurrent_cap": schema.concurrent_cap,
            "global_active": self.global_active.load(Ordering::Acquire),
            "session_limit": session_limit,
            "active_count": active_count,
            "profiles": profiles,
        }))
    }
}

#[test]
fn worker_defaults_respect_source_connection_and_agent_definition() {
    let parent = ParentContext {
        backend: "api-local".into(),
        model: "live-model".into(),
        effort: "max".into(),
        cfg: json!({"api_endpoints": [
            {"id":"api-local","name":"Local","base_url":"http://localhost/v1","model":"local-default"},
            {"id":"api-other","name":"Other","base_url":"http://localhost/v1","model":"other-default"}
        ]}),
        ..Default::default()
    };
    let agent = AgentDef {
        model: "sonnet".into(),
        ..Default::default()
    };
    let run = |source: AgentSource, backend: &str, model: &str, agent: Option<&AgentDef>| {
        let slot = WorkerSlot {
            source,
            ..Default::default()
        };
        let pick = Pick {
            backend: backend.into(),
            model: model.into(),
            effort: String::new(),
        };
        worker_agent(&slot, &pick, &parent, agent)
    };
    let is = |got: (String, String), want: (&str, &str)| {
        assert_eq!((got.0.as_str(), got.1.as_str()), want);
    };
    use AgentSource::*;
    is(run(Fixed, "api-other", "", None), ("other-default", ""));
    is(
        run(Fixed, "api-local", "", Some(&agent)),
        ("local-default", "max"),
    );
    is(run(Fixed, "claude", "", Some(&agent)), ("sonnet", ""));
    is(
        run(Fixed, "api-other", "explicit", Some(&agent)),
        ("explicit", ""),
    );
    is(
        run(SameAgent, "api-local", "live-model", Some(&agent)),
        ("live-model", "max"),
    );
    // The connection has no "sonnet", so the definition's model is passed over.
    is(
        run(SameConnection, "api-local", "", Some(&agent)),
        ("live-model", "max"),
    );
    is(
        run(AnyConnection, "api-other", "", None),
        ("other-default", ""),
    );
}
