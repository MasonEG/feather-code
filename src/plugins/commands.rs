//! Expanding slash commands and skills into prompt text, and the skill catalog.
use super::*;

impl PluginRegistry {
    /// Expand a leading `/token [args...]` prompt if it matches an enabled command or skill.
    pub fn expand_slash_prompt(&self, raw: &str) -> Option<ExpandedPrompt> {
        let trimmed = raw.trim_start();
        let after_slash = trimmed.strip_prefix('/')?;
        let mut split_idx = after_slash.len();
        for (i, ch) in after_slash.char_indices() {
            if ch.is_whitespace() {
                split_idx = i;
                break;
            }
        }
        let token = &after_slash[..split_idx];
        if token.is_empty() {
            return None;
        }
        let args_str = after_slash[split_idx..].trim();

        let target = self.find_slash(token)?;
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
        if !has_arguments && !used_positional && !args_str.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str("User arguments: ");
            text.push_str(args_str);
        }

        Some(ExpandedPrompt {
            text,
            display_note: format!("/{qualified_name}"),
            model_hint: if model.trim().is_empty() {
                None
            } else {
                Some(model.trim().to_string())
            },
        })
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

        // Skill catalog contains model-invocable skill
        let catalog = reg.format_skill_catalog().unwrap();
        assert!(catalog.contains("<available_skills>"));
        assert!(catalog.contains("kit:summarize"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
