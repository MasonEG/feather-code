//! Teams of agents as Markdown files: `teams/<name>.md` in the settings folder, in `.feather-code` of a project, or in
//! a plugin. The frontmatter lists the agent definitions and who starts whom, the text below it tells the agents that
//! start others how to work together. [`load`] turns one into the [`TeamPlan`] that a session runs with.
//!
//! ```text
//! ---
//! name: Ship a feature
//! agents:
//!   - planner -> implementer, reviewer
//!   - implementer x3
//! budget: $5
//! ---
//! Plan first.
//! ```

use crate::agent_catalog::{self, AgentSource};
use crate::agent_files::{set_field, set_lines, set_prompt, yaml_scalar};
use crate::agents::{self, AgentDef, ANY_CONNECTION, DEFAULT_CHECK_RETRIES};
use crate::plugins::PluginRegistry;
use crate::team_plan::{TeamPlan, WorkerSlot};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The choice of no team, which is what a chat starts with.
pub const NONE: &str = "none";
pub const NONE_LABEL: &str = "None";
/// How the main chat is called in a file. No agent of a team can have this name.
pub const MAIN: &str = "main";
/// How many of one agent can run at once, and how many different ones a team can have.
pub const MAX_COUNT: usize = 100;
const MAX_INSTRUCTIONS: usize = 64 << 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Chat {
    #[default]
    Off,
    /// One for the agents that the same agent started.
    Siblings,
    /// One for everybody, the main chat included.
    All,
}

impl Chat {
    fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "off" | "none" | "no" | "false" => Ok(Self::Off),
            "all" | "on" | "yes" | "true" => Ok(Self::All),
            "siblings" => Ok(Self::Siblings),
            other => Err(format!(
                "the chat is '{other}', but can only be all, siblings or off"
            )),
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::Siblings => "siblings",
            Self::All => "all",
        }
    }
}

/// An agent definition in a team.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    /// Name of the agent definition, `plugin:name` for one of a plugin.
    pub name: String,
    /// How many may run at once.
    pub count: usize,
    /// Names of the members it may start.
    pub starts: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Team {
    pub name: String,
    pub description: String,
    /// Names of the members that the main chat may start.
    pub main: Vec<String>,
    pub members: Vec<Member>,
    pub budget: Option<f64>,
    pub chat: Chat,
    pub instructions: String,
}

/// A line of the team drawn as a tree. The main chat is not in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    /// Who starts it, `None` for the main chat.
    pub parent: Option<String>,
    pub depth: usize,
    /// It has its own agents, which are shown at its first line.
    pub above: bool,
}

impl Team {
    pub fn parse(text: &str, slug: &str) -> Result<Self, String> {
        let (fields, body) = agents::parse_frontmatter(text);
        let field = |key: &str| fields.get(key).map(|v| v.trim()).unwrap_or_default();
        let name = match field("name") {
            "" => slug,
            name => name,
        };
        let mut main = None;
        let mut members: Vec<Member> = Vec::new();
        for item in agent_items(text)? {
            let m = parse_item(&item)?;
            if m.name == MAIN {
                if main.replace(m.starts).is_some() {
                    return Err("main is listed twice".into());
                }
            } else if members.iter().any(|o| same_id(&o.name, &m.name)) {
                return Err(format!("the agent '{}' is listed twice", m.name));
            } else {
                members.push(m);
            }
        }
        // Whoever is only named as started is a member too.
        let named: Vec<String> = main
            .iter()
            .flatten()
            .chain(members.iter().flat_map(|m| &m.starts))
            .cloned()
            .collect();
        for name in named {
            if name == MAIN {
                return Err("no agent can start the main chat".into());
            }
            if !members.iter().any(|m| m.name == name) {
                if members.iter().any(|m| same_id(&m.name, &name)) {
                    return Err(format!("the agent '{name}' is written in two ways"));
                }
                members.push(Member::new(&name));
            }
        }
        let mut team = Self {
            name: name.into(),
            description: field("description").into(),
            main: Vec::new(),
            members,
            budget: parse_budget(field("budget"))?,
            chat: Chat::parse(field("chat"))?,
            instructions: body.trim_end().into(),
        };
        team.main = main.unwrap_or_else(|| team.not_started());
        team.check()?;
        Ok(team)
    }

