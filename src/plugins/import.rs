//! Finding other backends' plugins, skills and extensions, and staging a copy in the native layout.
use super::*;

/// Scan external backend directories for importable plugins, skills, and extensions.
///
/// `backend_filter`: `Some("claude" | "antigravity" | "codex")` or `None` for all.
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

    // 3. Codex plugins & skills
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

/// Scan an arbitrary local folder for importable plugins, skills, and extensions.
///
/// Auto-detects Claude Code plugins (`.claude-plugin/plugin.json`), Antigravity extensions
/// (`gemini-extension.json`, `antigravity/{plugins,skills}`), Codex plugins and skills
/// (`codex/{plugins,skills}`, `plugin.json`), feather-code plugins (`.feather-code/plugin.json`),
/// standalone skills (`SKILL.md`), and user-bundle roots (`skills/`, `commands/`, `agents/`,
/// `hooks/`, `.mcp.json`, `schemas/`), including nested layouts up to depth 3.
pub fn scan_importable_from_folder(folder: &Path) -> Vec<ImportCandidate> {
    scan_importable_from_folder_in(folder, &user_plugins_dir())
}

fn scan_importable_from_folder_in(folder: &Path, installed_dir: &Path) -> Vec<ImportCandidate> {
    if !folder.is_dir() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let root_name = folder
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let root_rel = PathBuf::from(&root_name);

    // 1. Check if `folder` itself is a single plugin, extension, or standalone skill.
    if let Some(cand) = detect_single_dir(folder, &root_rel, installed_dir) {
        push_unique(&mut out, &mut seen, cand);
        return out;
    }

    // 2. Check if `folder` itself is a user-bundle root (has direct component dirs or `.mcp.json`).
    let is_user_bundle =
        if let Some(cand) = candidate_from_user_bundle(folder, &root_rel, installed_dir) {
            push_unique(&mut out, &mut seen, cand);
            true
        } else {
            false
        };

    // 3. Scan nested directories up to depth 3.
    scan_nested_folder(
        folder,
        &root_rel,
        1,
        3,
        is_user_bundle,
        installed_dir,
        &mut seen,
        &mut out,
    );

    out
}

fn push_unique(
    out: &mut Vec<ImportCandidate>,
    seen: &mut BTreeSet<(String, String)>,
    cand: ImportCandidate,
) {
    let key = (cand.backend.clone(), sanitize_id(&cand.name));
    if !key.1.is_empty() && seen.insert(key) {
        out.push(cand);
    }
}

fn detect_single_dir(dir: &Path, rel_path: &Path, installed_dir: &Path) -> Option<ImportCandidate> {
    if dir.join(".claude-plugin").join("plugin.json").is_file() {
        return candidate_from_claude_plugin(dir, installed_dir);
    }
    let gemini_manifest = dir.join("gemini-extension.json");
    if gemini_manifest.is_file() {
        return candidate_from_manifest_file(
            dir,
            &gemini_manifest,
            "antigravity".to_string(),
            installed_dir,
        );
    }
    let feather_manifest = dir.join(".feather-code").join("plugin.json");
    if feather_manifest.is_file() {
        let meta = read_json_file(&feather_manifest);
        let backend = detect_backend(rel_path, meta.as_ref(), "folder");
        return candidate_from_manifest_file(dir, &feather_manifest, backend, installed_dir);
    }
    let generic_manifest = dir.join("plugin.json");
    if generic_manifest.is_file() {
        let meta = read_json_file(&generic_manifest);
        let backend = detect_backend(rel_path, meta.as_ref(), "folder");
        return candidate_from_manifest_file(dir, &generic_manifest, backend, installed_dir);
    }
    if dir.join("SKILL.md").is_file() {
        let backend = detect_backend(rel_path, None, "local");
        return candidate_from_skill_dir(dir, backend, installed_dir);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn scan_nested_folder(
    dir: &Path,
    rel_path: &Path,
    depth: usize,
    max_depth: usize,
    root_is_user_bundle: bool,
    installed_dir: &Path,
    seen: &mut BTreeSet<(String, String)>,
    out: &mut Vec<ImportCandidate>,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        subdirs.push(entry.path());
    }
    subdirs.sort();

    for sub in subdirs {
        let Some(name_os) = sub.file_name() else {
            continue;
        };
        let name = name_os.to_string_lossy();
        if matches!(name.as_ref(), ".git" | "node_modules" | "target") {
            continue;
        }
        // If the scan root was already captured as a user-bundle, skip its direct component folders
        // so its skills/commands/agents are not duplicated as separate standalone candidates.
        if depth == 1
            && root_is_user_bundle
            && matches!(
                name.as_ref(),
                "skills" | "commands" | "agents" | "hooks" | "schemas"
            )
        {
            continue;
        }

        let child_rel = rel_path.join(name_os);

        // Single plugin, extension, or standalone skill: do not recurse inside it.
        if let Some(cand) = detect_single_dir(&sub, &child_rel, installed_dir) {
            push_unique(out, seen, cand);
            continue;
        }

        // Known backend plugin containers (`codex/plugins/*`, `antigravity/plugins/*`) may hold
        // plugin folders with or without a manifest file.
        if name.eq_ignore_ascii_case("plugins") && depth < max_depth {
            if let Some(parent_backend) = dir
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .and_then(|p| match p.as_str() {
                    "codex" | ".codex" => Some("codex"),
                    "antigravity" | ".gemini" => Some("antigravity"),
                    _ => None,
                })
            {
                scan_generic_plugins_dir(parent_backend, &sub, installed_dir, seen, out);
                continue;
            }
        }

        if depth < max_depth {
            scan_nested_folder(
                &sub,
                &child_rel,
                depth + 1,
                max_depth,
                root_is_user_bundle,
                installed_dir,
                seen,
                out,
            );
        }
    }
}

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn has_token(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.eq_ignore_ascii_case(needle))
}

