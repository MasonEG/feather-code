//! Which connections, models and efforts an agent of a team may run on, and picking one for a spawn.

use crate::agents::{AgentDef, ANY_CONNECTION};
use crate::backends::api;
use crate::connections;
use crate::team_plan::WorkerSlot;
use serde_json::{json, Value};
use std::collections::HashSet;

pub const BACKENDS: &[(&str, &str)] = &[
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("acp", "ACP"),
];

pub const STANDARD_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Models listed per connection for an agent that asks what it may start. An aggregator offers hundreds.
const MAX_LISTED_MODELS: usize = 25;

/// Where an agent's connection, model and effort come from. "Spawner" is the agent that starts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentSource {
    /// Any model of the spawner's own connection.
    #[default]
    SameConnection,
    /// Any model of the slot's connection.
    Connection,
    /// The slot's connection, model and effort.
    Fixed,
    /// Any connection and model that is set up.
    AnyConnection,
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

/// Every connection that an agent definition can name: the built-in ones and the configured API endpoints.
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

/// What an agent definition with these fields runs on, for the person who edits it.
pub fn summary(def: &AgentDef, cfg: &Value) -> String {
    let (model, effort) = (def.own_model(), def.effort.trim());
    match def.connection.trim() {
        "" => describe("Same connection", model, effort, ""),
        c if c.eq_ignore_ascii_case(ANY_CONNECTION) => {
            describe("Any connection", model, effort, "")
        }
        c => {
            let label = connection_label(cfg, &connection_id(cfg, c));
            describe(&label, model, effort, "any model")
        }
    }
}

/// The same in a sentence, with what the fields do not say.
pub fn explain(def: &AgentDef, cfg: &Value) -> String {
    let model = !def.own_model().is_empty();
    let connection = def.connection.trim();
    let id = connection_id(cfg, connection);
    let mut text = match connection {
        "" if model => "In a team it runs on the connection of whoever starts it, with this model if that connection has it. They may choose another model.".to_string(),
        "" => "In a team it runs on the connection of whoever starts it, who may choose the model.".into(),
        c if c.eq_ignore_ascii_case(ANY_CONNECTION) => {
            "In a team, whoever starts it may choose any of your connections and any model. Otherwise it runs on theirs.".into()
        }
        _ if model => "In a team it always runs on exactly this connection and model.".into(),
        _ => format!(
            "In a team it always runs on {}. Whoever starts it may choose the model.",
            connection_label(cfg, &id)
        ),
    };
    let limited = !def.tools.is_empty() || !def.disallowed_tools.is_empty();
    if limited && matches!(id.as_str(), "codex" | "acp" | "antigravity") {
        text.push_str(&format!(
            " {} does not apply the tool lists.",
            connection_label(cfg, &id)
        ));
    }
    text
}

/// What the slot runs on, for the agent that may start it. Names connections by the ids that `spawn_subagent` takes.
pub fn summary_for_agent(slot: &WorkerSlot) -> String {
    match slot.source {
        AgentSource::SameConnection => {
            "your own connection, `model` and `effort` are yours to choose".into()
        }
        AgentSource::Connection => format!(
            "connection {}, `model` and `effort` are yours to choose",
            slot.backend
        ),
        AgentSource::AnyConnection => {
            "any `connection`, `model` and `effort` from list_subagent_profiles; default is your own".into()
        }
        AgentSource::Fixed => describe(&slot.backend, &slot.model, &slot.effort, "default model"),
    }
}