    /// Why this cannot be used as a team.
    pub fn check(&self) -> Result<(), String> {
        if self.members.is_empty() {
            return Err("it lists no agents".into());
        }
        if self.members.len() > MAX_COUNT {
            return Err(format!("it has more than {MAX_COUNT} agents"));
        }
        if self.instructions.len() > MAX_INSTRUCTIONS {
            return Err("its instructions are longer than 64 KB".into());
        }
        let reached = self.reached();
        let lost: Vec<&str> = self
            .members
            .iter()
            .map(|m| m.name.as_str())
            .filter(|n| !reached.contains(n))
            .collect();
        if !lost.is_empty() {
            return Err(format!(
                "nobody starts {}. Add a line like: main -> {}",
                lost.join(", "),
                lost[0]
            ));
        }
        Ok(())
    }

    pub fn member(&self, name: &str) -> Option<&Member> {
        self.members.iter().find(|m| m.name == name)
    }

    /// The members that no other one starts: without a line of its own, the main chat starts these.
    fn not_started(&self) -> Vec<String> {
        let started = |name: &str| {
            self.members
                .iter()
                .any(|m| m.name != name && m.starts.iter().any(|s| s == name))
        };
        self.members
            .iter()
            .map(|m| m.name.clone())
            .filter(|n| !started(n))
            .collect()
    }

    fn reached(&self) -> BTreeSet<&str> {
        let mut seen = BTreeSet::new();
        let mut next: Vec<&str> = self.main.iter().map(String::as_str).collect();
        while let Some(name) = next.pop() {
            if seen.insert(name) {
                if let Some(m) = self.member(name) {
                    next.extend(m.starts.iter().map(String::as_str));
                }
            }
        }
        seen
    }

