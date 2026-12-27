//! Which agents (connection, model, effort) a role of a multi-agent schema may run as, and picking one for a spawn.

use crate::backends::api;
use crate::connections;
use crate::orchestrator_schema::WorkerSlot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

pub const BACKENDS: &[(&str, &str)] = &[
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("gemini", "Gemini"),
    ("acp", "ACP"),
];

pub const STANDARD_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Models listed per connection for an agent that asks what it may start. An aggregator offers hundreds.
const MAX_LISTED_MODELS: usize = 25;

/// Where a role's connection, model and effort come from. "Spawner" is the agent that starts the subagent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    /// Any model of the spawner's own connection. The slot's model and effort are only defaults.
    #[default]
    SameConnection,
    /// Exactly the spawner's connection, model and effort.
    SameAgent,
    /// The slot's backend, model and effort.
    Fixed,
    /// The spawner picks from the slot's catalog.
    Catalog,
    /// The spawner picks any connection and model that is set up.
    AnyConnection,
}

/// One line of a role's catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChoice {
    pub backend: String,
    /// Empty means any model of the connection.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Empty means any effort.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
}

/// The agent that asks for a subagent.
#[derive(Clone, Copy, Debug)]
pub struct Spawner<'a> {
    pub backend: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
}

/// What the spawner asked for. Empty parts are left to the role.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub connection: String,
    pub model: String,
    pub effort: String,
}

impl Request {
    pub fn from_params(params: &Value) -> Result<Self, String> {
        let text = |keys: &[&str]| -> Result<String, String> {
            for key in keys {
                match &params[*key] {
                    Value::Null => {}
                    Value::String(s) if s.trim().is_empty() => {}
                    Value::String(s) => return Ok(s.trim().to_string()),
                    _ => return Err(format!("'{key}' must be a string")),
                }
            }
            Ok(String::new())
        };
        Ok(Self {
            connection: text(&["connection", "backend"])?,
            model: text(&["model"])?,
            effort: text(&["effort"])?,
        })
    }
}

/// The outcome of a pick. An empty model or effort is still to be filled in from defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pick {
    pub backend: String,
    pub model: String,
    pub effort: String,
}

/// Why a connection cannot be used for a role at the moment, or `None` if it can.
pub type Unready<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Every connection that can be named in a schema: the built-in ones and the configured API endpoints.
pub fn available_backends_for_cfg(cfg: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = BACKENDS
        .iter()
        .map(|(id, label)| ((*id).to_string(), (*label).to_string()))
        .collect();
    for ep in api::endpoints_from_cfg(cfg) {
        if !out.iter().any(|(id, _)| id == &ep.id) {
            out.push((ep.id, format!("{} (API)", ep.name)));
        }
    }
    out
}

pub fn connection_label(cfg: &Value, backend: &str) -> String {
    match BACKENDS.iter().find(|(id, _)| *id == backend) {
        Some((_, label)) => (*label).to_string(),
        None => api::endpoint_name(cfg, backend),
    }
}

/// Whether `backend` may be written in a schema. The endpoint of an API id need not exist on this computer.
pub fn is_known_backend(backend: &str) -> bool {
    BACKENDS.iter().any(|(id, _)| *id == backend) || api::is_valid_api_backend_id(backend)
}

