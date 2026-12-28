//! The slots of the team: listing them for agents, lookup and usage counts.

use super::*;
use crate::agent_catalog::{self, AgentSource, Pick, Request, Spawner};

pub(super) const LEAF: &str = "Your team does not let you start agents.";
const NO_TEAM: &str =
    "This chat has no team, so no agents can be started here. The user can choose a team in the \
    inspector's Status tab.";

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

/// The model and effort a worker runs with: what was picked for it, then its agent definition's, then the spawner's on
/// the same connection or the default of another.
pub(super) fn worker_agent(
    slot: &WorkerSlot,
    pick: &Pick,
    parent: &ParentContext,
    agent: Option<&AgentDef>,
) -> (String, String) {
    if slot.source == AgentSource::Fixed {
        return (pick.model.clone(), pick.effort.clone());
    }
    let backend = pick.backend.as_str();
    let same_connection = backend == spawner(parent).backend;
    let default_model = || {
        if same_connection && !parent.model.trim().is_empty() {
            parent.model.clone()
        } else if crate::backends::api::is_api_backend(backend) {
            crate::backends::api::default_model_for_api(backend, &parent.cfg)
        } else {
            String::new()
        }
    };
    let def_model = agent.map(AgentDef::own_model).unwrap_or_default();
    let model = if !pick.model.is_empty() {
        pick.model.clone()
    } else if !def_model.is_empty()
        // An agent definition written for another vendor must not break the start.
        && agent_catalog::surely_offers_model(&parent.cfg, backend, def_model)
    {
        def_model.to_string()
    } else {
        default_model()
    };

    let def_effort = agent.map(|a| a.effort.trim()).unwrap_or_default();
    let effort = if !pick.effort.is_empty() {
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

/// Whether a slot may only run where tool limits are enforced. The lists of an agent definition count when the spawner
/// has a say in the connection: it must not shed them by choosing one that ignores them.
pub(super) fn needs_tool_limits(slot: &WorkerSlot, agent: Option<&AgentDef>) -> bool {
    slot.source == AgentSource::AnyConnection
        && agent.is_some_and(|a| !a.tools.is_empty() || !a.disallowed_tools.is_empty())
}

/// Why a slot cannot run on a connection: its program or key is missing, or it cannot enforce the tool limits.
pub(super) fn unready(backend: &str, limited: bool, parent: &ParentContext) -> Option<String> {
    if limited && !enforces_tool_limits(backend) {
        return Some("it cannot enforce this agent's tool limits".into());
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

/// The agents that the main chat (`None`) or the agent in the given slot may start, one per line.
pub(super) fn format_slot_summary(team: &TeamPlan, spawner: Option<&str>) -> String {
    team.spawnable(spawner)
        .into_iter()
        .map(|w| {
            format!(
                "- {} (runs on: {}, limit={}): {}",
                w.id,
                agent_catalog::summary_for_agent(w),
                w.limit,
                w.purpose
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn resolve_slot<'a>(
    team: &'a TeamPlan,
    spawner: Option<&str>,
    slot_id: &str,
) -> Result<&'a WorkerSlot, String> {
    if team.workers.is_empty() {
        return Err(NO_TEAM.into());
    }
    let requested = slot_id.trim();
    let allowed = team.spawnable(spawner);
    if allowed.is_empty() {
        return Err(LEAF.into());
    }
    let ids = || {
        let ids: Vec<&str> = allowed.iter().map(|w| w.id.as_str()).collect();
        ids.join(", ")
    };
    if requested.is_empty() {
        return match allowed.as_slice() {
            [only] => Ok(only),
            _ => Err(format!(
                "There are several agents; specify slot_id. You may start: {}",
                ids()
            )),
        };
    }
    allowed
        .iter()
        .find(|w| w.id == requested)
        .copied()
        .ok_or_else(|| {
            let why = if team.slot(requested).is_some() {
                "You may not start"
            } else {
                "There is no agent"
            };
            format!("{why} '{requested}'. You may start: {}", ids())
        })
}

impl OrchState {
    /// Refuses one more agent in a slot that is full, counting those that are just starting.
    pub(super) fn check_limit(&self, slot: &WorkerSlot) -> Result<(), String> {
        let active = self
            .subagents
            .iter()
            .filter(|r| r.active_counted && r.status == "running" && r.slot_id == slot.id)
            .count()
            + self
                .pending_spawns
                .values()
                .filter(|id| *id == &slot.id)
                .count();
        if active >= slot.limit {
            return Err(format!(
                "The limit for '{}' is reached ({active}/{} running). Wait for one to finish",
                slot.id, slot.limit
            ));
        }
        Ok(())
    }
}

impl Orchestrator {
    pub fn active_slot_counts(&self) -> Vec<SlotUsageSnapshot> {
        let (lock, _) = &*self.inner.state;
        let st = lock.lock().unwrap();
        st.team
            .workers
            .iter()
            .map(|w| SlotUsageSnapshot {
                label: w.label.clone(),
                active: st
                    .subagents
                    .iter()
                    .filter(|r| r.active_counted && r.status == "running" && r.slot_id == w.id)
                    .count(),
                limit: w.limit,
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
        let caller_slot = st.caller_slot(caller).map(str::to_string);
        let team = st.team.clone();
        let team_slug = st.team_slug.clone();
        let session = st.parent_ctx.clone();
        let mut active: HashMap<String, usize> = HashMap::new();
        for r in &st.subagents {
            if r.active_counted && r.status == "running" {
                *active.entry(r.slot_id.clone()).or_default() += 1;
            }
        }
        // What follows looks for programs and reads files, which the UI must not wait for.
        drop(st);
        let slots = team.spawnable(caller_slot.as_deref());
        let registry = slots
            .iter()
            .any(|w| w.agent_def.is_some())
            .then(|| PluginRegistry::discover(&session.cwd, &session.cfg));
        let active_count: usize = active.values().sum();
        let profiles: Vec<Value> = slots
            .into_iter()
            .map(|w| {
                let slot_active = active.get(&w.id).copied().unwrap_or(0);
                let def = w
                    .agent_def
                    .as_deref()
                    .zip(registry.as_ref())
                    .and_then(|(name, reg)| reg.find_agent(&session.cwd, name.trim()));
                let limited = needs_tool_limits(w, def.as_ref());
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
                let mode = def
                    .as_ref()
                    .map(|a| a.permission_mode.trim())
                    .filter(|m| !m.is_empty())
                    .unwrap_or("inherit");
                let mut profile = json!({
                    "id": w.id,
                    "backend": pick.backend,
                    "model": model,
                    "effort": effort,
                    "purpose": w.purpose,
                    "limit": w.limit,
                    "active_count": slot_active,
                    "permission_mode": mode,
                    "worktree_isolation": wants_worktree(def.as_ref(), &parent.cwd),
                    "agent_def": w.agent_def,
                    "check_command": w.check_command,
                    "usd_cap_enforced": reports_cost_for(&pick.backend, &parent.cfg),
                    "can_spawn": w.can_spawn,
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
            "team": team.name,
            "team_slug": team_slug,
            "max_depth": team.max_depth,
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
    is(
        run(Fixed, "api-other", "explicit", Some(&agent)),
        ("explicit", ""),
    );
    is(run(Connection, "claude", "", Some(&agent)), ("sonnet", ""));
    is(run(Connection, "codex", "", Some(&agent)), ("", ""));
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