    pub fn tree(&self) -> Vec<Row> {
        fn walk(
            team: &Team,
            parent: Option<&str>,
            starts: &[String],
            depth: usize,
            shown: &mut BTreeSet<String>,
            out: &mut Vec<Row>,
        ) {
            for name in starts {
                let below = team.member(name).map_or(&[][..], |m| &m.starts);
                let first = shown.insert(name.clone());
                out.push(Row {
                    name: name.clone(),
                    parent: parent.map(String::from),
                    depth,
                    above: !first && !below.is_empty(),
                });
                if first {
                    walk(team, Some(name), below, depth + 1, shown, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(self, None, &self.main, 1, &mut BTreeSet::new(), &mut out);
        out
    }

    /// Lets `parent`, or the main chat, start the agent called `name`, which joins the team if it is new.
    pub fn add(&mut self, parent: Option<&str>, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.contains([',', '\n']) || name.contains("->") || name.contains('→') || name == MAIN
        {
            return Err(format!(
                "An agent called '{name}' cannot be in a team. Rename it first."
            ));
        }
        if parse_item(name).is_ok_and(|m| m.name != name) {
            return Err(format!(
                "The name '{name}' reads like a number of agents. Rename it first."
            ));
        }
        if let Some(other) = self
            .members
            .iter()
            .find(|m| m.name != name && same_id(&m.name, name))
        {
            return Err(format!(
                "'{name}' and '{}' are too much alike for one team.",
                other.name
            ));
        }
        let starts = match parent {
            None => &mut self.main,
            Some(p) => match self.members.iter_mut().find(|m| m.name == p) {
                Some(m) => &mut m.starts,
                None => return Err(format!("'{p}' is not in the team.")),
            },
        };
        if !starts.iter().any(|s| s == name) {
            starts.push(name.into());
        }
        if self.member(name).is_none() {
            self.members.push(Member::new(name));
        }
        Ok(())
    }

    /// `parent` no longer starts `name`. Members that nobody starts any more leave the team.
    pub fn remove(&mut self, parent: Option<&str>, name: &str) {
        let starts = match parent {
            None => Some(&mut self.main),
            Some(p) => self
                .members
                .iter_mut()
                .find(|m| m.name == p)
                .map(|m| &mut m.starts),
        };
        if let Some(starts) = starts {
            starts.retain(|s| s != name);
        }
        let reached: BTreeSet<String> = self.reached().into_iter().map(String::from).collect();
        self.members.retain(|m| reached.contains(&m.name));
    }

    /// Follows an agent definition that got another name.
    pub fn rename(&mut self, old: &str, new: &str) {
        let lists = self.members.iter_mut().map(|m| {
            if m.name == old {
                m.name = new.into();
            }
            &mut m.starts
        });
        for name in lists.chain([&mut self.main]).flatten() {
            if name == old {
                *name = new.into();
            }
        }
    }

    /// `text` with this team. What did not change stays exactly as it was, and so do fields this app does not know.
    pub fn write_into(&self, text: &str) -> String {
        let old = Self::parse(text, "").unwrap_or_default();
        let mut out = text.to_string();
        let dollars = |b: Option<f64>| b.map(|b| format!("${b}")).unwrap_or_default();
        let (budget, old_budget) = (dollars(self.budget), dollars(old.budget));
        for (key, new, old) in [
            ("name", self.name.as_str(), old.name.as_str()),
            ("description", &self.description, &old.description),
        ] {
            if new.trim() != old {
                out = set_field(&out, &[key], new.trim());
            }
        }
        if (&self.members, &self.main) != (&old.members, &old.main) {
            let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let lines: String = self
                .items()
                .iter()
                .map(|item| format!("{nl}  - {}", yaml_scalar(item)))
                .collect();
            out = set_lines(&out, &["agents"], &lines);
        }
        for (key, new, old) in [
            ("budget", budget.as_str(), old_budget.as_str()),
            ("chat", self.chat.word(), old.chat.word()),
        ] {
            if new != old {
                out = set_field(&out, &[key], new);
            }
        }
        if self.instructions.trim_end() != old.instructions {
            out = set_prompt(&out, &self.instructions);
        }
        out
    }

    /// The `agents` as written in a file.
    fn items(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.main != self.not_started() {
            out.push(format!("{MAIN} -> {}", self.main.join(", ")));
        }
        for m in &self.members {
            let mut item = m.name.clone();
            if m.count != 1 {
                item.push_str(&format!(" x{}", m.count));
            }
            if !m.starts.is_empty() {
                item.push_str(&format!(" -> {}", m.starts.join(", ")));
            }
            out.push(item);
        }
        out
    }

    /// The agents in one line, for a question or a list.
    pub fn summary(&self) -> String {
        self.items().join("; ")
    }

    /// What a session runs with. `agents` are all that can be used here, and those of `plugin` come first.
    pub fn plan(&self, agents: &[AgentDef], plugin: Option<&str>, cfg: &Value) -> TeamPlan {
        let ids = |names: &[String]| names.iter().map(|n| slot_id(n)).collect();
        let mut plan = TeamPlan {
            name: self.name.clone(),
            instructions: self.instructions.clone(),
            main_can_spawn: ids(&self.main),
            workers: self
                .members
                .iter()
                .map(|m| {
                    let slot = WorkerSlot {
                        id: slot_id(&m.name),
                        label: m.name.clone(),
                        limit: m.count,
                        can_spawn: ids(&m.starts),
                        // Starting it fails with the name, if there is no such agent.
                        agent_def: Some(m.name.clone()),
                        ..Default::default()
                    };
                    match agents::find(agents, &m.name, plugin) {
                        Some(def) => describe(slot, def, cfg),
                        None => WorkerSlot {
                            purpose: "Not available: its agent definition was not found.".into(),
                            ..slot
                        },
                    }
                })
                .collect(),
            siblings_chat: self.chat == Chat::Siblings,
            global_chat: self.chat == Chat::All,
            max_cost_usd: self.budget,
            max_depth: 0,
        };
        plan.max_depth = plan.deepest();
        plan
    }
}

impl Member {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            count: 1,
            starts: Vec::new(),
        }
    }
}

/// Fills in what the agent definition says.
fn describe(slot: WorkerSlot, def: &AgentDef, cfg: &Value) -> WorkerSlot {
    let connection = def.connection.trim();
    let model = def.own_model();
    let (source, backend) = match connection {
        "" => (AgentSource::SameConnection, String::new()),
        c if c.eq_ignore_ascii_case(ANY_CONNECTION) => (AgentSource::AnyConnection, String::new()),
        c => (
            if model.is_empty() {
                AgentSource::Connection
            } else {
                AgentSource::Fixed
            },
            agent_catalog::connection_id(cfg, c),
        ),
    };
    let fixed = source == AgentSource::Fixed;
    WorkerSlot {
        source,
        backend,
        model: if fixed { model.into() } else { String::new() },
        effort: if fixed {
            def.effort.trim().into()
        } else {
            String::new()
        },
        purpose: def.description.trim().into(),
        agent_def: Some(def.key().into()),
        check_command: def.check.clone(),
        check_retries: def.check_retries.unwrap_or(DEFAULT_CHECK_RETRIES),
        ..slot
    }
}

/// Agents pass this to `spawn_subagent`, so it has no spaces.
fn slot_id(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join("-")
}

fn same_id(a: &str, b: &str) -> bool {
    slot_id(a) == slot_id(b)
}

fn parse_budget(text: &str) -> Result<Option<f64>, String> {
    let number = text.trim_start_matches('$').trim();
    if number.is_empty() {
        return Ok(None);
    }
    match number.parse::<f64>() {
        Ok(v) if v.is_finite() && v > 0.0 => Ok(Some(v)),
        _ => Err(format!(
            "the budget '{text}' is not an amount in dollars above 0"
        )),
    }
}

/// The entries of `agents:`. Not from `parse_frontmatter`, which joins them with commas.
fn agent_items(text: &str) -> Result<Vec<String>, String> {
    let Some((range, _)) = agents::frontmatter_span(text) else {
        return Ok(Vec::new());
    };
    let clean = |s: &str| {
        let s = if s.starts_with(['"', '\'']) {
            s
        } else {
            s.split(" #").next().unwrap_or_default()
        };
        agents::unquote_yaml_scalar(s.trim())
    };
    let mut lines = text[range]
        .lines()
        .skip_while(|l| l.split(':').next().map(str::trim_end) != Some("agents"));
    let Some((_, inline)) = lines.next().and_then(|l| l.split_once(':')) else {
        return Ok(Vec::new());
    };
    let inline = clean(inline);
    if !inline.is_empty() {
        if inline.contains("->") || inline.contains('→') {
            return Err("write each of the agents on its own line, starting with a dash".into());
        }
        return Ok(agents::parse_list(&inline));
    }
    let mut out = Vec::new();
    for line in lines {
        let item = line.trim();
        if item.is_empty() || item.starts_with('#') {
            continue;
        }
        match item.strip_prefix('-') {
            Some(item) => out.push(clean(item.trim())),
            None if line.starts_with([' ', '\t']) => {
                return Err(format!("cannot read this line under agents: {item}"));
            }
            None => break,
        }
    }
    Ok(out)
}

/// `NAME [x3] [-> NAME, NAME]`
fn parse_item(item: &str) -> Result<Member, String> {
    let (left, right) = item
        .split_once("->")
        .or_else(|| item.split_once('→'))
        .unwrap_or((item, ""));
    let left = left.trim();
    let mut member = Member::new(left);
    if let Some((name, last)) = left.rsplit_once(char::is_whitespace) {
        let digits = last.trim_start_matches(['x', 'X', '×']);
        if digits.len() < last.len() && digits.chars().all(|c| c.is_ascii_digit()) {
            member.name = name.trim_end().into();
            member.count = digits
                .parse()
                .ok()
                .filter(|n| (1..=MAX_COUNT).contains(n))
                .ok_or_else(|| format!("'{item}': the number must be from 1 to {MAX_COUNT}"))?;
        }
    }
    if member.name.is_empty() {
        return Err(format!("'{item}' names no agent"));
    }
    for name in right.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if !member.starts.iter().any(|s| s == name) {
            member.starts.push(name.into());
        }
    }
    Ok(member)
}

/// Where a team file lives.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    User,
    Project,
    Plugin(String),
}