pub fn available_models_for_backend(cfg: &Value, backend: &str) -> Vec<String> {
    let cached = connections::cached_models(cfg, backend);
    let configured_default: Option<String> = if api::is_api_backend(backend) {
        let m = api::default_model_for_api(backend, cfg);
        (!m.trim().is_empty()).then_some(m)
    } else {
        cfg[format!("{backend}_model")]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let defaults: Vec<String> = match backend {
        "codex" => crate::backends::codex::models(),
        "gemini" => crate::backends::gemini::models(),
        "claude" => ["opus", "sonnet", "haiku", "fable"]
            .into_iter()
            .map(String::from)
            .collect(),
        b if api::is_api_backend(b) => api::default_models_for_cfg(b, cfg),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for m in configured_default.into_iter().chain(cached).chain(defaults) {
        if !m.trim().is_empty() && seen.insert(m.clone()) {
            out.push(m);
        }
    }
    out
}

pub fn available_efforts_for_backend(
    backend: &str,
    model: &str,
    current: &str,
) -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "Default".to_string())];
    let mut seen = HashSet::new();
    seen.insert(String::new());

    let levels: Vec<String> = if backend == "codex" && !model.trim().is_empty() {
        crate::backends::codex::model_efforts()
            .remove(model.trim())
            .unwrap_or_else(|| STANDARD_EFFORTS.iter().map(|s| (*s).to_string()).collect())
    } else {
        STANDARD_EFFORTS.iter().map(|s| (*s).to_string()).collect()
    };

    for lvl in levels {
        if seen.insert(lvl.clone()) {
            out.push((lvl.clone(), lvl));
        }
    }
    let cur = current.trim();
    if !cur.is_empty() && seen.insert(cur.to_string()) {
        out.push((cur.to_string(), cur.to_string()));
    }
    out
}

fn efforts(backend: &str, model: &str) -> Vec<String> {
    if backend == "gemini" {
        return Vec::new(); // It has no such setting.
    }
    available_efforts_for_backend(backend, model, "")
        .into_iter()
        .map(|(v, _)| v)
        .filter(|v| !v.is_empty())
        .collect()
}

/// Whether the connection offers `model`, as far as known: with no list to go by, everything may exist.
pub fn offers_model(cfg: &Value, backend: &str, model: &str) -> bool {
    // The list for Claude has short names; its full ones work as well.
    if backend == "claude" && model.starts_with("claude-") {
        return true;
    }
    let known = available_models_for_backend(cfg, backend);
    known.is_empty() || known.iter().any(|m| m == model)
}

/// Like [`offers_model`], but a connection whose models are not known does not count.
pub fn surely_offers_model(cfg: &Value, backend: &str, model: &str) -> bool {
    offers_model(cfg, backend, model) && !available_models_for_backend(cfg, backend).is_empty()
}

pub fn offers_effort(backend: &str, model: &str, effort: &str) -> bool {
    efforts(backend, model).iter().any(|e| e == effort)
}

/// "Codex · gpt-5.4 · high", with `blank` for a missing model.
fn describe(label: &str, model: &str, effort: &str, blank: &str) -> String {
    let model = if model.is_empty() { blank } else { model };
    [label, model, effort]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What the role runs on, for the person who edits the schema.
pub fn summary(slot: &WorkerSlot, cfg: &Value) -> String {
    let named = |c: &AgentChoice| {
        let label = connection_label(cfg, c.backend.trim());
        describe(&label, c.model.trim(), c.effort.trim(), "any model")
    };
    match slot.source {
        AgentSource::SameConnection => "same connection".into(),
        AgentSource::SameAgent => "same agent as spawner".into(),
        AgentSource::AnyConnection => "any connection".into(),
        AgentSource::Fixed => describe(
            &connection_label(cfg, slot.backend.trim()),
            slot.model.trim(),
            slot.effort.trim(),
            "",
        ),
        AgentSource::Catalog => match slot.catalog.as_slice() {
            [] => "no agents chosen".into(),
            [one] => named(one),
            [first, second] => format!("{} or {}", named(first), named(second)),
            [first, rest @ ..] => format!("{} or {} others", named(first), rest.len()),
        },
    }
}

/// What the role runs on, for the agent that may start it. Names connections by the ids that `spawn_subagent` takes.
pub fn summary_for_agent(slot: &WorkerSlot) -> String {
    match slot.source {
        AgentSource::SameConnection => "your own connection, `model` and `effort` are yours to choose".into(),
        AgentSource::SameAgent => "same connection, model and effort as you".into(),
        AgentSource::AnyConnection => {
            "any `connection`, `model` and `effort` from list_subagent_profiles; default is your own".into()
        }
        AgentSource::Fixed => describe(
            slot.backend.trim(),
            slot.model.trim(),
            slot.effort.trim(),
            "default model",
        ),
        AgentSource::Catalog => {
            let all: Vec<String> = slot
                .catalog
                .iter()
                .map(|c| describe(c.backend.trim(), c.model.trim(), c.effort.trim(), "any model"))
                .collect();
            if all.len() == 1 {
                all[0].clone()
            } else {
                format!("choose one of [{}], default is the first", all.join("; "))
            }
        }
    }
}

/// Turns what the spawner wrote into a connection id. Agents also use the name that the person sees.
fn connection_id(cfg: &Value, asked: &str) -> String {
    let known = available_backends_for_cfg(cfg);
    known
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(asked))
        .or_else(|| {
            known.iter().find(|(id, label)| {
                label.eq_ignore_ascii_case(asked)
                    || connection_label(cfg, id).eq_ignore_ascii_case(asked)
            })
        })
        .map_or_else(|| asked.to_string(), |(id, _)| id.clone())
}

