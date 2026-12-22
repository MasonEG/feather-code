//! Finding other backends' plugins, skills and extensions, and staging a copy in the native layout.
use super::*;

/// Scan external backend directories for importable plugins, skills, and extensions.
///
/// `backend_filter`: `Some("claude" | "antigravity" | "gemini" | "codex")` or `None` for all.
pub fn scan_importable(backend_filter: Option<&str>) -> Vec<ImportCandidate> {
    let h = home();
    let installed_dir = user_plugins_dir();
    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    let want = |b: &str| backend_filter.is_none_or(|f| f == b);

    // 1. Claude Code plugins & user kit
    if want("claude") {
        let mut claude_dirs = Vec::new();
        collect_claude_plugin_dirs(&h.join(".claude/plugins/synced"), 2, &mut claude_dirs);
        collect_claude_plugin_dirs(&h.join(".claude/plugins/cache"), 3, &mut claude_dirs);
        claude_dirs.sort();
        for dir in claude_dirs {
            if let Some(cand) = candidate_from_claude_plugin(&dir, &installed_dir) {
                let key = (cand.backend.clone(), sanitize_id(&cand.name));
                if seen.insert(key) {
                    out.push(cand);
                }
            }
        }

        // Virtual user bundle if ~/.claude/{skills,commands,agents} contain files
        let claude_root = h.join(".claude");
        let n_skills = count_skills_in(&claude_root.join("skills"));
        let n_cmds = count_md_files(&claude_root.join("commands"));
        let n_agents = count_md_files(&claude_root.join("agents"));
        if n_skills + n_cmds + n_agents > 0 {
            let name = "claude-user-kit".to_string();
            let already_installed = installed_dir
                .join(sanitize_id(&name))
                .join(".feather-code")
                .join("plugin.json")
                .is_file();
            let mut parts = Vec::new();
            if n_skills > 0 {
                parts.push(format!("{n_skills} skills"));
            }
            if n_cmds > 0 {
                parts.push(format!("{n_cmds} commands"));
            }
            if n_agents > 0 {
                parts.push(format!("{n_agents} agents"));
            }
            if seen.insert(("claude".to_string(), name.clone())) {
                out.push(ImportCandidate {
                    backend: "claude".to_string(),
                    name,
                    version: "1.0.0".to_string(),
                    description: "User skills, commands, and agents from ~/.claude".to_string(),
                    source_path: claude_root,
                    kind: "user-bundle".to_string(),
                    summary: parts.join(", "),
                    already_installed,
                });
            }
        }
    }

    // 2. Antigravity plugins & skills
    if want("antigravity") {
        scan_generic_plugins_dir(
            "antigravity",
            &h.join(".gemini/antigravity/plugins"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
        scan_single_skills_dir(
            "antigravity",
            &h.join(".gemini/antigravity/skills"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
    }

    // 3. Gemini CLI extensions
    if want("gemini") {
        let ext_dir = h.join(".gemini/extensions");
        if let Ok(rd) = std::fs::read_dir(&ext_dir) {
            let mut dirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let fallback = dir
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if fallback.is_empty() {
                    continue;
                }
                let ext_json = std::fs::read_to_string(dir.join("gemini-extension.json"))
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok());
                let name = ext_json
                    .as_ref()
                    .and_then(|v| v.get("name").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or(fallback);
                let version = ext_json
                    .as_ref()
                    .and_then(|v| v.get("version").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let description = ext_json
                    .as_ref()
                    .and_then(|v| v.get("description").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let already_installed = installed_dir
                    .join(sanitize_id(&name))
                    .join(".feather-code")
                    .join("plugin.json")
                    .is_file();
                let summary = summarize_plugin_dir(&dir);
                if seen.insert(("gemini".to_string(), sanitize_id(&name))) {
                    out.push(ImportCandidate {
                        backend: "gemini".to_string(),
                        name,
                        version,
                        description,
                        source_path: dir,
                        kind: "extension".to_string(),
                        summary,
                        already_installed,
                    });
                }
            }
        }
    }

    // 4. Codex plugins & skills
    if want("codex") {
        scan_generic_plugins_dir(
            "codex",
            &h.join(".codex/plugins"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
        scan_single_skills_dir(
            "codex",
            &h.join(".codex/skills"),
            &installed_dir,
            &mut seen,
            &mut out,
        );
    }

    out
}

/// Copy an `ImportCandidate` to a staging folder next to `dest_plugins_dir`.
pub fn stage_candidate(
    cand: &ImportCandidate,
    dest_plugins_dir: &Path,
) -> Result<StagedPlugin, String> {
    let id = sanitize_id(&cand.name);
    if id.is_empty() {
        return Err("candidate has empty name".to_string());
    }
    let dest = dest_plugins_dir.join(&id);
    refuse_existing(&dest)?;
    let guard = TempDirGuard::beside(dest_plugins_dir)?;
    let target = guard.path.clone();
    let mut links = 0;
    let meta_dir = target.join(".feather-code");
    std::fs::create_dir_all(&meta_dir)
        .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;

    // Build .feather-code/plugin.json from source manifest or synthesized metadata
    let manifest_val = build_imported_manifest(cand, &id);
    let manifest_json = serde_json::to_string_pretty(&manifest_val)
        .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
    std::fs::write(meta_dir.join("plugin.json"), manifest_json)
        .map_err(|e| format!("failed to write plugin.json: {e}"))?;

    if cand.kind == "skill" {
        // Single-skill import: copy into skills/<id>/
        let dest_skill = target.join("skills").join(&id);
        copy_dir_recursive(&cand.source_path, &dest_skill, &mut links)?;
    } else {
        // Copy standard component directories & .mcp.json if present
        for sub in ["skills", "commands", "agents", "hooks", "schemas"] {
            let src = cand.source_path.join(sub);
            if src.is_symlink() {
                links += 1;
            } else if src.is_dir() {
                copy_dir_recursive(&src, &target.join(sub), &mut links)?;
            }
        }
        let src_mcp = cand.source_path.join(".mcp.json");
        if src_mcp.is_file() && !src_mcp.is_symlink() {
            std::fs::copy(&src_mcp, target.join(".mcp.json"))
                .map_err(|e| format!("failed to copy .mcp.json: {e}"))?;
        } else if let Ok(raw) =
            std::fs::read_to_string(cand.source_path.join("gemini-extension.json"))
        {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(mcp) = v.get("mcpServers").filter(|m| m.is_object()) {
                    let wrapped = json!({ "mcpServers": mcp });
                    let _ = std::fs::write(
                        target.join(".mcp.json"),
                        serde_json::to_string_pretty(&wrapped).unwrap_or_default(),
                    );
                }
            }
        }
    }

    let notes = match links {
        0 => Vec::new(),
        n => vec![format!("{n} symbolic links were not copied")],
    };
    StagedPlugin::new(guard, dest, notes)
}

fn collect_claude_plugin_dirs(base: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !base.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(base) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() {
            continue;
        }
        if p.join(".claude-plugin").join("plugin.json").is_file() {
            out.push(p);
        } else {
            collect_claude_plugin_dirs(&p, max_depth - 1, out);
        }
    }
}

fn candidate_from_claude_plugin(dir: &Path, installed_dir: &Path) -> Option<ImportCandidate> {
    let raw = std::fs::read_to_string(dir.join(".claude-plugin").join("plugin.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let fallback = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(fallback);
    if name.is_empty() {
        return None;
    }
    let version = v
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let description = v
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let already_installed = installed_dir
        .join(sanitize_id(&name))
        .join(".feather-code")
        .join("plugin.json")
        .is_file();
    let summary = summarize_plugin_dir(dir);
    Some(ImportCandidate {
        backend: "claude".to_string(),
        name,
        version,
        description,
        source_path: dir.to_path_buf(),
        kind: "plugin".to_string(),
        summary,
        already_installed,
    })
}

fn scan_generic_plugins_dir(
    backend: &str,
    dir: &Path,
    installed_dir: &Path,
    seen: &mut BTreeSet<(String, String)>,
    out: &mut Vec<ImportCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for p in dirs {
        let fallback = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fallback.is_empty() {
            continue;
        }
        let meta = [
            p.join(".feather-code/plugin.json"),
            p.join(".claude-plugin/plugin.json"),
            p.join("plugin.json"),
        ]
        .into_iter()
        .find_map(|m| std::fs::read_to_string(m).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let name = meta
            .as_ref()
            .and_then(|v| v.get("name").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or(fallback);
        let version = meta
            .as_ref()
            .and_then(|v| v.get("version").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let description = meta
            .as_ref()
            .and_then(|v| v.get("description").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        let already_installed = installed_dir
            .join(sanitize_id(&name))
            .join(".feather-code")
            .join("plugin.json")
            .is_file();
        let summary = summarize_plugin_dir(&p);
        if seen.insert((backend.to_string(), sanitize_id(&name))) {
            out.push(ImportCandidate {
                backend: backend.to_string(),
                name,
                version,
                description,
                source_path: p,
                kind: "plugin".to_string(),
                summary,
                already_installed,
            });
        }
    }
}

fn scan_single_skills_dir(
    backend: &str,
    dir: &Path,
    installed_dir: &Path,
    seen: &mut BTreeSet<(String, String)>,
    out: &mut Vec<ImportCandidate>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
        .collect();
    dirs.sort();
    for p in dirs {
        let fallback = p
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fallback.is_empty() {
            continue;
        }
        let fm = std::fs::read_to_string(p.join("SKILL.md"))
            .ok()
            .map(|t| parse_frontmatter(&t).0)
            .unwrap_or_default();
        let name = fm
            .get("name")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or(fallback);
        let description = fm.get("description").cloned().unwrap_or_default();
        let already_installed = installed_dir
            .join(sanitize_id(&name))
            .join(".feather-code")
            .join("plugin.json")
            .is_file();
        if seen.insert((backend.to_string(), sanitize_id(&name))) {
            out.push(ImportCandidate {
                backend: backend.to_string(),
                name,
                version: "1.0.0".to_string(),
                description,
                source_path: p,
                kind: "skill".to_string(),
                summary: "1 skill".to_string(),
                already_installed,
            });
        }
    }
}

fn count_skills_in(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| e.path().is_dir() && e.path().join("SKILL.md").is_file())
        .count()
}

fn count_md_files(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_file() && p.extension().is_some_and(|x| x == "md") {
            count += 1;
        } else if p.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&p) {
                count += sub
                    .flatten()
                    .filter(|se| {
                        se.path().is_file() && se.path().extension().is_some_and(|x| x == "md")
                    })
                    .count();
            }
        }
    }
    count
}

fn summarize_plugin_dir(dir: &Path) -> String {
    let mut parts = Vec::new();
    let s = count_skills_in(&dir.join("skills"));
    if s > 0 {
        parts.push(format!("{s} skills"));
    }
    let c = count_md_files(&dir.join("commands"));
    if c > 0 {
        parts.push(format!("{c} commands"));
    }
    let a = count_md_files(&dir.join("agents"));
    if a > 0 {
        parts.push(format!("{a} agents"));
    }
    if dir.join("hooks/hooks.json").is_file() {
        parts.push("hooks".to_string());
    }
    if dir.join(".mcp.json").is_file() {
        parts.push("mcp".to_string());
    }
    parts.join(", ")
}

fn build_imported_manifest(cand: &ImportCandidate, id: &str) -> Value {
    let source_manifest = [
        cand.source_path.join(".claude-plugin/plugin.json"),
        cand.source_path.join(".feather-code/plugin.json"),
        cand.source_path.join("gemini-extension.json"),
        cand.source_path.join("plugin.json"),
    ]
    .into_iter()
    .find_map(|p| std::fs::read_to_string(p).ok())
    .and_then(|t| serde_json::from_str::<Value>(&t).ok());

    let mut map = Map::new();
    map.insert("name".into(), json!(id));
    let version = source_manifest
        .as_ref()
        .and_then(|v| v.get("version").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(if cand.version.is_empty() {
            "1.0.0"
        } else {
            cand.version.as_str()
        });
    map.insert("version".into(), json!(version));

    let description = source_manifest
        .as_ref()
        .and_then(|v| v.get("description").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .unwrap_or(cand.description.as_str());
    if !description.is_empty() {
        map.insert("description".into(), json!(description));
    }

    if let Some(src) = source_manifest.as_ref().and_then(Value::as_object) {
        for key in [
            "author",
            "license",
            "homepage",
            "repository",
            "skills",
            "commands",
            "agents",
            "hooks",
            "mcpServers",
            "schemas",
        ] {
            if let Some(v) = src.get(key) {
                map.insert(key.to_string(), v.clone());
            }
        }
    }

    Value::Object(map)
}

/// Copies regular files only. Symlinks are counted in `links` and left out: they could lead anywhere.
fn copy_dir_recursive(src: &Path, dst: &Path, links: &mut usize) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("failed to create {}: {e}", dst.display()))?;
    let rd =
        std::fs::read_dir(src).map_err(|e| format!("failed to read {}: {e}", src.display()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            *links += 1;
        } else if kind.is_dir() {
            copy_dir_recursive(&p, &target, links)?;
        } else if kind.is_file() {
            std::fs::copy(&p, &target).map_err(|e| {
                format!(
                    "failed to copy {} -> {}: {e}",
                    p.display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    #[test]
    fn import_claude_plugin_into_native_layout() {
        let base = temp_dir("import");
        let src = base.join("claude-src");
        let dest = base.join("native-plugins");

        write_file(
            &src.join(".claude-plugin/plugin.json"),
            r#"{"name": "my-claude-ext", "version": "0.9.0", "description": "Imported from Claude"}"#,
        );
        write_file(
            &src.join("skills/helper/SKILL.md"),
            "---\nname: helper\ndescription: Helps out\n---\nUse ${CLAUDE_PLUGIN_ROOT}/data.txt",
        );
        write_file(&src.join("skills/helper/data.txt"), "reference data");
        write_file(
            &src.join("commands/hello.md"),
            "---\ndescription: Say hi\n---\nHello $ARGUMENTS",
        );
        write_file(
            &src.join(".mcp.json"),
            r#"{"mcpServers": {"ext-mcp": {"command": "${CLAUDE_PLUGIN_ROOT}/srv"}}}"#,
        );

        let cand = ImportCandidate {
            backend: "claude".to_string(),
            name: "my-claude-ext".to_string(),
            version: "0.9.0".to_string(),
            description: "Imported from Claude".to_string(),
            source_path: src.clone(),
            kind: "plugin".to_string(),
            summary: "1 skills, 1 commands, mcp".to_string(),
            already_installed: false,
        };

        std::fs::write(base.join("secret"), "s").unwrap();
        std::os::unix::fs::symlink(base.join("secret"), src.join("skills/helper/link")).unwrap();
        let staged = stage_candidate(&cand, &dest).unwrap();
        assert!(!dest.join("my-claude-ext").exists());
        assert!(staged.review_text().contains("ext-mcp"));
        assert!(
            staged.notes.iter().any(|n| n.contains("link")),
            "{:?}",
            staged.notes
        );
        let installed = staged.install().unwrap();
        assert!(installed
            .join("skills/helper/link")
            .symlink_metadata()
            .is_err());
        assert!(stage_candidate(&cand, &dest).is_err());
        assert!(installed.join(".feather-code/plugin.json").is_file());
        assert!(installed.join("skills/helper/data.txt").is_file());

        let loaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(loaded.id, "my-claude-ext");
        assert_eq!(loaded.manifest.version, "0.9.0");
        assert_eq!(loaded.skills.len(), 1);
        assert_eq!(loaded.commands.len(), 1);
        assert_eq!(loaded.mcp_servers.len(), 1);
        assert!(loaded.skills[0]
            .body
            .contains(installed.canonicalize().unwrap().to_string_lossy().as_ref()));

        let _ = std::fs::remove_dir_all(&base);
    }
}