impl Place {
    pub fn label(&self) -> String {
        match self {
            Self::User => "User".into(),
            Self::Project => "Project".into(),
            Self::Plugin(id) => format!("Plugin {id}"),
        }
    }

    fn plugin(&self) -> Option<&str> {
        match self {
            Self::Plugin(id) => Some(id),
            _ => None,
        }
    }

    /// Where its files are. None for plugins, and for a project where there is none.
    pub fn dir(&self, cwd: &str, config_dir: &Path) -> Option<PathBuf> {
        match self {
            Self::User => Some(config_dir.join("teams")),
            Self::Project => project_root(cwd).map(|p| p.join(".feather-code/teams")),
            Self::Plugin(_) => None,
        }
    }
}

fn project_root(cwd: &str) -> Option<PathBuf> {
    crate::trust::project_dirs(cwd).into_iter().next()
}

#[derive(Clone, Debug)]
pub struct TeamFile {
    /// Name of the file, by which a chat remembers its team.
    pub slug: String,
    pub place: Place,
    pub path: PathBuf,
    pub text: String,
    /// Or what is wrong with it.
    pub team: Result<Team, String>,
}

impl TeamFile {
    pub fn new(place: Place, path: PathBuf, text: String) -> Self {
        let slug = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let team = if slug.eq_ignore_ascii_case(NONE) {
            Err("the name 'none' stands for no team. Rename the file".into())
        } else {
            Team::parse(&text, &slug)
        };
        Self {
            slug,
            place,
            path,
            text,
            team,
        }
    }