fn check_model(cfg: &Value, backend: &str, model: &str, also: &[&str]) -> Result<(), String> {
    if model.is_empty() || also.contains(&model) || offers_model(cfg, backend, model) {
        return Ok(());
    }
    let known = available_models_for_backend(cfg, backend);
    let more = known.len().saturating_sub(MAX_LISTED_MODELS);
    let mut list = known[..known.len() - more].join(", ");
    if more > 0 {
        list.push_str(&format!(
            " and {more} more (find them with `search` in list_subagent_profiles)"
        ));
    }
    Err(format!(
        "Connection '{backend}' has no model '{model}'. It has: {list}"
    ))
}

fn check_effort(backend: &str, model: &str, effort: &str, also: &[&str]) -> Result<(), String> {
    if effort.is_empty() || also.contains(&effort) || offers_effort(backend, model, effort) {
        return Ok(());
    }
    let known = efforts(backend, model);
    Err(if known.is_empty() {
        format!("Connection '{backend}' has no effort setting")
    } else {
        format!(
            "Effort '{effort}' is not one of {} for connection '{backend}'",
            known.join(", ")
        )
    })
}

/// The agent a role runs as, given what the spawner asked for. Never goes outside what the role allows.
pub fn pick(
    slot: &WorkerSlot,
    spawner: Spawner,
    asked: &Request,
    cfg: &Value,
    unready: Unready,
) -> Result<Pick, String> {
    let role = slot.id.as_str();
    let connection = if asked.connection.is_empty() {
        String::new()
    } else {
        connection_id(cfg, &asked.connection)
    };
    let (model, effort) = (asked.model.as_str(), asked.effort.as_str());
    // A role with one agent takes no other, but naming that one is no mistake.
    let only = |backend: &str, own_model: &str, own_effort: &str| {
        let differs = |asked: &str, own: &str| !asked.is_empty() && asked != own;
        if differs(&connection, backend) || differs(model, own_model) || differs(effort, own_effort)
        {
            return Err(format!(
                "Role '{role}' always runs as {}. Leave out connection, model and effort",
                describe(backend, own_model, own_effort, "its default model")
            ));
        }
        Ok(Pick {
            backend: backend.into(),
            model: own_model.into(),
            effort: own_effort.into(),
        })
    };
    let from_connection = |backend: &str, own_model: &str, own_effort: &str| {
        let same = backend == spawner.backend;
        let (m, e) = if same {
            (spawner.model, spawner.effort)
        } else {
            ("", "")
        };
        check_model(cfg, backend, model, &[own_model, m])?;
        let picked = if model.is_empty() { own_model } else { model };
        check_effort(backend, picked, effort, &[own_effort, e])?;
        Ok(Pick {
            backend: backend.into(),
            model: picked.into(),
            effort: if effort.is_empty() {
                own_effort
            } else {
                effort
            }
            .into(),
        })
    };
    match slot.source {
        AgentSource::SameAgent => only(spawner.backend, spawner.model, spawner.effort),
        AgentSource::Fixed => only(slot.backend.trim(), slot.model.trim(), slot.effort.trim()),
        AgentSource::SameConnection => {
            if !connection.is_empty() && connection != spawner.backend {
                return Err(format!(
                    "Role '{role}' runs on your own connection '{}' only, not on '{connection}'",
                    spawner.backend
                ));
            }
            if let Some(why) = unready(spawner.backend) {
                return Err(format!(
                    "Connection '{}' cannot be used: {why}",
                    spawner.backend
                ));
            }
            from_connection(spawner.backend, slot.model.trim(), slot.effort.trim())
        }
        AgentSource::AnyConnection => {
            let connection = if connection.is_empty() {
                spawner.backend.to_string()
            } else {
                connection.clone()
            };
            let known = available_backends_for_cfg(cfg);
            if connection != spawner.backend && !known.iter().any(|(id, _)| *id == connection) {
                let ids: Vec<_> = known.into_iter().map(|(id, _)| id).collect();
                return Err(format!(
                    "Unknown connection '{connection}'. There are: {}",
                    ids.join(", ")
                ));
            }
            if let Some(why) = unready(&connection) {
                return Err(format!("Connection '{connection}' cannot be used: {why}"));
            }
            from_connection(&connection, "", "")
        }
        AgentSource::Catalog => {
            let fits = |own: &str, asked: &str| asked.is_empty() || own.is_empty() || own == asked;
            let mut fitting: Vec<&AgentChoice> = slot
                .catalog
                .iter()
                .filter(|c| {
                    fits(c.backend.trim(), &connection)
                        && fits(c.model.trim(), model)
                        && fits(c.effort.trim(), effort)
                })
                .collect();
            if fitting.is_empty() {
                return Err(format!(
                    "Role '{role}' does not offer that agent; it runs as: {}",
                    summary_for_agent(slot)
                ));
            }
            // A model named without its connection belongs to one that is known to have it.
            if connection.is_empty() && !model.is_empty() {
                fitting.sort_by_key(|c| {
                    c.model.trim() != model && !surely_offers_model(cfg, c.backend.trim(), model)
                });
            }
            let mut problem = String::new();
            for c in fitting {
                let backend = c.backend.trim();
                let tried = match unready(backend) {
                    Some(why) => Err(format!("Connection '{backend}' cannot be used: {why}")),
                    None => from_connection(backend, c.model.trim(), c.effort.trim()),
                };
                match tried {
                    Ok(p) => return Ok(p),
                    Err(e) if problem.is_empty() => problem = e,
                    Err(_) => {}
                }
            }
            Err(problem)
        }
    }
}

