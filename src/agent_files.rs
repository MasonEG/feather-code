//! Agent definitions as files the user can manage: where each one is, whether it is in use, and changing one without
//! losing what this app does not know. `agents.rs` reads them for sessions.

use crate::agents::{self, AgentDef};
use crate::plugins::PluginRegistry;
use std::path::{Path, PathBuf};

/// Where an agent file lives.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// `agents` in this app's settings folder.
    User,
    /// `~/.claude/agents`, which Claude Code reads too.
    UserClaude,
    /// `.feather-code/agents` in this folder.
    Project(PathBuf),
    /// `.claude/agents` in this folder.
    ProjectClaude(PathBuf),
    Plugin(String),
}

impl Place {
    pub fn label(&self) -> String {
        match self {
            Self::User => "User".into(),
            Self::UserClaude => "User, shared with Claude Code".into(),
            Self::Project(_) => "Project".into(),
            Self::ProjectClaude(_) => "Project, shared with Claude Code".into(),
            Self::Plugin(id) => format!("Plugin {id}"),
        }
    }

    pub fn tag(&self) -> &str {
        match self {
            Self::User | Self::UserClaude => "User",
            Self::Project(_) | Self::ProjectClaude(_) => "Project",
            Self::Plugin(id) => id,
        }
    }

    pub fn is_project(&self) -> bool {
        matches!(self, Self::Project(_) | Self::ProjectClaude(_))
    }

    pub fn is_plugin(&self) -> bool {
        matches!(self, Self::Plugin(_))
    }

    fn source(&self) -> &str {
        match self {
            Self::User | Self::UserClaude => "user",
            Self::Project(_) | Self::ProjectClaude(_) => "project",
            Self::Plugin(id) => id,
        }
    }