    pub fn name(&self) -> &str {
        self.team.as_ref().map_or(&self.slug, |t| &t.name)
    }
}

/// Every `.md` file in `dir`, which must not lead out of `root`. Those that cannot be read come with the reason.
pub fn files_in(place: &Place, dir: &Path, root: &Path) -> Vec<TeamFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| match crate::trust::read_inside(root, &path) {
            Ok(text) => TeamFile::new(place.clone(), path, text),
            Err(e) => TeamFile {
                team: Err(e),
                ..TeamFile::new(place.clone(), path, String::new())
            },
        })
        .collect()
}

/// The project's teams, trusted or not.
pub fn project_teams(cwd: &str) -> Vec<TeamFile> {
    match project_root(cwd) {
        Some(root) => files_in(&Place::Project, &root.join(".feather-code/teams"), &root),
        None => Vec::new(),
    }
}

fn user_teams(config_dir: &Path) -> Vec<TeamFile> {
    // A link may lead anywhere: the user made it.
    files_in(&Place::User, &config_dir.join("teams"), Path::new("/"))
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    InUse,
    /// Another place has a team of the same file name, and counts more.
    Overridden(String),
    /// In a project that the user has not trusted.
    Untrusted,
}

/// All teams for the editor: the project's, the user's and the plugins'. Never start a session from this list.
pub fn list(reg: &PluginRegistry, cwd: &str, config_dir: &Path) -> Vec<(TeamFile, Status)> {
    let mut out: Vec<(TeamFile, Status)> = Vec::new();
    let project = project_teams(cwd);
    let all = project
        .into_iter()
        .chain(user_teams(config_dir))
        .chain(reg.teams().into_iter().cloned());
    for f in all {
        let status = if f.place == Place::Project && !reg.project_trusted {
            Status::Untrusted
        } else {
            out.iter()
                .find(|(o, s)| *s == Status::InUse && o.slug == f.slug && o.team.is_ok())
                .map_or(Status::InUse, |(o, _)| Status::Overridden(o.place.label()))
        };
        out.push((f, status));
    }
    out
}

/// The teams that a chat in `cwd` can use, by name. Of those with the same file name the project's counts, then the
/// user's, then a plugin's.
pub fn discover(reg: &PluginRegistry, cwd: &str, config_dir: &Path) -> Vec<TeamFile> {
    let project = if reg.project_trusted {
        crate::trust::reading(reg.project_files.as_ref(), || project_teams(cwd))
    } else {
        Vec::new()
    };
    let mut out: Vec<TeamFile> = Vec::new();
    for f in project
        .into_iter()
        .chain(user_teams(config_dir))
        .chain(reg.teams().into_iter().cloned())
    {
        if f.team.is_ok() && !out.iter().any(|o| o.slug == f.slug) {
            out.push(f);
        }
    }
    out.sort_by_key(|f| f.name().to_lowercase());
    out
}

