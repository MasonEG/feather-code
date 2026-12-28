//! Agent definitions on disk (`~/.config/feather-code/agents`, `~/.claude/agents`,
//! `<dir>/.feather-code/agents`, `<dir>/.claude/agents`, and plugin `agents/*.md`).

use crate::backends::home;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A parsed agent definition from standalone or plugin Markdown files.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentDef {
    pub name: String,
    pub qualified_name: String,
    pub description: String,
    pub model: String,
    pub effort: String,
    pub tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub permission_mode: String,
    pub max_turns: Option<u32>,
    pub skills: Vec<String>,
    pub mcp_servers: Vec<String>,
    pub isolation: String,
    pub background: bool,
    /// Where it runs: empty for the connection of whoever starts it, [`ANY_CONNECTION`], or a connection.
    #[serde(default)]
    pub connection: String,
    /// Shell command that must succeed before its work counts as completed, when it runs in a team.
    #[serde(default)]
    pub check: String,
    #[serde(default)]
    pub check_retries: Option<usize>,
    /// The agent that this one builds on. [`resolve_extends`] empties it once that agent's values are filled in.
    #[serde(default)]
    pub extends: String,
    pub system_prompt: String,
    pub source: String,
    pub path: PathBuf,
}

/// The `connection` that leaves the choice to whoever starts the agent.
pub const ANY_CONNECTION: &str = "any";
pub const DEFAULT_CHECK_RETRIES: usize = 2;
pub const MAX_CHECK_RETRIES: usize = 5;

impl AgentDef {
    /// The name that is unique among all agents: `plugin:name` for a plugin's.
    pub fn key(&self) -> &str {
        if self.qualified_name.is_empty() {
            &self.name
        } else {
            &self.qualified_name
        }
    }

    /// The plugin it comes from.
    pub fn plugin(&self) -> Option<&str> {
        self.qualified_name.split_once(':').map(|(id, _)| id)
    }

    /// The model it asks for, if any.
    pub fn own_model(&self) -> &str {
        let model = self.model.trim();
        if model.eq_ignore_ascii_case("inherit") {
            ""
        } else {
            model
        }
    }

    /// Fills what is empty with `base`'s, and puts `base`'s prompt first.
    fn build_on(&mut self, base: &AgentDef) {
        fn fill<T: Clone + Default + PartialEq>(own: &mut T, base: &T) {
            if *own == T::default() {
                *own = base.clone();
            }
        }
        // A model belongs to its connection.
        if self.connection.trim().is_empty() {
            fill(&mut self.connection, &base.connection);
            fill(&mut self.model, &base.model);
            fill(&mut self.effort, &base.effort);
        }
        fill(&mut self.description, &base.description);
        fill(&mut self.tools, &base.tools);
        fill(&mut self.disallowed_tools, &base.disallowed_tools);
        if self.permission_mode.trim().is_empty() {
            self.permission_mode = base.permission_mode.clone();
            // A plugin's agent gets no broader mode by building on one of the user's.
            if self.plugin().is_some() {
                self.permission_mode = crate::permission_modes::capped(&self.permission_mode);
            }
        }
        fill(&mut self.max_turns, &base.max_turns);
        fill(&mut self.skills, &base.skills);
        fill(&mut self.mcp_servers, &base.mcp_servers);
        fill(&mut self.isolation, &base.isolation);
        fill(&mut self.background, &base.background);
        fill(&mut self.check, &base.check);
        fill(&mut self.check_retries, &base.check_retries);
        self.system_prompt = [base.system_prompt.trim(), self.system_prompt.trim()]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        self.extends.clear();
    }
}