    pub fn dir(&self, config_dir: &Path) -> Option<PathBuf> {
        match self {
            Self::User => Some(config_dir.join("agents")),
            Self::UserClaude => Some(crate::backends::home().join(".claude/agents")),
            Self::Project(p) => Some(p.join(".feather-code/agents")),
            Self::ProjectClaude(p) => Some(p.join(".claude/agents")),
            Self::Plugin(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    InUse,
    /// Another file has an agent of the same name, and counts more.
    Overridden(String),
    /// In a project that the user has not trusted.
    Untrusted,
}

#[derive(Clone, Debug)]
pub struct AgentFile {
    pub def: AgentDef,
    pub place: Place,
    pub text: String,
    pub status: Status,
}

impl AgentFile {
    pub fn path(&self) -> &Path {
        &self.def.path
    }
}

/// Where new agents can go. The first is the default.
pub fn places(cwd: &str) -> Vec<Place> {
    let mut out = vec![Place::User, Place::UserClaude];
    if let Some(dir) = crate::trust::project_dirs(cwd).into_iter().next() {
        out.push(Place::Project(dir.clone()));
        out.push(Place::ProjectClaude(dir));
    }
    out
}

/// Every agent file that is there for `cwd`: project, user, then plugins, each by name. The project's are shown even
/// if it is not trusted, but only to look at.
pub fn list(
    cwd: &str,
    config_dir: &Path,
    registry: &PluginRegistry,
    project_trusted: bool,
) -> Vec<AgentFile> {
    // The order in which `agents::scan_standalone_defs` reads them: a later one replaces an earlier one.
    let mut places = vec![Place::UserClaude, Place::User];
    for dir in crate::trust::project_dirs(cwd).into_iter().rev() {
        places.push(Place::ProjectClaude(dir.clone()));
        places.push(Place::Project(dir));
    }
    let mut all: Vec<AgentFile> = Vec::new();
    for place in places {
        let Some(dir) = place.dir(config_dir) else {
            continue;
        };
        for path in agents::agent_files_in(&dir) {
            let Some(text) = agents::read_agent_file(&dir, &path, place.source()) else {
                continue;
            };
            let Some(def) = agents::parse_agent_text(&text, &path, place.source(), None) else {
                continue;
            };
            let status = if place.is_project() && !project_trusted {
                Status::Untrusted
            } else {
                for old in &mut all {
                    if old.def.name == def.name && old.status != Status::Untrusted {
                        old.status = Status::Overridden(place.label());
                    }
                }
                Status::InUse
            };
            all.push(AgentFile {
                def,
                place: place.clone(),
                text,
                status,
            });
        }
    }
    for def in registry.agents() {
        all.push(AgentFile {
            // The plugin that comes with the app has no files.
            text: std::fs::read_to_string(&def.path)
                .unwrap_or_else(|_| Form::of(def).write_into("")),
            place: Place::Plugin(
                def.qualified_name
                    .split_once(':')
                    .map_or(def.source.as_str(), |(id, _)| id)
                    .to_string(),
            ),
            def: def.clone(),
            status: Status::InUse,
        });
    }
    let group = |f: &AgentFile| {
        if f.place.is_project() {
            0
        } else if f.place.is_plugin() {
            2
        } else {
            1
        }
    };
    all.sort_by(|a, b| {
        (group(a), a.def.name.to_lowercase(), a.path()).cmp(&(
            group(b),
            b.def.name.to_lowercase(),
            b.path(),
        ))
    });
    all
}

/// The fields of the form. Empty ones are left out of the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Form {
    pub name: String,
    pub description: String,
    pub model: String,
    pub effort: String,
    pub connection: String,
    pub extends: String,
    pub check: String,
    pub check_retries: String,
    pub permission_mode: String,
    pub tools: String,
    pub blocked: String,
    pub servers: String,
    pub max_turns: String,
    pub worktree: bool,
    pub prompt: String,
}

const NAME: &[&str] = &["name"];
const DESCRIPTION: &[&str] = &["description"];
const MODEL: &[&str] = &["model"];
const EFFORT: &[&str] = &["effort"];
const CONNECTION: &[&str] = &["connection"];
const EXTENDS: &[&str] = &["extends"];
const CHECK: &[&str] = &["check"];
const RETRIES: &[&str] = &["checkRetries", "check_retries", "check-retries"];
const PERMISSION: &[&str] = &["permissionMode", "permission_mode", "permission-mode"];
const TOOLS: &[&str] = &["tools"];
const SERVERS: &[&str] = &["mcpServers", "mcp_servers", "mcp-servers"];
const BLOCKED: &[&str] = &["disallowedTools", "disallowed_tools", "disallowed-tools"];
const TURNS: &[&str] = &["maxTurns", "max_turns", "max-turns"];
const ISOLATION: &[&str] = &["isolation"];

fn value_of(text: &str, keys: &[&str]) -> String {
    let (all, _) = agents::parse_frontmatter(text);
    keys.iter()
        .filter_map(|k| all.get(*k))
        .find(|v| !v.is_empty())
        .cloned()
        .unwrap_or_default()
}

impl Form {
    fn of(def: &AgentDef) -> Self {
        Self {
            name: def.name.clone(),
            description: def.description.trim().into(),
            model: def.model.clone(),
            effort: def.effort.clone(),
            connection: def.connection.clone(),
            extends: def.extends.clone(),
            check: def.check.clone(),
            check_retries: def.check_retries.map(|n| n.to_string()).unwrap_or_default(),
            permission_mode: def.permission_mode.clone(),
            tools: def.tools.join(", "),
            servers: def.mcp_servers.join(", "),
            blocked: def.disallowed_tools.join(", "),
            max_turns: def.max_turns.map(|n| n.to_string()).unwrap_or_default(),
            worktree: def.isolation.eq_ignore_ascii_case("worktree"),
            prompt: def.system_prompt.clone(),
        }
    }

    pub fn read(text: &str) -> Self {
        let list = |keys| agents::parse_list(&value_of(text, keys)).join(", ");
        Self {
            name: value_of(text, NAME).trim().into(),
            description: value_of(text, DESCRIPTION).trim().into(),
            model: value_of(text, MODEL).trim().into(),
            effort: value_of(text, EFFORT).trim().into(),
            connection: value_of(text, CONNECTION).trim().into(),
            extends: value_of(text, EXTENDS).trim().into(),
            check: value_of(text, CHECK).trim().into(),
            check_retries: value_of(text, RETRIES).trim().into(),
            permission_mode: value_of(text, PERMISSION).trim().into(),
            tools: list(TOOLS),
            servers: list(SERVERS),
            blocked: list(BLOCKED),
            max_turns: value_of(text, TURNS).trim().into(),
            worktree: value_of(text, ISOLATION)
                .trim()
                .eq_ignore_ascii_case("worktree"),
            prompt: agents::parse_frontmatter(text).1.trim_end().into(),
        }
    }

    /// `text` with these values. Lines of fields that did not change stay exactly as they were, and so do comments and
    /// fields that this app does not show.
    pub fn write_into(&self, text: &str) -> String {
        let old = Self::read(text);
        let mut out = text.to_string();
        let isolation = if self.worktree { "worktree" } else { "" };
        let was_isolated = if old.worktree { "worktree" } else { "" };
        for (keys, new, old) in [
            (NAME, self.name.as_str(), old.name.as_str()),
            (DESCRIPTION, &self.description, &old.description),
            (EXTENDS, &self.extends, &old.extends),
            (CONNECTION, &self.connection, &old.connection),
            (MODEL, &self.model, &old.model),
            (EFFORT, &self.effort, &old.effort),
            (PERMISSION, &self.permission_mode, &old.permission_mode),
            (TOOLS, &self.tools, &old.tools),
            (SERVERS, &self.servers, &old.servers),
            (BLOCKED, &self.blocked, &old.blocked),
            (TURNS, &self.max_turns, &old.max_turns),
            (ISOLATION, isolation, was_isolated),
            (CHECK, &self.check, &old.check),
            (RETRIES, &self.check_retries, &old.check_retries),
        ] {
            if new.trim() != old {
                out = set_field(&out, keys, new.trim());
            }
        }
        if self.prompt.trim_end() != old.prompt {
            out = set_prompt(&out, &self.prompt);
        }
        out
    }

    pub fn check(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("Give the agent a name.".into());
        }
        if self.name.contains(|c: char| c == ':' || c.is_control()) {
            return Err(
                "The name may not contain a colon, which marks the agents of plugins.".into(),
            );
        }
        if self.description.trim().is_empty() {
            return Err(
                "Describe when to use the agent. Other agents choose by this, and Claude Code \
                 ignores a file without it."
                    .into(),
            );
        }
        let turns = self.max_turns.trim();
        if !turns.is_empty() && !turns.parse::<u32>().is_ok_and(|n| n > 0) {
            return Err("Max turns must be a whole number above 0, or empty.".into());
        }
        let retries = self.check_retries.trim();
        let most = agents::MAX_CHECK_RETRIES;
        if !retries.is_empty() && !retries.parse::<usize>().is_ok_and(|n| n <= most) {
            return Err(format!(
                "Retries must be a whole number from 0 to {most}, or empty."
            ));
        }
        if self.extends.trim() == self.name.trim() {
            return Err("An agent cannot build on itself.".into());
        }
        Ok(())
    }
}

/// Fields in the file that the form does not show.
pub fn other_fields(text: &str) -> Vec<String> {
    let shown = [
        NAME,
        DESCRIPTION,
        MODEL,
        EFFORT,
        PERMISSION,
        TOOLS,
        BLOCKED,
        SERVERS,
        TURNS,
        ISOLATION,
        CONNECTION,
        EXTENDS,
        CHECK,
        RETRIES,
    ];
    agents::parse_frontmatter(text)
        .0
        .into_keys()
        .filter(|k| !shown.iter().any(|keys| keys.contains(&k.as_str())))
        .collect()
}

/// Sets the first of `keys` that is there, or adds the first one. An empty value removes the field.
pub(crate) fn set_field(text: &str, keys: &[&str], value: &str) -> String {
    if value.is_empty() {
        return set_lines(text, keys, "");
    }
    set_lines(text, keys, &format!(" {}", yaml_scalar(value)))
}

/// Like [`set_field`], with everything that follows the colon as it is written in the file.
pub(crate) fn set_lines(text: &str, keys: &[&str], value: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let Some((range, _)) = agents::frontmatter_span(text) else {
        if value.is_empty() {
            return text.into();
        }
        return format!("---{nl}{}:{value}{nl}---{nl}{nl}{text}", keys[0]);
    };
    let mut lines: Vec<&str> = text[range.clone()].split_inclusive('\n').collect();
    let key_of = |line: &str| -> Option<String> {
        if line.starts_with([' ', '\t', '#']) {
            return None;
        }
        Some(line.split_once(':')?.0.trim().to_string())
    };
    let mut kept_key = None;
    let mut at = lines.len();
    let mut i = 0;
    while i < lines.len() {
        let Some(key) = key_of(lines[i]).filter(|k| keys.contains(&k.as_str())) else {
            i += 1;
            continue;
        };
        // What belongs to the field: indented lines, and list items even without indent. Blank lines only in between.
        let mut end = i + 1;
        for (j, l) in lines.iter().enumerate().skip(i + 1) {
            if l.trim().is_empty() {
                continue;
            }
            if !l.starts_with([' ', '\t']) && !l.starts_with("- ") {
                break;
            }
            end = j + 1;
        }
        lines.drain(i..end);
        if kept_key.is_none() {
            kept_key = Some(key);
            at = i;
        }
    }
    let line;
    if !value.is_empty() {
        let key = kept_key.as_deref().unwrap_or(keys[0]);
        line = format!("{key}:{value}{nl}");
        lines.insert(at, &line);
    }
    format!(
        "{}{}{}",
        &text[..range.start],
        lines.concat(),
        &text[range.end..]
    )
}

pub(crate) fn set_prompt(text: &str, prompt: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let head = agents::frontmatter_span(text).map_or("", |(_, body)| &text[..body]);
    let mut prompt = prompt.trim_end().replace("\r\n", "\n");
    if nl == "\r\n" {
        prompt = prompt.replace('\n', nl);
    }
    let gap = if head.is_empty() { "" } else { nl };
    if prompt.is_empty() {
        return head.into();
    }
    format!("{head}{gap}{prompt}{nl}")
}

/// `value` as YAML that reads back as the same text, plain where that is safe.
pub(crate) fn yaml_scalar(value: &str) -> String {
    let plain = value
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || "_/$".contains(c))
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.ends_with(':')
        && !value.contains(|c: char| c.is_control())
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null"
        );
    if plain {
        return value.into();
    }
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The file for a new agent called `name`. Fails rather than using one that is there.
pub fn new_path(place: &Place, config_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = place
        .dir(config_dir)
        .ok_or("A plugin's agents cannot be changed here.")?;
    let mut stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    stem = stem.trim_matches('-').to_string();
    if stem.is_empty() {
        return Err("The name needs at least one letter or digit.".into());
    }
    let path = dir.join(format!("{stem}.md"));
    if path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists.", path.display()));
    }
    Ok(path)
}