fn detect_backend_from_str(s: &str) -> Option<&'static str> {
    let lower = s.to_ascii_lowercase();
    if lower == ".codex" || has_token(&lower, "codex") {
        return Some("codex");
    }
    if lower == ".gemini"
        || has_token(&lower, "antigravity")
        || has_token(&lower, "gemini")
        || has_token(&lower, "agy")
    {
        return Some("antigravity");
    }
    if lower == ".claude" || lower == ".claude-plugin" || has_token(&lower, "claude") {
        return Some("claude");
    }
    None
}

fn detect_backend(rel_path: &Path, manifest: Option<&Value>, default_backend: &str) -> String {
    // 1. Closest matching path component (leaf to root of the scanned folder).
    for comp in rel_path.components().rev() {
        if let Component::Normal(os) = comp {
            if let Some(b) = detect_backend_from_str(&os.to_string_lossy()) {
                return b.to_string();
            }
        }
    }
    // 2. Manifest hints (explicit backend, name, repository, homepage).
    if let Some(v) = manifest {
        for key in ["backend", "name", "repository", "homepage", "description"] {
            if let Some(s) = v.get(key).and_then(Value::as_str) {
                if let Some(b) = detect_backend_from_str(s) {
                    return b.to_string();
                }
            }
        }
    }
    default_backend.to_string()
}

fn candidate_from_manifest_file(
    dir: &Path,
    manifest_path: &Path,
    backend: String,
    installed_dir: &Path,
) -> Option<ImportCandidate> {
    let v = read_json_file(manifest_path)?;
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
        backend,
        name,
        version,
        description,
        source_path: dir.to_path_buf(),
        kind: "plugin".to_string(),
        summary,
        already_installed,
    })
}

fn candidate_from_skill_dir(
    dir: &Path,
    backend: String,
    installed_dir: &Path,
) -> Option<ImportCandidate> {
    let skill_md = dir.join("SKILL.md");
    if !skill_md.is_file() {
        return None;
    }
    let fallback = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let fm = std::fs::read_to_string(skill_md)
        .ok()
        .map(|t| parse_frontmatter(&t).0)
        .unwrap_or_default();
    let name = fm
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or(fallback);
    if name.is_empty() {
        return None;
    }
    let description = fm.get("description").cloned().unwrap_or_default();
    let already_installed = installed_dir
        .join(sanitize_id(&name))
        .join(".feather-code")
        .join("plugin.json")
        .is_file();
    Some(ImportCandidate {
        backend,
        name,
        version: "1.0.0".to_string(),
        description,
        source_path: dir.to_path_buf(),
        kind: "skill".to_string(),
        summary: "1 skill".to_string(),
        already_installed,
    })
}