/// Finds an agent by its full or its short name, preferring project > user > plugin. For something that comes with
/// `plugin`, that plugin's agents come first.
pub fn find<'a>(all: &'a [AgentDef], name: &str, plugin: Option<&str>) -> Option<&'a AgentDef> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let rank = |a: &AgentDef| match a.source.as_str() {
        _ if plugin.is_some() && a.plugin() == plugin => 0,
        "project" => 1,
        "user" => 2,
        _ => 3,
    };
    let best = |by_name: &dyn Fn(&AgentDef) -> bool| {
        all.iter().filter(|a| by_name(a)).min_by_key(|a| rank(a))
    };
    if plugin.is_some() {
        if let Some(own) = best(&|a| a.name == name && a.plugin() == plugin) {
            return Some(own);
        }
    }
    best(&|a| a.qualified_name == name).or_else(|| best(&|a| a.name == name))
}

/// Gives every agent that `extends` another one that agent's values. What cannot be resolved, because the other agent
/// is missing or they build on each other, keeps its `extends`; such an agent must not be started in a team.
pub fn resolve_extends(all: &mut [AgentDef]) {
    // Each round completes at least one agent, whose heirs can follow in the next.
    loop {
        let ready: Vec<(usize, AgentDef)> = all
            .iter()
            .enumerate()
            .filter(|(_, a)| !a.extends.trim().is_empty())
            .filter_map(|(i, a)| {
                let base = find(all, &a.extends, a.plugin())?;
                base.extends.trim().is_empty().then(|| (i, base.clone()))
            })
            .collect();
        if ready.is_empty() {
            return;
        }
        for (i, base) in ready {
            all[i].build_on(&base);
        }
    }
}

/// Scan standalone user and project agent definitions.
///
/// Precedence (later overrides earlier by `name`):
/// 1. `~/.claude/agents` (`source: "user"`)
/// 2. `~/.config/feather-code/agents` (`source: "user"`)
/// 3. Ancestor directories from farthest to nearest (`cwd`), excluding `$HOME`:
///    (callers leave these out by passing an empty `cwd` while the project is untrusted)
///    - `<dir>/.claude/agents` (`source: "project"`)
///    - `<dir>/.feather-code/agents` (`source: "project"`)
pub fn scan_standalone_defs(cwd: &str) -> Vec<AgentDef> {
    let h = home();
    let cfg_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| h.join(".config"))
        .join("feather-code");

    let mut found: BTreeMap<String, AgentDef> = BTreeMap::new();
    read_dir_agent_defs(&h.join(".claude/agents"), "user", &mut found);
    read_dir_agent_defs(&cfg_dir.join("agents"), "user", &mut found);

    // Nearest folder last, so it wins.
    for p in crate::trust::project_dirs(cwd).iter().rev() {
        read_dir_agent_defs(&p.join(".claude/agents"), "project", &mut found);
        read_dir_agent_defs(&p.join(".feather-code/agents"), "project", &mut found);
    }
    found.into_values().collect()
}

/// Parse a single Markdown agent file with optional YAML frontmatter.
#[cfg(test)]
pub fn parse_agent_file(path: &Path, source: &str, plugin_id: Option<&str>) -> Option<AgentDef> {
    parse_agent_text(
        &std::fs::read_to_string(path).ok()?,
        path,
        source,
        plugin_id,
    )
}