fn listed_choice(
    cfg: &Value,
    c: &AgentChoice,
    search: &str,
    spawner: Spawner,
    unready: Unready,
) -> Value {
    let (backend, model, effort) = (c.backend.trim(), c.model.trim(), c.effort.trim());
    let mut out = json!({
        "connection": backend,
        "name": connection_label(cfg, backend),
        "usd_cap_enforced": crate::orchestrator::reports_cost_for(backend, cfg),
    });
    if let Some(why) = unready(backend) {
        out["unavailable"] = json!(why);
        return out;
    }
    if model.is_empty() {
        let search = search.to_lowercase();
        let mut known = available_models_for_backend(cfg, backend);
        if backend == spawner.backend
            && !spawner.model.is_empty()
            && !known.iter().any(|m| m == spawner.model)
        {
            known.insert(0, spawner.model.to_string());
        }
        known.retain(|m| m.to_lowercase().contains(&search));
        out["models_total"] = json!(known.len());
        known.truncate(MAX_LISTED_MODELS);
        out["models"] = json!(known);
    } else {
        out["model"] = json!(model);
    }
    if effort.is_empty() {
        out["efforts"] = json!(efforts(backend, model));
    } else {
        out["effort"] = json!(effort);
    }
    out
}

/// The agents a role can be started as, for `list_subagent_profiles`. Empty for a role that leaves no choice.
pub fn choices(
    slot: &WorkerSlot,
    spawner: Spawner,
    cfg: &Value,
    search: &str,
    unready: Unready,
) -> Vec<Value> {
    let whole = |backend: &str| AgentChoice {
        backend: backend.to_string(),
        ..Default::default()
    };
    let list: Vec<AgentChoice> = match slot.source {
        AgentSource::SameAgent | AgentSource::Fixed => return Vec::new(),
        AgentSource::SameConnection => vec![whole(spawner.backend)],
        AgentSource::Catalog => slot.catalog.clone(),
        AgentSource::AnyConnection => {
            // The spawner's own first: it is the default.
            let others = available_backends_for_cfg(cfg)
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| id != spawner.backend && unready(id).is_none());
            std::iter::once(spawner.backend.to_string())
                .chain(others)
                .map(|id| whole(&id))
                .collect()
        }
    };
    list.iter()
        .map(|c| listed_choice(cfg, c, search, spawner, unready))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: Spawner = Spawner {
        backend: "claude",
        model: "claude-opus-5",
        effort: "max",
    };

    fn cfg() -> Value {
        json!({
            "cached_models": {"antigravity": ["ag-pro", "ag-flash"], "api-local": ["m1"]},
            "api_endpoints": [
                {"id": "api-local", "name": "My Local", "base_url": "http://localhost/v1", "model": "m1"}
            ]
        })
    }

    fn slot(source: AgentSource) -> WorkerSlot {
        WorkerSlot {
            source,
            ..Default::default()
        }
    }

    fn ask(connection: &str, model: &str, effort: &str) -> Request {
        Request {
            connection: connection.into(),
            model: model.into(),
            effort: effort.into(),
        }
    }

    fn choice(backend: &str, model: &str, effort: &str) -> AgentChoice {
        AgentChoice {
            backend: backend.into(),
            model: model.into(),
            effort: effort.into(),
        }
    }

    fn got(slot: &WorkerSlot, asked: Request) -> Result<(String, String, String), String> {
        pick(slot, LEAD, &asked, &cfg(), &|_| None).map(|p| (p.backend, p.model, p.effort))
    }

    fn is(p: Result<(String, String, String), String>, want: (&str, &str, &str)) {
        let p = p.unwrap();
        assert_eq!((p.0.as_str(), p.1.as_str(), p.2.as_str()), want);
    }

    #[test]
    fn same_connection_takes_any_model_but_no_other_connection() {
        let mut s = slot(AgentSource::SameConnection);
        is(got(&s, ask("", "", "")), ("claude", "", ""));
        is(
            got(&s, ask("Claude", "haiku", "low")),
            ("claude", "haiku", "low"),
        );
        assert!(got(&s, ask("codex", "", ""))
            .unwrap_err()
            .contains("own connection"));
        let e = got(&s, ask("", "gpt-9", "")).unwrap_err();
        assert!(e.contains("opus") && e.contains("gpt-9"), "{e}");
        assert!(got(&s, ask("", "", "bogus")).is_err());

        s.model = "sonnet".into();
        is(got(&s, ask("", "", "")), ("claude", "sonnet", ""));
        is(got(&s, ask("", "opus", "")), ("claude", "opus", ""));
    }

    #[test]
    fn roles_with_one_agent_refuse_another() {
        let mut s = slot(AgentSource::SameAgent);
        is(got(&s, ask("", "", "")), ("claude", "claude-opus-5", "max"));
        assert!(got(&s, ask("", "haiku", "")).is_err());

        s = slot(AgentSource::Fixed);
        s.backend = "codex".into();
        s.model = "gpt-x".into();
        is(got(&s, ask("codex", "gpt-x", "")), ("codex", "gpt-x", ""));
        assert!(got(&s, ask("claude", "", "")).is_err());
        assert!(got(&s, ask("", "", "high")).is_err());
    }

    #[test]
    fn a_catalog_offers_its_entries_and_nothing_else() {
        let mut s = slot(AgentSource::Catalog);
        s.catalog = vec![
            choice("codex", "gpt-x", "high"),
            choice("antigravity", "", ""),
        ];
        is(got(&s, ask("", "", "")), ("codex", "gpt-x", "high"));
        is(got(&s, ask("Antigravity", "", "")), ("antigravity", "", ""));
        is(
            got(&s, ask("", "ag-flash", "low")),
            ("antigravity", "ag-flash", "low"),
        );
        assert!(got(&s, ask("claude", "", "")).is_err());
        assert!(got(&s, ask("codex", "gpt-y", "")).is_err());
        assert!(got(&s, ask("codex", "", "low")).is_err());
        assert!(got(&s, ask("antigravity", "opus", "")).is_err());

        // An entry whose program is missing is passed over, unless it was asked for.
        let no_codex = |b: &str| (b == "codex").then(|| "not found".to_string());
        let p = pick(&s, LEAD, &Request::default(), &cfg(), &no_codex).unwrap();
        assert_eq!(p.backend, "antigravity");
        let e = pick(&s, LEAD, &ask("codex", "", ""), &cfg(), &no_codex).unwrap_err();
        assert!(e.contains("not found"));
    }

    #[test]
    fn a_model_without_its_connection_goes_to_one_that_has_it() {
        let mut s = slot(AgentSource::Catalog);
        // No list of ACP models is known, so anything might be there.
        s.catalog = vec![choice("acp", "", ""), choice("claude", "", "")];
        is(got(&s, ask("", "opus", "")), ("claude", "opus", ""));
        is(got(&s, ask("", "", "")), ("acp", "", ""));
    }

    #[test]
    fn the_own_connection_must_be_usable_too() {
        let bad = |b: &str| (b == "claude").then(|| "no limits".to_string());
        for source in [AgentSource::SameConnection, AgentSource::AnyConnection] {
            let s = slot(source);
            assert!(pick(&s, LEAD, &ask("", "", ""), &cfg(), &bad).is_err());
            let own = &choices(&s, LEAD, &cfg(), "", &bad)[0];
            assert_eq!(own["unavailable"], "no limits");
        }
    }

    #[test]
    fn any_connection_covers_configured_ones() {
        let s = slot(AgentSource::AnyConnection);
        is(got(&s, ask("", "", "")), ("claude", "", ""));
        is(got(&s, ask("my local", "", "")), ("api-local", "", ""));
        assert!(got(&s, ask("api-other", "", "")).is_err());

        let no_acp = |b: &str| (b == "acp").then(|| "not set up".to_string());
        let all = choices(&s, LEAD, &cfg(), "", &no_acp);
        assert_eq!(all[0]["connection"], "claude");
        // The spawner's own model is offered even if no list has it.
        assert_eq!(all[0]["models"][0], "claude-opus-5");
        assert!(all.iter().any(|c| c["connection"] == "api-local"));
        assert!(!all.iter().any(|c| c["connection"] == "acp"));
        let found = choices(&s, LEAD, &cfg(), "FLASH", &no_acp);
        let ag = found.iter().find(|c| c["connection"] == "antigravity");
        assert_eq!(ag.unwrap()["models"], json!(["ag-flash"]));
    }

    #[test]
    fn requests_accept_the_alias_and_refuse_other_types() {
        let r = Request::from_params(&json!({"backend": " codex ", "model": null})).unwrap();
        assert_eq!(r, ask("codex", "", ""));
        assert!(Request::from_params(&json!({"model": 3})).is_err());
    }
}
