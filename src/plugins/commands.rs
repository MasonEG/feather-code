//! Expanding slash commands and skills into prompt text, and the skill catalog.
use super::*;

impl PluginRegistry {
    /// Expands the plugin commands and skills of a message. One at its start takes the rest as its arguments and
    /// becomes the prompt. Others, or several, leave the message as it is and add their instructions to it.
    pub fn expand_slash_prompt(&self, raw: &str) -> Option<ExpandedPrompt> {
        let raw = raw.trim();
        let used = crate::links::commands(raw, |name| self.find_slash(name));
        let first = used.first()?;
        let leads = first.0.start == 0;
        if leads && used.len() == 1 {
            return Some(self.expand_slash(first.1, raw[first.0.end..].trim(), true));
        }
        let mut notes: Vec<String> = Vec::new();
        let mut instructions =
            String::from("The message uses these commands. Follow their instructions for it:");
        let mut model_hint = None;
        for (i, (range, target)) in used.iter().enumerate() {
            let next = used.get(i + 1).map_or(raw.len(), |n| n.0.start);
            let one = self.expand_slash(*target, raw[range.end..next].trim(), false);
            if notes.contains(&one.display_note) {
                continue;
            }
            instructions.push_str(&format!(
                "\n\n<command name=\"{}\">\n{}\n</command>",
                one.display_note,
                one.text.trim()
            ));
            model_hint = model_hint.or(one.model_hint);
            notes.push(one.display_note);
        }
        // A command of the agent itself works only at the very start, and one it does not know is an error there.
        let text = if raw.starts_with('/') && !leads {
            format!("{raw}\n\n{instructions}")
        } else {
            format!("{instructions}\n\nThe message:\n{raw}")
        };
        Some(ExpandedPrompt {
            text,
            display_note: notes.join(" "),
            model_hint,
        })
    }

    /// The body of a command with its arguments, which go below it if it has no place for them and `append` is set.
    fn expand_slash(
        &self,
        target: SlashTarget<'_>,
        args_str: &str,
        append: bool,
    ) -> ExpandedPrompt {
        let (plugin_id, qualified_name, body, model) = match target {
            SlashTarget::Command(c) => (
                c.plugin_id.as_str(),
                c.qualified_name.as_str(),
                c.body.as_str(),
                c.model.as_str(),
            ),
            SlashTarget::Skill(s) => (
                s.plugin_id.as_str(),
                s.qualified_name.as_str(),
                s.body.as_str(),
                s.model.as_str(),
            ),
        };

        let plugin_root = self
            .enabled_plugins()
            .into_iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.root.as_path());

        let positional: Vec<String> = if args_str.is_empty() {
            Vec::new()
        } else {
            shell_words::split(args_str)
                .unwrap_or_else(|_| args_str.split_whitespace().map(String::from).collect())
        };

        let has_arguments = body.contains("$ARGUMENTS");
        let (mut text, used_positional) = substitute_positional_args(body, &positional);
        if has_arguments {
            text = text.replace("$ARGUMENTS", args_str);
        }
        if let Some(root) = plugin_root {
            text = expand_plugin_vars(&text, root);
        }
        if append && !has_arguments && !used_positional && !args_str.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("User arguments: ");
            text.push_str(args_str);
        }

        ExpandedPrompt {
            text,
            display_note: format!("/{qualified_name}"),
            model_hint: if model.trim().is_empty() {
                None
            } else {
                Some(model.trim().to_string())
            },
        }
    }

    /// Format a compact `<available_skills>` summary of enabled model-invocable skills
    /// for turn-1 context injection across backends.
    pub fn format_skill_catalog(&self) -> Option<String> {
        let skills = self.model_invocable_skills();
        if skills.is_empty() {
            return None;
        }
        let mut out = String::from(
            "<available_skills>\nThe following plugin skills are available. Read the skill's SKILL.md when relevant:\n",
        );
        for s in skills {
            let desc = s.description.replace('\n', " ");
            out.push_str(&format!(
                "- {}: {} (file: {})\n",
                s.qualified_name,
                desc.trim(),
                s.path.display()
            ));
        }
        out.push_str("</available_skills>");
        Some(out)
    }
}