fn candidate_from_user_bundle(
    dir: &Path,
    rel_path: &Path,
    installed_dir: &Path,
) -> Option<ImportCandidate> {
    let n_skills = count_skills_in(&dir.join("skills"));
    let n_cmds = count_md_files(&dir.join("commands"));
    let n_agents = count_md_files(&dir.join("agents"));
    let has_hooks = dir.join("hooks").join("hooks.json").is_file();
    let has_mcp = dir.join(".mcp.json").is_file();
    let n_schemas = count_json_files(&dir.join("schemas"));

    if n_skills + n_cmds + n_agents + n_schemas == 0 && !has_hooks && !has_mcp {
        return None;
    }

    let backend = detect_backend(rel_path, None, "local");
    let raw_folder = dir
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match raw_folder.to_ascii_lowercase().as_str() {
        ".claude" => "claude-user-kit".to_string(),
        ".codex" => "codex-user-kit".to_string(),
        ".gemini" | "antigravity" => "antigravity-user-kit".to_string(),
        _ => {
            let trimmed = raw_folder.trim_start_matches('.');
            if trimmed.is_empty() {
                "local-bundle".to_string()
            } else {
                trimmed.to_string()
            }
        }
    };
    let already_installed = installed_dir
        .join(sanitize_id(&name))
        .join(".feather-code")
        .join("plugin.json")
        .is_file();
    let summary = summarize_plugin_dir(dir);
    Some(ImportCandidate {
        backend,
        name,
        version: "1.0.0".to_string(),
        description: format!("Imported bundle from {raw_folder}"),
        source_path: dir.to_path_buf(),
        kind: "user-bundle".to_string(),
        summary,
        already_installed,
    })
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

    let mut wrote_mcp_from_gemini = false;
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
                    std::fs::write(
                        target.join(".mcp.json"),
                        serde_json::to_string_pretty(&wrapped).unwrap_or_default(),
                    )
                    .map_err(|e| format!("failed to write .mcp.json: {e}"))?;
                    wrote_mcp_from_gemini = true;
                }
            }
        }
    }

    // Build .feather-code/plugin.json from source manifest or synthesized metadata
    let manifest_val = build_imported_manifest(cand, &id, wrote_mcp_from_gemini);
    let manifest_json = serde_json::to_string_pretty(&manifest_val)
        .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
    std::fs::write(meta_dir.join("plugin.json"), manifest_json)
        .map_err(|e| format!("failed to write plugin.json: {e}"))?;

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
            p.join("gemini-extension.json"),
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

fn count_json_files(dir: &Path) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            let p = e.path();
            p.is_file() && p.extension().is_some_and(|x| x == "json")
        })
        .count()
}

fn gemini_extension_has_mcp(dir: &Path) -> bool {
    let Some(v) = read_json_file(&dir.join("gemini-extension.json")) else {
        return false;
    };
    v.get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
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
    if dir.join(".mcp.json").is_file() || gemini_extension_has_mcp(dir) {
        parts.push("mcp".to_string());
    }
    let sch = count_json_files(&dir.join("schemas"));
    if sch > 0 {
        parts.push(format!("{sch} schemas"));
    }
    parts.join(", ")
}

