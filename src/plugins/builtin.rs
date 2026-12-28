//! The plugins compiled into the program.
use super::*;

macro_rules! teamwork {
    ($file:literal) => {
        (
            $file,
            include_str!(concat!("../../.feather-code/plugins/teamwork/", $file)),
        )
    };
}

/// The `teamwork` plugin. It has no folder on disk, so its files must not refer to `${CLAUDE_PLUGIN_ROOT}`, and its
/// skill is for the user only (a model would be told to read a SKILL.md that does not exist).
pub(super) fn builtin_plugins() -> Vec<Plugin> {
    let id = "teamwork";
    let root = PathBuf::from("built-in/teamwork");
    let at = |(file, text): (&'static str, &'static str)| (root.join(file), text);
    let manifest: PluginManifest =
        serde_json::from_str(teamwork!(".feather-code/plugin.json").1).unwrap_or_default();
    let agents = [
        teamwork!("agents/challenger.md"),
        teamwork!("agents/implementer.md"),
        teamwork!("agents/interviewer.md"),
        teamwork!("agents/reviewer.md"),
    ];
    let team = at(teamwork!("teams/teamwork.md"));
    let command = at(teamwork!("commands/teamwork.md"));
    let skill = at(teamwork!("skills/teamwork-workflow/SKILL.md"));
    vec![Plugin {
        id: id.to_string(),
        manifest,
        scope: PluginScope::Builtin,
        enabled: true,
        skills: parse_skill_text(skill.1, &skill.0, id, &root)
            .into_iter()
            .collect(),
        commands: parse_command_text(command.1, &command.0, None, id, &root)
            .into_iter()
            .collect(),
        agents: agents
            .into_iter()
            .map(at)
            .filter_map(|(p, t)| parse_agent_text(t, &p, "plugin:teamwork", Some(id)))
            .collect(),
        teams: vec![TeamFile::new(
            teams::Place::Plugin(id.to_string()),
            team.0,
            team.1.to_string(),
        )],
        root,
        ..Default::default()
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    #[test]
    fn bundled_teamwork_plugin_on_disk_is_valid() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let teamwork_root = repo_root.join(".feather-code/plugins/teamwork");
        assert!(teamwork_root.join(".feather-code/plugin.json").is_file());
        assert!(teamwork_root.join("hooks/hooks.json").is_file());

        let plugin = load_plugin(&teamwork_root, PluginScope::Project, true)
            .expect("bundled teamwork plugin should load");
        assert_eq!(plugin.id, "teamwork");
        assert!(
            plugin.warnings.is_empty(),
            "unexpected teamwork plugin warnings: {:?}",
            plugin.warnings
        );

        assert_eq!(plugin.commands.len(), 1);
        assert_eq!(plugin.commands[0].qualified_name, "teamwork:teamwork");

        assert_eq!(plugin.skills.len(), 1);
        assert_eq!(
            plugin.skills[0].qualified_name,
            "teamwork:teamwork-workflow"
        );

        let agent_names: BTreeSet<&str> = plugin.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            agent_names,
            BTreeSet::from(["challenger", "implementer", "interviewer", "reviewer"])
        );
        let interviewer = plugin
            .agents
            .iter()
            .find(|a| a.name == "interviewer")
            .unwrap();
        assert!(
            interviewer.system_prompt.contains("ask_user_interview"),
            "interviewer.md must document ask_user_interview"
        );
        assert!(
            interviewer.system_prompt.contains("--orch-ctl interview"),
            "interviewer.md must document --orch-ctl interview"
        );

        assert_eq!(plugin.teams.len(), 1);
        assert_eq!(plugin.teams[0].slug, "teamwork");
        let team = plugin.teams[0].team.as_ref().unwrap();
        assert_eq!(team.name, "Teamwork");
        assert_eq!(team.members.len(), 4);
        let plan = team.plan(&plugin.agents, Some("teamwork"), &Value::Null);
        for slot in &plan.workers {
            let def = slot.agent_def.as_deref().unwrap();
            assert_eq!(def, format!("teamwork:{}", slot.id));
            assert!(!slot.purpose.is_empty());
        }
        assert!(plan.slot("implementer").unwrap().limit > 1);
        let implementer = plugin.agents.iter().find(|a| a.name == "implementer");
        assert_eq!(implementer.unwrap().isolation, "worktree");

        assert!(interviewer
            .tools
            .iter()
            .any(|t| t == "mcp__feather-orchestrator__ask_user_interview"));

        // It is compiled in, so it works in any folder, and can be turned off.
        let elsewhere = temp_dir("elsewhere");
        let cwd = elsewhere.to_str().unwrap();
        let reg = PluginRegistry::discover(cwd, &json!({}));
        let built_in = reg.plugins.iter().find(|p| p.id == "teamwork").unwrap();
        assert_eq!(built_in.scope, PluginScope::Builtin);
        assert!(built_in.warnings.is_empty(), "{:?}", built_in.warnings);
        assert_eq!(built_in.agents.len(), plugin.agents.len());
        assert_eq!(built_in.commands[0].body, plugin.commands[0].body);
        assert!(reg.teams().iter().any(|t| t.slug == "teamwork"));
        assert!(reg
            .expand_slash_prompt("/teamwork do it")
            .unwrap()
            .text
            .contains("do it"));
        // It costs no prompt text in sessions that do not use it.
        assert!(!reg
            .model_invocable_skills()
            .iter()
            .any(|s| s.plugin_id == "teamwork"));
        let off =
            PluginRegistry::discover(cwd, &json!({"plugins": {"enabled": {"teamwork": false}}}));
        assert!(!off.teams().iter().any(|t| t.slug == "teamwork"));
        let _ = std::fs::remove_dir_all(&elsewhere);
    }
}