/// Replace `$1`..`$9` in `body` with corresponding positional args (empty string if out of bounds).
/// Returns `(result, any_positional_replaced)`.
fn substitute_positional_args(body: &str, args: &[String]) -> (String, bool) {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    let mut used = false;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            let d = bytes[i + 1];
            if (b'1'..=b'9').contains(&d) {
                let next_is_digit = i + 2 < bytes.len() && bytes[i + 2].is_ascii_digit();
                if !next_is_digit {
                    let idx = (d - b'1') as usize;
                    if let Some(arg) = args.get(idx) {
                        out.push_str(arg);
                    }
                    used = true;
                    i += 2;
                    continue;
                }
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, used)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    #[test]
    fn slash_command_and_skill_expansion() {
        let root = temp_dir("expand");
        write_file(
            &root.join(".feather-code/plugin.json"),
            r#"{"name": "kit", "version": "1.0.0"}"#,
        );
        write_file(
            &root.join("commands/diff.md"),
            "---\nmodel: sonnet\n---\nCompare $1 against $2.",
        );
        write_file(
            &root.join("commands/explain.md"),
            "---\ndescription: Explain code\n---\nExplain: $ARGUMENTS",
        );
        write_file(
            &root.join("skills/summarize/SKILL.md"),
            "---\nname: summarize\ndescription: Summarize files\n---\nSummarize the target.",
        );

        let p = load_plugin(&root, PluginScope::User, true).unwrap();
        let reg = PluginRegistry {
            plugins: vec![p],
            ..Default::default()
        };

        // Positional args with quoted argument
        let exp1 = reg
            .expand_slash_prompt("/kit:diff \"src/a b.rs\" src/c.rs")
            .unwrap();
        assert_eq!(exp1.text, "Compare src/a b.rs against src/c.rs.");
        assert_eq!(exp1.display_note, "/kit:diff");
        assert_eq!(exp1.model_hint.as_deref(), Some("sonnet"));

        // $ARGUMENTS substitution via unambiguous short name
        let exp2 = reg
            .expand_slash_prompt("/explain src/main.rs --brief")
            .unwrap();
        assert_eq!(exp2.text, "Explain: src/main.rs --brief");

        // Skill without $ARGUMENTS appends User arguments
        let exp3 = reg.expand_slash_prompt("/summarize README.md").unwrap();
        assert_eq!(
            exp3.text,
            "Summarize the target.\n\nUser arguments: README.md"
        );

        // Several, or one inside a sentence, keep the message and add what each of them says.
        let many = "/explain a.rs then /kit:summarize, and /explain b.rs";
        let exp4 = reg.expand_slash_prompt(many).unwrap();
        assert_eq!(exp4.display_note, "/kit:explain /kit:summarize");
        assert!(exp4.text.starts_with("The message uses these commands."));
        assert!(exp4.text.contains("Explain: a.rs then"));
        assert!(exp4.text.contains("Summarize the target.\n</command>"));
        assert!(exp4.text.ends_with(many));
        let inside = reg.expand_slash_prompt("please /summarize it").unwrap();
        assert!(inside.text.ends_with("please /summarize it"));
        // A command of the agent stays first.
        let own = reg.expand_slash_prompt("/review and /summarize").unwrap();
        assert!(own.text.starts_with("/review and /summarize\n\n"));
        assert!(reg.expand_slash_prompt("see /etc/hosts").is_none());

        // Skill catalog contains model-invocable skill
        let catalog = reg.format_skill_catalog().unwrap();
        assert!(catalog.contains("<available_skills>"));
        assert!(catalog.contains("kit:summarize"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