/// Same, for text already read.
pub fn parse_agent_text(
    text: &str,
    path: &Path,
    source: &str,
    plugin_id: Option<&str>,
) -> Option<AgentDef> {
    let (fm, body) = parse_frontmatter(text);
    if fm.is_empty() && body.trim().is_empty() {
        return None;
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = fm
        .get("name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);
    if name.is_empty() {
        return None;
    }

    let qualified_name = match plugin_id {
        Some(pid) if !pid.is_empty() => format!("{pid}:{name}"),
        _ => name.clone(),
    };

    let get_any = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = fm.get(*k) {
                if !v.is_empty() {
                    return v.clone();
                }
            }
        }
        String::new()
    };

    let tools = parse_list(&get_any(&["tools"]));
    let disallowed_tools = parse_list(&get_any(&[
        "disallowedTools",
        "disallowed_tools",
        "disallowed-tools",
    ]));
    let permission_mode = get_any(&["permissionMode", "permission_mode", "permission-mode"]);
    let max_turns = get_any(&["maxTurns", "max_turns", "max-turns"])
        .trim()
        .parse::<u32>()
        .ok();
    let skills = parse_list(&get_any(&["skills"]));
    let mcp_servers = parse_list(&get_any(&["mcpServers", "mcp_servers", "mcp-servers"]));
    let isolation = get_any(&["isolation"]);
    let background = parse_bool(&get_any(&["background"]), false);
    let check_retries = get_any(&["checkRetries", "check_retries", "check-retries"])
        .trim()
        .parse::<usize>()
        .ok()
        .map(|n| n.min(MAX_CHECK_RETRIES));
    let connection = get_any(&["connection"]).trim().to_string();

    Some(AgentDef {
        name,
        qualified_name,
        description: fm.get("description").cloned().unwrap_or_default(),
        model: fm.get("model").cloned().unwrap_or_default(),
        effort: fm.get("effort").cloned().unwrap_or_default(),
        tools,
        disallowed_tools,
        permission_mode,
        max_turns,
        skills,
        mcp_servers,
        isolation,
        background,
        connection,
        check: get_any(&["check"]).trim().to_string(),
        check_retries,
        extends: get_any(&["extends"]).trim().to_string(),
        system_prompt: body,
        source: source.to_string(),
        path: path.to_path_buf(),
    })
}

/// Where the lines between `---` and `---` are, and where the text after them starts. None without frontmatter.
pub fn frontmatter_span(text: &str) -> Option<(std::ops::Range<usize>, usize)> {
    let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let first = text[start..].find('\n')? + start + 1;
    if text[start..first].trim() != "---" {
        return None;
    }
    let mut at = first;
    for line in text[first..].split_inclusive('\n') {
        if matches!(line.trim(), "---" | "...") {
            return Some((first..at, at + line.len()));
        }
        at += line.len();
    }
    None
}

/// Split YAML frontmatter (`--- ... ---`) from the Markdown body.
///
/// Supports quoted values (`"..."`, `'...'`), block scalars (`>`, `>-`, `|`, `|-`),
/// inline lists (`[a, b]`), and YAML bullet lists (`- item`).
pub fn parse_frontmatter(text: &str) -> (BTreeMap<String, String>, String) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = BTreeMap::new();

    let Some((range, body_start)) = frontmatter_span(text) else {
        return (out, text.to_string());
    };
    let fm_text = &text[range];
    let body = text[body_start..]
        .trim_start_matches(['\r', '\n'])
        .to_string();

    let lines: Vec<&str> = fm_text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            i += 1;
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once(':') else {
            i += 1;
            continue;
        };
        let key = raw_k.trim().to_string();
        if key.is_empty() {
            i += 1;
            continue;
        }
        let val_trimmed = raw_v.trim();

        // Block scalar (`|`, `|-`, `|+`, `>`, `>-`, `>+`, with optional indent digits)
        if is_block_scalar_header(val_trimmed) {
            let folded = val_trimmed.starts_with('>');
            i += 1;
            let mut block_lines: Vec<&str> = Vec::new();
            while i < lines.len() {
                let l = lines[i];
                if l.trim().is_empty() {
                    block_lines.push("");
                    i += 1;
                } else if l.starts_with(' ') || l.starts_with('\t') {
                    block_lines.push(l);
                    i += 1;
                } else {
                    break;
                }
            }
            // Trim trailing blank lines
            while block_lines.last().is_some_and(|l| l.is_empty()) {
                block_lines.pop();
            }
            let indent = block_lines
                .iter()
                .filter(|l| !l.is_empty())
                .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
                .min()
                .unwrap_or(0);
            let stripped: Vec<&str> = block_lines
                .iter()
                .map(|l| {
                    if l.len() >= indent {
                        &l[indent..]
                    } else {
                        l.trim()
                    }
                })
                .collect();
            let joined = if folded {
                fold_block_lines(&stripped)
            } else {
                stripped.join("\n")
            };
            out.insert(key, joined);
            continue;
        }

        // Empty value may precede a YAML bullet list (`  - item`)
        if val_trimmed.is_empty() {
            let mut items: Vec<String> = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                let lt = l.trim();
                if lt.is_empty() || lt.starts_with('#') {
                    j += 1;
                    continue;
                }
                if (l.starts_with(' ') || l.starts_with('\t')) && lt.starts_with('-') {
                    let after = lt[1..].trim();
                    if !after.is_empty() {
                        items.push(unquote_yaml_scalar(after));
                    }
                    j += 1;
                } else {
                    break;
                }
            }
            if !items.is_empty() {
                out.insert(key, items.join(", "));
                i = j;
                continue;
            }
            out.insert(key, String::new());
            i += 1;
            continue;
        }

        out.insert(key, unquote_yaml_scalar(val_trimmed));
        i += 1;
    }

    (out, body)
}