fn build_imported_manifest(cand: &ImportCandidate, id: &str, skip_mcp_servers: bool) -> Value {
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
            if skip_mcp_servers && key == "mcpServers" {
                continue;
            }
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

    #[test]
    fn scan_folder_single_claude_plugin_and_stage() {
        let base = temp_dir("scan_claude");
        let plugin_dir = base.join("my-claude-plugin");
        let installed_dir = base.join("installed");
        std::fs::create_dir_all(&installed_dir).unwrap();

        write_file(
            &plugin_dir.join(".claude-plugin/plugin.json"),
            r#"{"name": "claude-kit", "version": "1.2.3", "description": "Claude toolkit"}"#,
        );
        write_file(
            &plugin_dir.join("skills/lint/SKILL.md"),
            "---\nname: lint\ndescription: Run linter\n---\nLint all files",
        );

        let cands = scan_importable_from_folder_in(&plugin_dir, &installed_dir);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].backend, "claude");
        assert_eq!(cands[0].kind, "plugin");
        assert_eq!(cands[0].name, "claude-kit");
        assert_eq!(cands[0].version, "1.2.3");
        assert!(!cands[0].already_installed);

        let staged = stage_candidate(&cands[0], &installed_dir).unwrap();
        let dest = staged.install().unwrap();
        let loaded = load_plugin(&dest, PluginScope::User, true).unwrap();
        assert_eq!(loaded.id, "claude-kit");
        assert_eq!(loaded.skills.len(), 1);

        // Re-scanning now marks it as already_installed.
        let cands2 = scan_importable_from_folder_in(&plugin_dir, &installed_dir);
        assert_eq!(cands2.len(), 1);
        assert!(cands2[0].already_installed);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_folder_antigravity_extension_with_mcp_and_stage() {
        let base = temp_dir("scan_agy");
        let ext_dir = base.join("my-agy-ext");
        let installed_dir = base.join("installed");
        std::fs::create_dir_all(&installed_dir).unwrap();

        write_file(
            &ext_dir.join("gemini-extension.json"),
            r#"{
                "name": "agy-tools",
                "version": "2.0.0",
                "description": "Antigravity tools",
                "mcpServers": {
                    "agy-srv": { "command": "node", "args": ["server.js"] }
                }
            }"#,
        );
        write_file(
            &ext_dir.join("skills/search/SKILL.md"),
            "---\nname: search\ndescription: Search docs\n---\nSearch",
        );

        let cands = scan_importable_from_folder_in(&ext_dir, &installed_dir);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].backend, "antigravity");
        assert_eq!(cands[0].kind, "plugin");
        assert_eq!(cands[0].name, "agy-tools");
        assert!(cands[0].summary.contains("mcp"), "{}", cands[0].summary);

        let staged = stage_candidate(&cands[0], &installed_dir).unwrap();
        let dest = staged.install().unwrap();
        assert!(dest.join(".mcp.json").is_file());
        assert!(dest.join(".feather-code/plugin.json").is_file());

        let loaded = load_plugin(&dest, PluginScope::User, true).unwrap();
        assert_eq!(loaded.id, "agy-tools");
        assert_eq!(loaded.skills.len(), 1);
        // Must not duplicate MCP server between .mcp.json and plugin.json.
        assert_eq!(loaded.mcp_servers.len(), 1);
        assert_eq!(loaded.mcp_servers[0].name, "agy-srv");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_folder_codex_plugin_and_standalone_skill() {
        let base = temp_dir("scan_codex_skill");
        let installed_dir = base.join("installed");
        std::fs::create_dir_all(&installed_dir).unwrap();

        // Single Codex plugin folder
        let codex_plug = base.join("codex-helper");
        write_file(
            &codex_plug.join("plugin.json"),
            r#"{"name": "codex-helper", "version": "0.5.0", "description": "Codex workflow"}"#,
        );
        write_file(
            &codex_plug.join("commands/fix.md"),
            "---\ndescription: Fix issues\n---\nFix $ARGUMENTS",
        );

        let cands = scan_importable_from_folder_in(&codex_plug, &installed_dir);
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].backend, "codex");
        assert_eq!(cands[0].kind, "plugin");
        assert_eq!(cands[0].name, "codex-helper");

        let dest = stage_candidate(&cands[0], &installed_dir)
            .unwrap()
            .install()
            .unwrap();
        let loaded = load_plugin(&dest, PluginScope::User, true).unwrap();
        assert_eq!(loaded.commands.len(), 1);

        // Single standalone skill folder
        let skill_dir = base.join("solo-skill");
        write_file(
            &skill_dir.join("SKILL.md"),
            "---\nname: quick-review\ndescription: Fast code review\n---\nReview the diff",
        );
        write_file(&skill_dir.join("notes.txt"), "extra");

        let scands = scan_importable_from_folder_in(&skill_dir, &installed_dir);
        assert_eq!(scands.len(), 1);
        assert_eq!(scands[0].kind, "skill");
        assert_eq!(scands[0].name, "quick-review");
        assert_eq!(scands[0].summary, "1 skill");

        let sdest = stage_candidate(&scands[0], &installed_dir)
            .unwrap()
            .install()
            .unwrap();
        let sloaded = load_plugin(&sdest, PluginScope::User, true).unwrap();
        assert_eq!(sloaded.id, "quick-review");
        assert_eq!(sloaded.skills.len(), 1);
        assert!(sdest.join("skills/quick-review/notes.txt").is_file());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_folder_user_bundle_root_and_nested_plugins() {
        let base = temp_dir("scan_bundle");
        let installed_dir = base.join("installed");
        std::fs::create_dir_all(&installed_dir).unwrap();

        let claude_root = base.join(".claude");
        write_file(
            &claude_root.join("skills/commit/SKILL.md"),
            "---\nname: commit\ndescription: Commit helper\n---\nWrite a commit message",
        );
        write_file(
            &claude_root.join("commands/check.md"),
            "---\ndescription: Run checks\n---\nCheck everything",
        );
        write_file(
            &claude_root.join("plugins/synced/extra-ext/.claude-plugin/plugin.json"),
            r#"{"name": "extra-ext", "version": "1.0.0"}"#,
        );

        let cands = scan_importable_from_folder_in(&claude_root, &installed_dir);
        // Should contain the user-bundle (`claude-user-kit`) and the nested Claude plugin (`extra-ext`),
        // without duplicating `skills/commit` as a separate standalone skill.
        assert_eq!(cands.len(), 2, "{cands:#?}");
        let kit = cands.iter().find(|c| c.name == "claude-user-kit").unwrap();
        assert_eq!(kit.backend, "claude");
        assert_eq!(kit.kind, "user-bundle");

        let extra = cands.iter().find(|c| c.name == "extra-ext").unwrap();
        assert_eq!(extra.backend, "claude");
        assert_eq!(extra.kind, "plugin");

        let dest = stage_candidate(kit, &installed_dir)
            .unwrap()
            .install()
            .unwrap();
        let loaded = load_plugin(&dest, PluginScope::User, true).unwrap();
        assert_eq!(loaded.skills.len(), 1);
        assert_eq!(loaded.commands.len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_folder_nested_multi_backend_and_depth_limit() {
        let base = temp_dir("scan_nested");
        let root = base.join("exports");
        let installed_dir = base.join("installed");
        std::fs::create_dir_all(&installed_dir).unwrap();

        // Depth 1: Claude plugin
        write_file(
            &root.join("claude-one/.claude-plugin/plugin.json"),
            r#"{"name": "claude-one", "version": "1.0.0"}"#,
        );
        // Nested skill inside claude-one must NOT be emitted separately
        write_file(
            &root.join("claude-one/skills/internal/SKILL.md"),
            "---\nname: internal\n---\nInternal skill",
        );

        // Depth 1: Feather plugin
        write_file(
            &root.join("feather-one/.feather-code/plugin.json"),
            r#"{"name": "feather-one", "version": "0.1.0"}"#,
        );

        // Depth 3: Codex plugin & skill under codex/
        write_file(
            &root.join("codex/plugins/codex-plug/plugin.json"),
            r#"{"name": "codex-plug", "version": "0.2.0"}"#,
        );
        write_file(
            &root.join("codex/skills/codex-skill/SKILL.md"),
            "---\nname: codex-skill\ndescription: Codex skill\n---\nDo codex stuff",
        );

        // Depth 3: Antigravity extension & skill under antigravity/
        write_file(
            &root.join("antigravity/plugins/agy-plug/gemini-extension.json"),
            r#"{"name": "agy-plug", "version": "0.3.0"}"#,
        );
        write_file(
            &root.join("antigravity/skills/agy-skill/SKILL.md"),
            "---\nname: agy-skill\ndescription: Agy skill\n---\nDo agy stuff",
        );

        // Depth 3: Standalone nested skill under misc/skills/
        write_file(
            &root.join("misc/skills/loose-skill/SKILL.md"),
            "---\nname: loose-skill\ndescription: Loose skill\n---\nLoose",
        );

        // Depth 4: Too deep — should be ignored
        write_file(
            &root.join("a/b/c/too-deep/plugin.json"),
            r#"{"name": "too-deep", "version": "1.0.0"}"#,
        );

        let cands = scan_importable_from_folder_in(&root, &installed_dir);
        let names: BTreeSet<(&str, &str, &str)> = cands
            .iter()
            .map(|c| (c.backend.as_str(), c.kind.as_str(), c.name.as_str()))
            .collect();

        assert!(
            names.contains(&("claude", "plugin", "claude-one")),
            "{names:?}"
        );
        assert!(
            names.contains(&("folder", "plugin", "feather-one")),
            "{names:?}"
        );
        assert!(
            names.contains(&("codex", "plugin", "codex-plug")),
            "{names:?}"
        );
        assert!(
            names.contains(&("codex", "skill", "codex-skill")),
            "{names:?}"
        );
        assert!(
            names.contains(&("antigravity", "plugin", "agy-plug")),
            "{names:?}"
        );
        assert!(
            names.contains(&("antigravity", "skill", "agy-skill")),
            "{names:?}"
        );
        assert!(
            names.contains(&("local", "skill", "loose-skill")),
            "{names:?}"
        );
        assert!(!names.iter().any(|(_, _, n)| *n == "internal"), "{names:?}");
        assert!(!names.iter().any(|(_, _, n)| *n == "too-deep"), "{names:?}");
        assert_eq!(cands.len(), 7, "{cands:#?}");

        // Empty and non-existent folders return empty
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(scan_importable_from_folder_in(&empty, &installed_dir).is_empty());
        assert!(scan_importable_from_folder_in(&base.join("missing"), &installed_dir).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