/// What the team called `slug` runs with, or `None` if there is no such team, as for [`NONE`]. Fails if there is one,
/// but with a mistake in its file.
pub fn load(
    slug: &str,
    cwd: &str,
    config_dir: &Path,
    cfg: &Value,
) -> Result<Option<TeamPlan>, String> {
    if slug.is_empty() || slug == NONE {
        return Ok(None);
    }
    let reg = PluginRegistry::discover(cwd, cfg);
    let Some(file) = discover(&reg, cwd, config_dir)
        .into_iter()
        .find(|f| f.slug == slug)
    else {
        let broken = user_teams(config_dir).into_iter().chain(project_teams(cwd));
        return broken
            .filter(|f| f.slug == slug)
            .find_map(|f| f.team.err())
            .map_or(Ok(None), Err);
    };
    let agents = reg.all_agents(cwd);
    file.team
        .map(|t| Some(t.plan(&agents, file.place.plugin(), cfg)))
}

/// Whether `slug` names a team of this project that only waits for the user's trust.
pub fn is_untrusted(slug: &str, cwd: &str, cfg: &Value) -> bool {
    let reg = PluginRegistry::discover(cwd, cfg);
    !reg.project_trusted
        && (project_teams(cwd).iter().any(|t| t.slug == slug)
            || reg
                .plugins
                .iter()
                .any(|p| p.untrusted && p.enabled && p.teams.iter().any(|t| t.slug == slug)))
}