/// Linux refuses a single argument of 128 KiB or more; the whole map goes to `claude` as one.
const MAX_AGENTS_ARG: usize = 120 << 10;

/// Serialize custom/plugin agents into Claude Code's `--agents <json>` map shape:
/// `{ "<qualified_name>": { "description": ..., "prompt": ..., "tools"?: [...], "disallowedTools"?: [...],
/// "model"?: ..., "maxTurns"?: n, "permissionMode"?: "plan" } }`
///
/// `--agents` replaces agent files of the same name, so the limits set in an agent file are passed along here.
/// `permissionMode` is only sent as `"plan"` for non-selected agents: the app sets the selected agent's mode itself
/// with `--permission-mode` (capped), and plugin agents must not be able to pass a broader mode.
///
/// Returns `None` if `agents` is empty. Leaves out agents that do not fit, see [`claude_agents_arg`].
#[cfg(test)]
pub fn to_claude_agents_json(agents: &[AgentDef]) -> Option<String> {
    claude_agents_arg(agents, "").0
}

/// The `--agents` argument and the names of the agents that did not fit into it. The agent called `selected` goes
/// first, since the session cannot start without it.
pub fn claude_agents_arg(agents: &[AgentDef], selected: &str) -> (Option<String>, Vec<String>) {
    let mut map = Map::new();
    let mut size = 2;
    let mut left_out = Vec::new();
    let mut order: Vec<&AgentDef> = agents.iter().collect();
    order.sort_by_key(|a| a.key() != selected);
    for a in order {
        let key = a.key().to_string();
        if key.is_empty() {
            continue;
        }
        let mut entry = Map::new();
        entry.insert("description".into(), json!(a.description));
        entry.insert("prompt".into(), json!(a.system_prompt));
        if !a.tools.is_empty() {
            entry.insert("tools".into(), json!(a.tools));
        }
        if !a.disallowed_tools.is_empty() {
            entry.insert("disallowedTools".into(), json!(a.disallowed_tools));
        }
        // The model of another connection means nothing to Claude.
        let for_claude = matches!(a.connection.as_str(), "" | ANY_CONNECTION | "claude");
        if !a.model.is_empty() && for_claude {
            entry.insert("model".into(), json!(a.model));
        }
        if let Some(turns) = a.max_turns {
            entry.insert("maxTurns".into(), json!(turns));
        }
        if key != selected && a.permission_mode.trim().eq_ignore_ascii_case("plan") {
            entry.insert("permissionMode".into(), json!("plan"));
        }
        let entry = Value::Object(entry);
        let len = json!(key).to_string().len() + entry.to_string().len() + 2;
        if size + len > MAX_AGENTS_ARG {
            left_out.push(key);
            continue;
        }
        size += len;
        map.insert(key, entry);
    }
    (
        (!map.is_empty()).then(|| Value::Object(map).to_string()),
        left_out,
    )
}