/// Turns what an agent or an agent definition says into a connection id. Both also use the name that the person sees.
pub fn connection_id(cfg: &Value, asked: &str) -> String {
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

fn check_model(cfg: &Value, backend: &str, model: &str, also: &str) -> Result<(), String> {
    if model.is_empty() || also == model || offers_model(cfg, backend, model) {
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

fn check_effort(backend: &str, model: &str, effort: &str, also: &str) -> Result<(), String> {
    if effort.is_empty() || also == effort || offers_effort(backend, model, effort) {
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

/// The connection, model and effort a slot runs on, given what the spawner asked for. Never goes outside what the slot
/// allows.
pub fn pick(
    slot: &WorkerSlot,
    spawner: Spawner,
    asked: &Request,
    cfg: &Value,
    unready: Unready,
) -> Result<Pick, String> {
    let id = slot.id.as_str();
    let asked_connection = if asked.connection.is_empty() {
        String::new()
    } else {
        connection_id(cfg, &asked.connection)
    };
    let (model, effort) = (asked.model.as_str(), asked.effort.as_str());
    let differs = |asked: &str, own: &str| !asked.is_empty() && asked != own;
    let backend = match slot.source {
        // An agent with one choice takes no other, but naming that one is no mistake.
        AgentSource::Fixed => {
            if differs(&asked_connection, &slot.backend)
                || differs(model, &slot.model)
                || differs(effort, &slot.effort)
            {
                return Err(format!(
                    "'{id}' always runs as {}. Leave out connection, model and effort",
                    summary_for_agent(slot)
                ));
            }
            slot.backend.as_str()
        }
        AgentSource::SameConnection | AgentSource::Connection => {
            let own = if slot.source == AgentSource::Connection {
                slot.backend.as_str()
            } else {
                spawner.backend
            };
            if differs(&asked_connection, own) {
                return Err(format!(
                    "'{id}' runs on the connection '{own}' only, not on '{asked_connection}'"
                ));
            }
            own
        }
        AgentSource::AnyConnection if asked_connection.is_empty() => spawner.backend,
        AgentSource::AnyConnection => asked_connection.as_str(),
    };
    let known = available_backends_for_cfg(cfg);
    if backend != spawner.backend && !known.iter().any(|(id, _)| id == backend) {
        let ids: Vec<_> = known.into_iter().map(|(id, _)| id).collect();
        return Err(format!(
            "Unknown connection '{backend}'. There are: {}",
            ids.join(", ")
        ));
    }
    if let Some(why) = unready(backend) {
        return Err(format!("Connection '{backend}' cannot be used: {why}"));
    }
    if slot.source == AgentSource::Fixed {
        return Ok(Pick {
            backend: backend.into(),
            model: slot.model.clone(),
            effort: slot.effort.clone(),
        });
    }
    let (own_model, own_effort) = if backend == spawner.backend {
        (spawner.model, spawner.effort)
    } else {
        ("", "")
    };
    check_model(cfg, backend, model, own_model)?;
    check_effort(backend, model, effort, own_effort)?;
    Ok(Pick {
        backend: backend.into(),
        model: model.into(),
        effort: effort.into(),
    })
}

fn listed_choice(
    cfg: &Value,
    backend: &str,
    search: &str,
    spawner: Spawner,
    unready: Unready,
) -> Value {
    let mut out = json!({
        "connection": backend,
        "name": connection_label(cfg, backend),
        "usd_cap_enforced": crate::orchestrator::reports_cost_for(backend, cfg),
    });
    if let Some(why) = unready(backend) {
        out["unavailable"] = json!(why);
        return out;
    }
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
    out["efforts"] = json!(efforts(backend, ""));
    out
}

/// The connections and models a slot can be started with, for `list_subagent_profiles`. Empty if there is no choice.
pub fn choices(
    slot: &WorkerSlot,
    spawner: Spawner,
    cfg: &Value,
    search: &str,
    unready: Unready,
) -> Vec<Value> {
    let list: Vec<String> = match slot.source {
        AgentSource::Fixed => Vec::new(),
        AgentSource::Connection => vec![slot.backend.clone()],
        AgentSource::SameConnection => vec![spawner.backend.to_string()],
        AgentSource::AnyConnection => {
            // The spawner's own first: it is the default.
            let others = available_backends_for_cfg(cfg)
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| id != spawner.backend && unready(id).is_none());
            std::iter::once(spawner.backend.to_string())
                .chain(others)
                .collect()
        }
    };
    list.iter()
        .map(|b| listed_choice(cfg, b, search, spawner, unready))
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

    fn got(slot: &WorkerSlot, asked: Request) -> Result<(String, String, String), String> {
        pick(slot, LEAD, &asked, &cfg(), &|_| None).map(|p| (p.backend, p.model, p.effort))
    }

    fn is(p: Result<(String, String, String), String>, want: (&str, &str, &str)) {
        let p = p.unwrap();
        assert_eq!((p.0.as_str(), p.1.as_str(), p.2.as_str()), want);
    }

    #[test]
    fn one_connection_takes_any_of_its_models_but_no_other_connection() {
        let s = slot(AgentSource::SameConnection);
        is(got(&s, ask("", "", "")), ("claude", "", ""));
        is(
            got(&s, ask("Claude", "haiku", "low")),
            ("claude", "haiku", "low"),
        );
        assert!(got(&s, ask("codex", "", "")).unwrap_err().contains("only"));
        let e = got(&s, ask("", "gpt-9", "")).unwrap_err();
        assert!(e.contains("opus") && e.contains("gpt-9"), "{e}");
        assert!(got(&s, ask("", "", "bogus")).is_err());

        let mut s = slot(AgentSource::Connection);
        s.backend = "antigravity".into();
        is(got(&s, ask("", "", "")), ("antigravity", "", ""));
        is(
            got(&s, ask("", "ag-flash", "low")),
            ("antigravity", "ag-flash", "low"),
        );
        assert!(got(&s, ask("claude", "", "")).is_err());
        assert!(got(&s, ask("", "opus", "")).is_err());
        let list = choices(&s, LEAD, &cfg(), "", &|_| None);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["models"], json!(["ag-pro", "ag-flash"]));
    }

    #[test]
    fn a_fixed_agent_refuses_another_and_needs_its_connection() {
        let mut s = slot(AgentSource::Fixed);
        s.backend = "codex".into();
        s.model = "gpt-x".into();
        is(got(&s, ask("codex", "gpt-x", "")), ("codex", "gpt-x", ""));
        assert!(got(&s, ask("claude", "", "")).is_err());
        assert!(got(&s, ask("", "", "high")).is_err());
        assert!(choices(&s, LEAD, &cfg(), "", &|_| None).is_empty());
        let missing = |b: &str| (b == "codex").then(|| "not found".to_string());
        let e = pick(&s, LEAD, &ask("", "", ""), &cfg(), &missing).unwrap_err();
        assert!(e.contains("not found"));
        s.backend = "api-gone".into();
        assert!(got(&s, ask("", "", "")).unwrap_err().contains("Unknown"));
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