pub fn save(place: &Place, cwd: &str, path: &Path, text: &str) -> Result<(), String> {
    crate::trust::write_file(place.is_project(), cwd, path, text)
}

/// Moves the file to the Trash.
pub fn delete(place: &Place, cwd: &str, path: &Path) -> Result<(), String> {
    crate::trust::trash_file(place.is_project(), cwd, path)
}

/// A name like `base` that no agent in `taken` has.
pub fn free_name(base: &str, taken: &[AgentFile]) -> String {
    let free = |n: &str| !taken.iter().any(|f| f.def.name == n);
    if free(base) {
        return base.into();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|n| free(n))
        .unwrap_or_else(|| base.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "\
---
# Made by hand
name: reviewer
description: >
  Reviews code
  for bugs.

tools:
  - Read
  - Grep
color: blue
disallowed-tools: Write
---

Be careful.
";

    #[test]
    fn unchanged_fields_comments_and_unknown_fields_stay_as_they_are() {
        let form = Form::read(DOC);
        assert_eq!(form.description, "Reviews code for bugs.");
        assert_eq!(
            (form.tools.as_str(), form.blocked.as_str()),
            ("Read, Grep", "Write")
        );
        assert_eq!(form.write_into(DOC), DOC);
        assert_eq!(other_fields(DOC), ["color"]);

        let mut changed = form.clone();
        changed.tools = "Read".into();
        changed.blocked = "Edit, Bash(git:*)".into();
        changed.model = "opus".into();
        let out = changed.write_into(DOC);
        assert_eq!(
            out,
            "---\n# Made by hand\nname: reviewer\ndescription: >\n  Reviews code\n  for bugs.\n\ntools: Read\n\
             color: blue\ndisallowed-tools: Edit, Bash(git:*)\nmodel: opus\n---\n\nBe careful.\n"
        );
        assert_eq!(Form::read(&out), changed);

        changed.description.clear();
        changed.tools.clear();
        let out = changed.write_into(&out);
        assert!(!out.contains("description") && !out.contains("tools: Read"));
        assert!(out.contains("color: blue"));
    }

    #[test]
    fn every_value_reads_back_as_it_was_written() {
        for value in [
            "plain words",
            "a: b # c",
            "\"quoted\" and \\ back",
            "two\nlines\n\nand a gap",
            "- dash",
            "true",
            "ends:",
            "[x]",
            "it's",
            "| pipe",
            "ünï",
        ] {
            let form = Form {
                name: "n".into(),
                description: value.into(),
                worktree: true,
                max_turns: "7".into(),
                prompt: "---\nA prompt\n\n---\nwith rules".into(),
                ..Default::default()
            };
            let text = form.write_into("");
            assert_eq!(Form::read(&text), form, "{text}");
            // Again onto itself: nothing moves.
            assert_eq!(form.write_into(&text), text);
        }
    }

    #[test]
    fn windows_line_ends_and_files_without_frontmatter_work() {
        let doc = "---\r\nname: a\r\ndescription: b\r\n---\r\n\r\nHi\r\n";
        let mut form = Form::read(doc);
        form.effort = "high".into();
        form.prompt = "One\nTwo".into();
        let out = form.write_into(doc);
        assert_eq!(
            out,
            "---\r\nname: a\r\ndescription: b\r\neffort: high\r\n---\r\n\r\nOne\r\nTwo\r\n"
        );
        let mut form = Form::read("Just a prompt\n");
        form.name = "x".into();
        assert_eq!(
            form.write_into("Just a prompt\n"),
            "---\nname: x\n---\n\nJust a prompt\n"
        );
    }

    #[test]
    fn the_fields_for_teams_are_written_and_read_by_the_agent_parser() {
        let form = Form {
            name: "coder".into(),
            description: "Codes".into(),
            connection: "codex".into(),
            extends: "base".into(),
            check: "cargo test && echo 'a: b' # all".into(),
            check_retries: "3".into(),
            servers: "docs, pdf".into(),
            ..Default::default()
        };
        assert!(form.check().is_ok());
        let text = form.write_into("");
        assert_eq!(Form::read(&text), form);
        let def = crate::agents::parse_agent_text(&text, Path::new("coder.md"), "user", None);
        let def = def.unwrap();
        assert_eq!(
            (def.connection, def.extends),
            ("codex".into(), "base".into())
        );
        assert_eq!(def.mcp_servers, ["docs", "pdf"]);
        assert_eq!((def.check, def.check_retries), (form.check, Some(3)));
    }

    #[test]
    fn a_form_is_checked_before_it_is_saved() {
        let ok = Form {
            name: "a".into(),
            description: "b".into(),
            ..Default::default()
        };
        assert!(ok.check().is_ok());
        for bad in [
            Form {
                name: " ".into(),
                ..ok.clone()
            },
            Form {
                name: "p:a".into(),
                ..ok.clone()
            },
            Form {
                description: String::new(),
                ..ok.clone()
            },
            Form {
                max_turns: "0".into(),
                ..ok.clone()
            },
            Form {
                max_turns: "x".into(),
                ..ok.clone()
            },
            Form {
                check_retries: "6".into(),
                ..ok.clone()
            },
            Form {
                extends: "a".into(),
                ..ok.clone()
            },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn files_are_listed_with_what_overrides_them_and_edits_keep_the_trust() {
        let root = crate::util::temp_dir("agent-files");
        let (cfg_dir, project) = (root.join("cfg"), root.join("project"));
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let cwd = project.to_string_lossy().into_owned();
        let form = Form {
            name: "helper".into(),
            description: "Helps".into(),
            prompt: "Help.".into(),
            ..Default::default()
        };
        let text = form.write_into("");
        let path = new_path(&Place::User, &cfg_dir, "helper").unwrap();
        save(&Place::User, &cwd, &path, &text).unwrap();
        assert!(new_path(&Place::User, &cfg_dir, "helper").is_err());
        assert!(new_path(&Place::User, &cfg_dir, "../..").is_err());
        assert_eq!(
            new_path(&Place::User, &cfg_dir, "../x").unwrap(),
            cfg_dir.join("agents/x.md")
        );

        let mut cfg = serde_json::json!({});
        let empty = crate::trust::empty_hash(&cwd);
        assert!(empty.is_some());
        let place = places(&cwd)
            .into_iter()
            .find(|p| matches!(p, Place::Project(_)))
            .unwrap();
        let own = new_path(&place, &cfg_dir, "helper").unwrap();
        save(&place, &cwd, &own, &text).unwrap();
        assert!(crate::trust::absorb_own_edits(&mut cfg, &cwd, empty));
        assert!(crate::trust::is_project_trusted(&cfg, &cwd));

        let registry = PluginRegistry::default();
        // The real home may have agents of its own.
        let mine = |trusted| -> Vec<(Place, Status)> {
            list(&cwd, &cfg_dir, &registry, trusted)
                .into_iter()
                .filter(|f| {
                    f.path().starts_with(&root)
                        || f.path().starts_with(root.canonicalize().unwrap())
                })
                .map(|f| (f.place, f.status))
                .collect()
        };
        assert_eq!(
            mine(true),
            [
                (place.clone(), Status::InUse),
                (Place::User, Status::Overridden("Project".into()))
            ]
        );
        assert_eq!(
            mine(false),
            [
                (place.clone(), Status::Untrusted),
                (Place::User, Status::InUse)
            ]
        );

        delete(&place, &cwd, &own).unwrap();
        assert!(!own.exists());
        assert!(crate::trust::absorb_own_edits(&mut cfg, &cwd, None));
        assert_eq!(mine(true), [(Place::User, Status::InUse)]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