/// The file for a new team called `name`. Fails rather than using one that is there.
pub fn new_path(
    place: &Place,
    cwd: &str,
    config_dir: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    let dir = place
        .dir(cwd, config_dir)
        .ok_or("The home folder is not a project, and a plugin's teams cannot be changed here.")?;
    let mut slug: String = name
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if slug.is_empty() || slug == NONE {
        slug = "team".into();
    }
    let path = dir.join(format!("{slug}.md"));
    if path.symlink_metadata().is_ok() {
        return Err(format!(
            "There is already a team in {}. Choose another name.",
            path.display()
        ));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DOC: &str = "\
---
# Ours
name: Ship a feature
description: Plans, builds and reviews
agents:
  - planner -> implementer, reviewer  # leads
  - implementer x3
  - reviewer
budget: $5
owner: us
---

Plan first.
";

    fn starts(team: &Team, name: &str) -> Vec<String> {
        team.member(name).unwrap().starts.clone()
    }

    #[test]
    fn a_file_says_who_starts_whom_and_how_many() {
        let t = Team::parse(DOC, "ship").unwrap();
        assert_eq!(t.name, "Ship a feature");
        assert_eq!(t.main, ["planner"]);
        assert_eq!(starts(&t, "planner"), ["implementer", "reviewer"]);
        assert_eq!(t.member("implementer").unwrap().count, 3);
        assert_eq!((t.budget, t.chat), (Some(5.0), Chat::Off));
        assert_eq!(t.instructions, "Plan first.");
        let rows: Vec<(usize, String)> = t.tree().into_iter().map(|r| (r.depth, r.name)).collect();
        assert_eq!(
            rows,
            [
                (1, "planner".into()),
                (2, "implementer".into()),
                (2, "reviewer".into())
            ]
        );

        // Short forms: a list in one line, and agents that are only named as started.
        let t = Team::parse("---\nagents: [a, p:b x2]\nchat: on\n---\n", "s").unwrap();
        assert_eq!((t.name.as_str(), t.chat), ("s", Chat::All));
        assert_eq!(t.main, ["a", "p:b"]);
        assert_eq!(t.member("p:b").unwrap().count, 2);
        let t = Team::parse("---\nagents:\n- main -> a, b\n- a → b\n---\n", "s").unwrap();
        assert_eq!(t.main, ["a", "b"]);
        assert_eq!(starts(&t, "a"), ["b"]);
    }

    #[test]
    fn a_wrong_file_says_what_is_wrong() {
        let agents =
            |list: &str| Team::parse(&format!("---\nagents:\n{list}---\n"), "s").unwrap_err();
        assert!(agents("").contains("no agents"));
        assert!(agents("  - a\n  - a x2\n").contains("listed twice"));
        assert!(agents("  - a b\n  - a-b\n").contains("listed twice"));
        assert!(agents("  - a x0\n").contains("from 1 to"));
        assert!(agents("  - a -> main\n").contains("main chat"));
        assert!(agents("  - a -> b\n  - b -> a\n").contains("nobody starts a, b"));
        assert!(agents("  - a\n  b\n").contains("cannot read"));
        assert!(Team::parse("---\nagents: a -> b\n---\n", "s").is_err());
        for bad in ["budget: free", "budget: -1", "budget: inf", "chat: loud"] {
            let text = format!("---\nagents: [a]\n{bad}\n---\n");
            assert!(Team::parse(&text, "s").is_err(), "{bad}");
        }
    }

    #[test]
    fn saving_changes_only_what_the_user_changed() {
        let t = Team::parse(DOC, "ship").unwrap();
        assert_eq!(t.write_into(DOC), DOC);
        let mut changed = t.clone();
        changed.budget = None;
        changed.chat = Chat::Siblings;
        let out = changed.write_into(DOC);
        assert!(out.contains("reviewer  # leads") && out.contains("owner: us"));
        assert!(!out.contains("budget"));
        assert_eq!(Team::parse(&out, "ship").unwrap(), changed);

        changed.add(None, "reviewer").unwrap();
        changed.add(Some("reviewer"), "teamwork:helper").unwrap();
        changed.instructions = "One\n\n---\nTwo".into();
        for doc in [DOC.to_string(), String::new(), DOC.replace('\n', "\r\n")] {
            let out = changed.write_into(&doc);
            assert!(out.contains("  - main -> planner, reviewer"), "{out}");
            let mut back = Team::parse(&out, "ship").unwrap();
            back.instructions = back.instructions.replace("\r\n", "\n");
            assert_eq!(back, changed, "{out}");
            assert_eq!(changed.write_into(&out), out);
        }
    }

    #[test]
    fn agents_join_and_leave_with_whoever_starts_them() {
        let mut t = Team::default();
        t.add(None, "lead").unwrap();
        t.add(Some("lead"), "coder").unwrap();
        t.add(Some("coder"), "helper").unwrap();
        t.add(Some("lead"), "helper").unwrap();
        t.add(Some("helper"), "lead").unwrap();
        assert!(t.check().is_ok());
        let rows = t.tree();
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert_eq!((rows[3].name.as_str(), rows[3].above), ("lead", true));
        assert_eq!((rows[4].name.as_str(), rows[4].above), ("helper", true));
        t.remove(Some("lead"), "coder");
        let names: Vec<&str> = t.members.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["lead", "helper"]);
        t.rename("helper", "aide");
        assert_eq!(starts(&t, "lead"), ["aide"]);
        t.remove(None, "lead");
        assert!(t.members.is_empty());

        for bad in ["a, b", "a -> b", "main", "agent x3"] {
            assert!(t.add(None, bad).is_err(), "{bad}");
        }
        t.add(None, "code reviewer").unwrap();
        assert!(t.add(None, "code-reviewer").is_err());
    }

    #[test]
    fn definitions_decide_what_the_agents_run_on() {
        let agent = |name: &str, connection: &str, model: &str| AgentDef {
            name: name.into(),
            qualified_name: format!("kit:{name}"),
            description: format!("Does {name}"),
            connection: connection.into(),
            model: model.into(),
            effort: "high".into(),
            check: "make".into(),
            ..Default::default()
        };
        let mut all = vec![
            agent("same", "", "opus"),
            agent("any", "Any", "opus"),
            agent("open", "codex", "inherit"),
            agent("fixed", "Codex", "gpt-x"),
        ];
        // The user has one called the same, but the plugin's team means its own.
        all.push(AgentDef {
            name: "same".into(),
            qualified_name: "same".into(),
            source: "user".into(),
            ..Default::default()
        });
        let text = "---\nagents: [same, any, open, fixed x4, my agent]\nbudget: 2\n---\nGo";
        let plan = Team::parse(text, "s")
            .unwrap()
            .plan(&all, Some("kit"), &json!({}));
        let slot = |id: &str| plan.slot(id).unwrap();
        assert_eq!(slot("same").source, AgentSource::SameConnection);
        assert_eq!(slot("same").agent_def.as_deref(), Some("kit:same"));
        assert_eq!(slot("same").purpose, "Does same");
        assert_eq!(slot("any").source, AgentSource::AnyConnection);
        let open = slot("open");
        assert_eq!(
            (open.source, open.backend.as_str()),
            (AgentSource::Connection, "codex")
        );
        let f = slot("fixed");
        assert_eq!(
            (
                f.source,
                f.backend.as_str(),
                f.model.as_str(),
                f.effort.as_str(),
                f.limit
            ),
            (AgentSource::Fixed, "codex", "gpt-x", "high", 4)
        );
        assert_eq!((f.check_command.as_str(), f.check_retries), ("make", 2));
        assert!(slot("my-agent").purpose.contains("not found"));
        assert_eq!((plan.max_depth, plan.max_cost_usd), (1, Some(2.0)));
        assert_eq!(plan.instructions, "Go");

        let user = Team::parse(text, "s").unwrap().plan(&all, None, &json!({}));
        assert_eq!(
            user.slot("same").unwrap().agent_def.as_deref(),
            Some("same")
        );
    }

    #[test]
    fn the_nearest_team_counts_and_only_trusted_ones_are_used() {
        let root = crate::util::temp_dir("teams");
        let (conf, proj) = (root.join("cfg"), root.join("proj"));
        let cwd = proj.to_str().unwrap();
        let file = |dir: &Path, name: &str, title: &str| {
            std::fs::create_dir_all(dir).unwrap();
            let text = format!("---\nname: {title}\nagents: [a]\n---\n");
            std::fs::write(dir.join(name), text).unwrap();
        };
        let plugin = proj.join(".feather-code/plugins/kit");
        std::fs::create_dir_all(plugin.join(".feather-code")).unwrap();
        std::fs::write(
            plugin.join(".feather-code/plugin.json"),
            r#"{"name":"kit"}"#,
        )
        .unwrap();
        file(&plugin.join("teams"), "squad.md", "Plugin squad");
        file(&conf.join("teams"), "squad.md", "User squad");
        file(&conf.join("teams"), "none.md", "Reserved");
        std::fs::write(conf.join("teams/broken.md"), "---\nagents:\n---\n").unwrap();

        let untrusted = json!({"plugins": {"enabled": {"teamwork": false}}});
        let trusted = || {
            let mut cfg = crate::trust::trusting(&proj);
            cfg["plugins"]["enabled"] = json!({"teamwork": false});
            cfg
        };
        let names = |cfg: &Value| -> Vec<String> {
            discover(&PluginRegistry::discover(cwd, cfg), cwd, &conf)
                .iter()
                .map(|t| t.name().to_string())
                .collect()
        };
        assert_eq!(names(&trusted()), ["User squad"]);
        file(
            &proj.join(".feather-code/teams"),
            "squad.md",
            "Project squad",
        );
        file(&proj.join(".feather-code/teams"), "mine.md", "Mine");
        assert_eq!(names(&untrusted), ["User squad"]);
        assert_eq!(names(&trusted()), ["Mine", "Project squad"]);
        assert!(is_untrusted("mine", cwd, &untrusted));
        assert!(!is_untrusted("mine", cwd, &trusted()));
        let load = |slug: &str| load(slug, cwd, &conf, &trusted());
        assert_eq!(load("mine").unwrap().unwrap().name, "Mine");
        for slug in ["", NONE, "gone"] {
            assert!(load(slug).unwrap().is_none(), "{slug}");
        }
        assert!(load("broken").unwrap_err().contains("no agents"));

        // The editor shows all of them, and why some do not count.
        let reg = PluginRegistry::discover(cwd, &trusted());
        let shown = list(&reg, cwd, &conf);
        let squads: Vec<&Status> = shown
            .iter()
            .filter(|(f, _)| f.slug == "squad")
            .map(|(_, s)| s)
            .collect();
        let by_project = Status::Overridden("Project".into());
        assert_eq!(squads, [&Status::InUse, &by_project, &by_project]);
        assert!(shown
            .iter()
            .any(|(f, _)| f.slug == "broken" && f.team.is_err()));
        let reg = PluginRegistry::discover(cwd, &untrusted);
        assert_eq!(list(&reg, cwd, &conf)[0].1, Status::Untrusted);

        assert!(new_path(&Place::User, cwd, &conf, "Squad").is_err());
        let new = new_path(&Place::Project, cwd, &conf, "Über Team: 2!").unwrap();
        assert!(new.ends_with(".feather-code/teams/über-team-2.md"));
        assert!(new_path(&Place::User, cwd, &conf, "none")
            .unwrap()
            .ends_with("team.md"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