/// Parse an inline YAML list (`[a, b]`) or comma-separated string (`a, b`) into items.
pub(crate) fn parse_list(val: &str) -> Vec<String> {
    let s = val.trim();
    if s.is_empty() {
        return Vec::new();
    }
    let inner = s
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(s);
    inner
        .split(',')
        .map(|part| unquote_yaml_scalar(part.trim()))
        .filter(|item| !item.is_empty())
        .collect()
}

pub(crate) fn parse_bool(val: &str, default: bool) -> bool {
    match val.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" | "on" => true,
        "false" | "no" | "0" | "off" => false,
        _ => default,
    }
}

fn is_block_scalar_header(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first != '>' && first != '|' {
        return false;
    }
    // Allow optional chomping indicator (`-`, `+`), indent digit (`1`..`9`), and trailing comment.
    for c in chars {
        if c == '#' {
            break;
        }
        if !matches!(c, '-' | '+' | '1'..='9' | ' ' | '\t') {
            return false;
        }
    }
    true
}

fn fold_block_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    let mut prev_blank = false;
    for (idx, line) in lines.iter().enumerate() {
        if line.is_empty() {
            out.push('\n');
            prev_blank = true;
        } else {
            if idx > 0 && !prev_blank {
                out.push(' ');
            }
            out.push_str(line);
            prev_blank = false;
        }
    }
    out
}

pub(crate) fn unquote_yaml_scalar(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

/// `*.md` in `dir` and one folder level below it.
pub fn agent_files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let is_md = |p: &PathBuf| p.extension().is_some_and(|x| x == "md");
    let mut files = Vec::new();
    for p in rd.flatten().map(|e| e.path()) {
        if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                files.extend(sub.flatten().map(|e| e.path()).filter(is_md));
            }
        } else if is_md(&p) {
            files.push(p);
        }
    }
    files.sort();
    files
}

/// The text of an agent file found in `dir`. A project's own agents may not be links to files elsewhere.
pub fn read_agent_file(dir: &Path, file: &Path, source: &str) -> Option<String> {
    if source == "project" {
        let root = dir.parent().and_then(Path::parent)?;
        crate::trust::read_inside(root, file).ok()
    } else {
        std::fs::read_to_string(file).ok()
    }
}

fn read_dir_agent_defs(dir: &Path, source: &str, out: &mut BTreeMap<String, AgentDef>) {
    for p in agent_files_in(dir) {
        let def = read_agent_file(dir, &p, source)
            .and_then(|text| parse_agent_text(&text, &p, source, None));
        if let Some(def) = def {
            out.insert(def.name.clone(), def);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(name: &str, extends: &str) -> AgentDef {
        AgentDef {
            name: name.into(),
            extends: extends.into(),
            source: "user".into(),
            system_prompt: format!("I am {name}."),
            ..Default::default()
        }
    }

    #[test]
    fn an_agent_takes_over_what_it_does_not_say_itself() {
        let mut all = vec![
            def("strict", "reviewer"),
            def("reviewer", "base"),
            AgentDef {
                model: "gpt-5.4".into(),
                connection: "codex".into(),
                tools: vec!["Read".into()],
                check: "make test".into(),
                ..def("base", "")
            },
            AgentDef {
                connection: "claude".into(),
                tools: vec!["Bash".into()],
                ..def("other", "base")
            },
        ];
        resolve_extends(&mut all);
        assert!(all.iter().all(|a| a.extends.is_empty()));
        assert_eq!(
            all[0].system_prompt,
            "I am base.\n\nI am reviewer.\n\nI am strict."
        );
        assert_eq!(
            (all[0].connection.as_str(), all[0].model.as_str()),
            ("codex", "gpt-5.4")
        );
        assert_eq!(
            (&all[0].tools, all[0].check.as_str()),
            (&all[2].tools, "make test")
        );
        // Another connection does not get the base's model, which it may not have.
        assert_eq!(
            (all[3].model.as_str(), &all[3].tools),
            ("", &vec!["Bash".to_string()])
        );
    }

    #[test]
    fn what_cannot_be_resolved_stays_marked() {
        let mut all = vec![
            def("a", "b"),
            def("b", "a"),
            def("self", "self"),
            def("heir", "a"),
            def("lost", "nobody"),
        ];
        resolve_extends(&mut all);
        assert!(all.iter().all(|a| !a.extends.is_empty()));
    }

    #[test]
    fn names_are_found_near_first_and_a_plugins_own_before_all() {
        let plugin = |id: &str| AgentDef {
            qualified_name: format!("{id}:reviewer"),
            source: "plugin".into(),
            permission_mode: String::new(),
            ..def("reviewer", "")
        };
        let project = AgentDef {
            source: "project".into(),
            ..def("reviewer", "")
        };
        let all = vec![plugin("p"), def("reviewer", ""), project, plugin("q")];
        let got = |name: &str, from: Option<&str>| {
            find(&all, name, from).map(|a| (a.source.as_str(), a.key()))
        };
        assert_eq!(got("reviewer", None), Some(("project", "reviewer")));
        assert_eq!(got("q:reviewer", None), Some(("plugin", "q:reviewer")));
        assert_eq!(got("reviewer", Some("q")), Some(("plugin", "q:reviewer")));
        assert_eq!(got("nobody", Some("q")), None);

        // One of a plugin gets no broad mode from one of the user's.
        let mut all = vec![
            AgentDef {
                permission_mode: "bypassPermissions".into(),
                ..def("free", "")
            },
            AgentDef {
                extends: "free".into(),
                ..plugin("p")
            },
            def("mine", "free"),
        ];
        resolve_extends(&mut all);
        assert_ne!(all[1].permission_mode, "bypassPermissions");
        assert_eq!(all[2].permission_mode, "bypassPermissions");
    }

    #[test]
    fn frontmatter_quotes_block_scalars_lists_and_body() {
        let doc = "\
---
name: \"code-reviewer\"
description: >
  Reviews pull requests
  for bugs and style issues.

  Be concise.
model: 'sonnet'
effort: high
tools: [Read, Grep, \"Glob\"]
disallowedTools: Write, Edit
skills:
  - rust-best-practices
  - security-audit
maxTurns: 12
background: true
---

You are a meticulous code reviewer.

Focus on correctness first.
";
        let (fm, body) = parse_frontmatter(doc);
        assert_eq!(fm.get("name").map(String::as_str), Some("code-reviewer"));
        assert_eq!(
            fm.get("description").map(String::as_str),
            Some("Reviews pull requests for bugs and style issues.\nBe concise.")
        );
        assert_eq!(fm.get("model").map(String::as_str), Some("sonnet"));
        assert_eq!(fm.get("effort").map(String::as_str), Some("high"));
        assert_eq!(
            parse_list(fm.get("tools").unwrap()),
            vec!["Read", "Grep", "Glob"]
        );
        assert_eq!(
            parse_list(fm.get("disallowedTools").unwrap()),
            vec!["Write", "Edit"]
        );
        assert_eq!(
            parse_list(fm.get("skills").unwrap()),
            vec!["rust-best-practices", "security-audit"]
        );
        assert_eq!(fm.get("maxTurns").map(String::as_str), Some("12"));
        assert_eq!(fm.get("background").map(String::as_str), Some("true"));
        assert_eq!(
            body,
            "You are a meticulous code reviewer.\n\nFocus on correctness first.\n"
        );
    }

    #[test]
    fn agents_argument_stays_under_the_kernel_limit() {
        let agent = |n: &str, len: usize| AgentDef {
            name: n.into(),
            system_prompt: "\"\n".repeat(len / 4),
            ..Default::default()
        };
        let all = [
            agent("a", 70_000),
            agent("b", 70_000),
            agent("c", 1000),
            agent("z", 60_000),
        ];
        let (json, left) = claude_agents_arg(&all, "z");
        let json = json.unwrap();
        assert!(json.len() < 128 << 10, "{}", json.len());
        let v: Value = serde_json::from_str(&json).unwrap();
        assert!(v.get("z").is_some() && v.get("c").is_some());
        assert_eq!(left, ["a", "b"]);
    }

    #[test]
    fn frontmatter_literal_block_scalar() {
        let doc = "---\ndescription: |-\n  line one\n  line two\n---\nBody text";
        let (fm, body) = parse_frontmatter(doc);
        assert_eq!(
            fm.get("description").map(String::as_str),
            Some("line one\nline two")
        );
        assert_eq!(body, "Body text");
    }

    #[test]
    fn frontmatter_missing_returns_full_body() {
        let doc = "Just a plain markdown prompt.\nSecond line.";
        let (fm, body) = parse_frontmatter(doc);
        assert!(fm.is_empty());
        assert_eq!(body, doc);
    }

    #[test]
    fn parse_agent_file_and_claude_json() {
        let dir = std::env::temp_dir().join(format!("feather-agents-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("reviewer.md");
        std::fs::write(
            &file,
            "---\nname: reviewer\ndescription: Reviews code\nmodel: opus\ntools: [Read, Grep]\nmaxTurns: 5\nbackground: true\n---\nReview carefully.",
        )
        .unwrap();

        let def = parse_agent_file(&file, "plugin:qa", Some("qa")).unwrap();
        assert_eq!(def.name, "reviewer");
        assert_eq!(def.qualified_name, "qa:reviewer");
        assert_eq!(def.model, "opus");
        assert_eq!(def.tools, vec!["Read", "Grep"]);
        assert_eq!(def.max_turns, Some(5));
        assert!(def.background);
        assert_eq!(def.system_prompt, "Review carefully.");
        assert_eq!(def.source, "plugin:qa");

        assert!(to_claude_agents_json(&[]).is_none());
        let json_str = to_claude_agents_json(&[def]).unwrap();
        let v: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v["qa:reviewer"]["description"], "Reviews code");
        assert_eq!(v["qa:reviewer"]["prompt"], "Review carefully.");
        assert_eq!(v["qa:reviewer"]["model"], "opus");
        assert_eq!(v["qa:reviewer"]["tools"], json!(["Read", "Grep"]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_json_passes_limits_and_plan_mode_only_when_safe() {
        let limited = AgentDef {
            name: "limited".into(),
            system_prompt: "p".into(),
            disallowed_tools: vec!["Write".into(), "Edit".into()],
            max_turns: Some(7),
            permission_mode: " Plan ".into(),
            ..Default::default()
        };
        let plain = AgentDef {
            name: "plain".into(),
            system_prompt: "p".into(),
            ..Default::default()
        };
        let bypass = AgentDef {
            name: "bypass".into(),
            system_prompt: "p".into(),
            permission_mode: "bypassPermissions".into(),
            ..Default::default()
        };
        let selected_plan = AgentDef {
            name: "chosen".into(),
            system_prompt: "p".into(),
            permission_mode: "plan".into(),
            ..Default::default()
        };

        let (json, left) = claude_agents_arg(
            &[limited.clone(), plain, bypass, selected_plan.clone()],
            "chosen",
        );
        assert!(left.is_empty());
        let v: Value = serde_json::from_str(&json.unwrap()).unwrap();

        assert_eq!(v["limited"]["disallowedTools"], json!(["Write", "Edit"]));
        assert_eq!(v["limited"]["maxTurns"], json!(7));
        assert_eq!(v["limited"]["permissionMode"], "plan");

        assert!(v["plain"].get("disallowedTools").is_none());
        assert!(v["plain"].get("maxTurns").is_none());
        assert!(v["plain"].get("permissionMode").is_none());

        assert!(v["bypass"].get("permissionMode").is_none());
        // The selected agent gets its mode from --permission-mode, not from the agents map.
        assert!(v["chosen"].get("permissionMode").is_none());

        let (json, _) = claude_agents_arg(&[selected_plan], "chosen");
        let v: Value = serde_json::from_str(&json.unwrap()).unwrap();
        assert!(v["chosen"].get("permissionMode").is_none());
    }
}
