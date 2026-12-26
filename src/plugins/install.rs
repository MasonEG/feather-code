//! Staged installs, and installing and updating plugins from Git.
use super::*;
use crate::git_ops::git_cmd;
use crate::platform::RealPath;

/// A plugin that is ready to install but still outside the scanned folders, so nothing of it runs yet.
/// Dropping it discards the files.
pub struct StagedPlugin {
    dir: TempDirGuard,
    target: PathBuf,
    pub plugin: Plugin,
    pub notes: Vec<String>,
}

impl StagedPlugin {
    pub(super) fn new(
        dir: TempDirGuard,
        target: PathBuf,
        notes: Vec<String>,
    ) -> Result<Self, String> {
        let plugin = load_plugin(&dir.path, PluginScope::User, true)?;
        Ok(Self {
            dir,
            target,
            plugin,
            notes,
        })
    }

    /// What the plugin would run, for the user to confirm.
    pub fn review_text(&self) -> String {
        let staged = self.plugin.root.to_string_lossy().into_owned();
        let mut text = crate::trust::describe_plugin(&self.plugin)
            .replace(&staged, &self.target.to_string_lossy());
        for n in &self.notes {
            text.push_str(&format!("Note: {}\n", crate::trust::visible(n)));
        }
        text
    }

    /// Moves the plugin into place.
    pub fn install(self) -> Result<PathBuf, String> {
        refuse_existing(&self.target)?;
        if let Some(parent) = self.target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        std::fs::rename(&self.dir.path, &self.target)
            .map_err(|e| format!("failed to install plugin to {}: {e}", self.target.display()))?;
        Ok(self.target.clone())
    }
}

pub(super) fn refuse_existing(target: &Path) -> Result<(), String> {
    if target.symlink_metadata().is_ok() {
        return Err(format!(
            "Plugin '{}' is already installed at {}. Remove it first.",
            target.file_name().unwrap_or_default().to_string_lossy(),
            target.display()
        ));
    }
    Ok(())
}

static GIT_INSTALL_SEQ: AtomicU64 = AtomicU64::new(0);

/// A private staging folder, deleted when dropped.
pub(super) struct TempDirGuard {
    pub(super) path: PathBuf,
}

impl TempDirGuard {
    /// In `<plugins dir>-staging`: on the same file system, so a rename works, but never scanned for plugins.
    pub(super) fn beside(plugins_dir: &Path) -> Result<Self, String> {
        let mut base = plugins_dir.as_os_str().to_owned();
        base.push("-staging");
        let base = PathBuf::from(base);
        std::fs::create_dir_all(&base)
            .map_err(|e| format!("failed to create {}: {e}", base.display()))?;
        let seq = GIT_INSTALL_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path)
            .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
        if let Some(base) = self.path.parent() {
            let _ = std::fs::remove_dir(base); // only when empty
        }
    }
}

/// Refuses a downloaded tree with a symlink that is absolute or leads outside it. Has to run before anything in the
/// tree is read or written.
fn reject_escaping_links(root: &Path) -> Result<(), String> {
    let root = root.real_path().map_err(|e| e.to_string())?;
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let (path, kind) = (e.path(), e.file_type().map_err(|e| e.to_string())?);
            if kind.is_dir() {
                if e.file_name() != ".git" {
                    dirs.push(path);
                }
            } else if kind.is_symlink() {
                let to = std::fs::read_link(&path).map_err(|e| e.to_string())?;
                let inside = !to.is_absolute()
                    && match path.real_path() {
                        Ok(real) => real.starts_with(&root),
                        Err(_) => normalize_for_containment(&dir.join(&to)).starts_with(&root),
                    };
                if !inside {
                    let name = path.strip_prefix(&root).unwrap_or(&path);
                    return Err(format!(
                        "Not installed: {} links to {}, outside the plugin.",
                        name.display(),
                        to.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Validate a Git repository URL or local git repository directory for safe `git clone`.
pub fn validate_git_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Git URL cannot be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Git URL cannot start with '-'".to_string());
    }
    if trimmed.chars().any(|c| c == '\0' || c.is_control()) {
        return Err("Git URL contains invalid control characters".to_string());
    }

    for scheme in ["https://", "http://", "ssh://", "git://", "file://"] {
        if let Some(rest) = trimmed.strip_prefix(scheme) {
            if rest.is_empty() {
                return Err(format!("Incomplete {scheme} Git URL"));
            }
            if scheme != "file://" && rest.chars().any(char::is_whitespace) {
                return Err("Git URL cannot contain whitespace".to_string());
            }
            if scheme != "file://" && rest.starts_with('/') {
                return Err(format!("Invalid host in {scheme} Git URL"));
            }
            return Ok(trimmed.to_string());
        }
    }

    // SCP-like SSH syntax: git@host:path
    if !trimmed.contains("://") {
        if let Some((left, path)) = trimmed.split_once(':') {
            if let Some((user, host)) = left.split_once('@') {
                if !user.is_empty()
                    && !host.is_empty()
                    && !path.is_empty()
                    && !user.contains('/')
                    && !host.contains('/')
                    && !trimmed.chars().any(char::is_whitespace)
                {
                    return Ok(trimmed.to_string());
                }
            }
        }
    }

    let p = Path::new(trimmed);
    if p.is_dir() {
        let is_git =
            p.join(".git").exists() || (p.join("HEAD").is_file() && p.join("objects").is_dir());
        if is_git {
            return Ok(trimmed.to_string());
        }
        return Err(format!(
            "Directory is not a git repository: {}",
            p.display()
        ));
    }

    Err(
        "Unsupported Git URL. Use https://, http://, ssh://, git://, file://, git@host:path, or a local git repository.".to_string(),
    )
}

fn url_repo_fallback_name(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let tail = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("plugin")
        .strip_suffix(".git")
        .unwrap_or_else(|| trimmed.rsplit(['/', ':']).next().unwrap_or("plugin"));
    if tail.is_empty() {
        "plugin".to_string()
    } else {
        tail.to_string()
    }
}

fn synthesize_manifest_from_external(val: &Value, id: &str, repo_url: &str) -> Value {
    let mut map = Map::new();
    map.insert("name".into(), json!(id));
    let version = val
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("1.0.0");
    map.insert("version".into(), json!(version));

    if let Some(desc) = val.get("description").and_then(Value::as_str) {
        if !desc.trim().is_empty() {
            map.insert("description".into(), json!(desc));
        }
    }
    if let Some(src) = val.as_object() {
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
    if !map.contains_key("repository") {
        map.insert("repository".into(), json!(repo_url));
    }
    Value::Object(map)
}

/// Clone a plugin repository to a staging folder next to `dest_plugins_dir`.
/// Supports native `.feather-code/plugin.json` as well as importing `.claude-plugin/plugin.json`
/// and `gemini-extension.json`.
pub fn stage_plugin_from_git(url: &str, dest_plugins_dir: &Path) -> Result<StagedPlugin, String> {
    let clean_url = validate_git_url(url)?;
    let guard = TempDirGuard::beside(dest_plugins_dir)?;
    let tmp_dir = guard.path.clone();

    let out = crate::platform::command("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["clone", "--depth", "1", "--", &clean_url])
        .arg(&tmp_dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("failed to run git clone: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("git clone failed: {detail}"));
    }
    reject_escaping_links(&tmp_dir)?;

    let native_manifest = tmp_dir.join(".feather-code").join("plugin.json");
    let claude_manifest = tmp_dir.join(".claude-plugin").join("plugin.json");
    let gemini_manifest = tmp_dir.join("gemini-extension.json");

    let raw_id = if native_manifest.is_file() {
        let raw = std::fs::read_to_string(&native_manifest)
            .map_err(|e| format!("failed to read {}: {e}", native_manifest.display()))?;
        let manifest: PluginManifest = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid .feather-code/plugin.json: {e}"))?;
        if manifest.name.trim().is_empty() {
            url_repo_fallback_name(&clean_url)
        } else {
            manifest.name.trim().to_string()
        }
    } else if claude_manifest.is_file() {
        let raw = std::fs::read_to_string(&claude_manifest)
            .map_err(|e| format!("failed to read {}: {e}", claude_manifest.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid .claude-plugin/plugin.json: {e}"))?;
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| url_repo_fallback_name(&clean_url));
        let id_preview = sanitize_id(&name);
        if id_preview.is_empty() {
            return Err("Plugin manifest has empty name".to_string());
        }
        let meta_dir = tmp_dir.join(".feather-code");
        std::fs::create_dir_all(&meta_dir)
            .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;
        let synth = synthesize_manifest_from_external(&val, &id_preview, &clean_url);
        let json_str = serde_json::to_string_pretty(&synth)
            .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
        std::fs::write(&native_manifest, json_str)
            .map_err(|e| format!("failed to write plugin.json: {e}"))?;
        name
    } else if gemini_manifest.is_file() {
        let raw = std::fs::read_to_string(&gemini_manifest)
            .map_err(|e| format!("failed to read {}: {e}", gemini_manifest.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid gemini-extension.json: {e}"))?;
        let name = val
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| url_repo_fallback_name(&clean_url));
        let id_preview = sanitize_id(&name);
        if id_preview.is_empty() {
            return Err("Extension manifest has empty name".to_string());
        }
        let meta_dir = tmp_dir.join(".feather-code");
        std::fs::create_dir_all(&meta_dir)
            .map_err(|e| format!("failed to create {}: {e}", meta_dir.display()))?;
        let synth = synthesize_manifest_from_external(&val, &id_preview, &clean_url);
        let json_str = serde_json::to_string_pretty(&synth)
            .map_err(|e| format!("failed to serialize plugin.json: {e}"))?;
        std::fs::write(&native_manifest, json_str)
            .map_err(|e| format!("failed to write plugin.json: {e}"))?;
        if !tmp_dir.join(".mcp.json").is_file() {
            if let Some(mcp) = val.get("mcpServers").filter(|m| m.is_object()) {
                let wrapped = json!({ "mcpServers": mcp });
                let _ = std::fs::write(
                    tmp_dir.join(".mcp.json"),
                    serde_json::to_string_pretty(&wrapped).unwrap_or_default(),
                );
            }
        }
        name
    } else {
        return Err(
            "Repository does not contain .feather-code/plugin.json, .claude-plugin/plugin.json, or gemini-extension.json".to_string(),
        );
    };

    let id = sanitize_id(&raw_id);
    if id.is_empty() || id.starts_with('.') {
        return Err("Plugin repository produced an invalid plugin ID".to_string());
    }

    let target = dest_plugins_dir.join(&id);
    refuse_existing(&target)?;
    StagedPlugin::new(guard, target, Vec::new())
}

fn git_head_short(repo: &Path) -> Option<String> {
    let out = git_cmd(repo)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// A fetched but not yet applied plugin update.
#[derive(Clone, Debug)]
pub struct PluginUpdate {
    root: PathBuf,
    commit: String,
    /// What the new version would run, for the user to confirm.
    pub review: String,
}

fn plugin_git(repo: &Path) -> std::process::Command {
    git_cmd(repo)
}

fn git_ok(what: &str, cmd: &mut std::process::Command) -> Result<String, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        return Ok(text(&out.stdout));
    }
    let detail = if out.stderr.is_empty() {
        text(&out.stdout)
    } else {
        text(&out.stderr)
    };
    Err(format!("git {what} failed: {detail}"))
}

/// Fetch the newest version of a git-installed plugin inside `allowed_base` and check it, without changing the
/// installed one. `None` means it is up to date.
pub fn fetch_plugin_update(
    plugin_root: &Path,
    allowed_base: &Path,
) -> Result<Option<PluginUpdate>, String> {
    let canon_base = allowed_base
        .real_path()
        .map_err(|e| format!("invalid plugins directory {}: {e}", allowed_base.display()))?;
    let root = plugin_root
        .real_path()
        .map_err(|e| format!("invalid plugin path {}: {e}", plugin_root.display()))?;
    if !root.starts_with(&canon_base) || root == canon_base {
        return Err(format!(
            "Refusing to update plugin outside {}",
            canon_base.display()
        ));
    }
    if !root.join(".git").exists() {
        return Err("Plugin is not a git repository".to_string());
    }

    git_ok(
        "fetch",
        plugin_git(&root).args(["fetch", "--no-recurse-submodules"]),
    )?;
    let commit = git_ok("rev-parse", plugin_git(&root).args(["rev-parse", "@{u}"]))?;
    if commit == git_ok("rev-parse", plugin_git(&root).args(["rev-parse", "HEAD"]))? {
        return Ok(None);
    }

    // Write the new version to a staging folder through a throwaway index.
    let guard = TempDirGuard::beside(&canon_base)?;
    let index = guard.path.join("index");
    let tree = guard.path.join("tree");
    std::fs::create_dir(&tree).map_err(|e| e.to_string())?;
    let mut prefix = tree.as_os_str().to_owned();
    prefix.push("/");
    git_ok(
        "read-tree",
        plugin_git(&root)
            .env("GIT_INDEX_FILE", &index)
            .args(["read-tree", &commit]),
    )?;
    let mut opt = std::ffi::OsString::from("--prefix=");
    opt.push(prefix);
    git_ok(
        "checkout-index",
        plugin_git(&root)
            .env("GIT_INDEX_FILE", &index)
            .args(["checkout-index", "-a"])
            .arg(opt),
    )?;
    reject_escaping_links(&tree)?;
    // Files this app generated for a Claude plugin or an extension are not part of its repository.
    for own in [".feather-code/plugin.json", ".mcp.json"] {
        let (from, to) = (root.join(own), tree.join(own));
        if from.is_file() && to.symlink_metadata().is_err() {
            if let Some(d) = to.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&from, &to).map_err(|e| e.to_string())?;
        }
    }
    let new = load_plugin(&tree, PluginScope::User, true)?;
    let old = load_plugin(&root, PluginScope::User, true)?;
    if new.id != old.id {
        return Err(format!(
            "The update renames the plugin to '{}'. Remove it and install it again.",
            new.id
        ));
    }
    let review = crate::trust::describe_plugin(&new)
        .replace(&*new.root.to_string_lossy(), &root.to_string_lossy());
    Ok(Some(PluginUpdate {
        root,
        commit,
        review,
    }))
}

/// Switch the installed plugin to a version that [`fetch_plugin_update`] fetched.
pub fn apply_plugin_update(up: &PluginUpdate) -> Result<String, String> {
    let old = git_head_short(&up.root).unwrap_or_default();
    git_ok(
        "merge",
        plugin_git(&up.root).args(["merge", "--ff-only", &up.commit]),
    )?;
    Ok(format!(
        "Updated ({old} -> {})",
        git_head_short(&up.root).unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tests_support::*;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn validate_git_url_accepts_and_rejects_correctly() {
        for ok in [
            "https://github.com/org/repo.git",
            "http://example.com/plugin.git",
            "ssh://git@github.com/org/repo.git",
            "git://example.com/plugin.git",
            "file:///tmp/repo.git",
            "git@github.com:org/repo.git",
        ] {
            assert!(validate_git_url(ok).is_ok(), "expected ok for {ok}");
        }
        for bad in [
            "",
            "   ",
            "--upload-pack=touch /tmp/pwn",
            "-c core.sshCommand=evil",
            "https://example.com/a\0b",
            "https://example.com/a\nb",
            "https://",
            "https:///no-host",
            "not a valid url",
        ] {
            assert!(validate_git_url(bad).is_err(), "expected err for {bad:?}");
        }
    }

    #[test]
    fn git_install_and_update_against_local_bare_repos() {
        let base = temp_dir("git-ops");
        let work = base.join("work");
        let bare = base.join("bare.git");
        let dest = base.join("installed");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        run_git(&bare, &["init", "--bare"]);
        run_git(&work, &["init"]);
        write_file(
            &work.join(".feather-code/plugin.json"),
            r#"{"name": "git-pack", "version": "1.0.0"}"#,
        );
        write_file(
            &work.join("schemas/pack.json"),
            r#"{"name": "Pack Schema", "workers": [{"id": "w1", "inherit_parent": true}]}"#,
        );
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "initial"]);
        run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        run_git(&work, &["push", "origin", "HEAD"]);

        let file_url = format!("file://{}", bare.display());
        let installed = stage_plugin_from_git(&file_url, &dest)
            .unwrap()
            .install()
            .unwrap();
        assert_eq!(installed.file_name().unwrap(), "git-pack");
        let loaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(loaded.schemas.len(), 1);
        assert_eq!(loaded.schemas[0].slug, "pack");

        // Duplicate install fails cleanly
        assert!(stage_plugin_from_git(&file_url, &dest).is_err());

        // Update when up-to-date
        assert!(fetch_plugin_update(&installed, &dest).unwrap().is_none());

        // Push new commit and update
        write_file(
            &work.join(".feather-code/plugin.json"),
            r#"{"name": "git-pack", "version": "1.1.0"}"#,
        );
        write_file(
            &work.join("hooks/hooks.json"),
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo new-hook"}]}]}}"#,
        );
        run_git(&work, &["add", "."]);
        run_git(&work, &["commit", "-m", "bump version"]);
        run_git(&work, &["push", "origin", "HEAD"]);

        let update = fetch_plugin_update(&installed, &dest).unwrap().unwrap();
        assert!(update.review.contains("echo new-hook"), "{}", update.review);
        // Nothing changes before the user agreed.
        assert_eq!(
            load_plugin(&installed, PluginScope::User, true)
                .unwrap()
                .manifest
                .version,
            "1.0.0"
        );
        let status2 = apply_plugin_update(&update).unwrap();
        assert!(status2.starts_with("Updated ("), "status2: {status2}");
        let reloaded = load_plugin(&installed, PluginScope::User, true).unwrap();
        assert_eq!(reloaded.manifest.version, "1.1.0");

        // Update outside allowed_base fails
        assert!(fetch_plugin_update(&work, &dest).is_err());

        // Claude-layout git repo imports cleanly
        let claude_work = base.join("claude-work");
        let claude_bare = base.join("claude-bare.git");
        std::fs::create_dir_all(&claude_work).unwrap();
        std::fs::create_dir_all(&claude_bare).unwrap();
        run_git(&claude_bare, &["init", "--bare"]);
        run_git(&claude_work, &["init"]);
        write_file(
            &claude_work.join(".claude-plugin/plugin.json"),
            r#"{"name": "claude-git", "version": "0.2.0"}"#,
        );
        write_file(
            &claude_work.join("commands/hi.md"),
            "---\ndescription: Hi\n---\nHello",
        );
        run_git(&claude_work, &["add", "."]);
        run_git(&claude_work, &["commit", "-m", "init claude"]);
        run_git(
            &claude_work,
            &["remote", "add", "origin", claude_bare.to_str().unwrap()],
        );
        run_git(&claude_work, &["push", "origin", "HEAD"]);

        let claude_inst =
            stage_plugin_from_git(&format!("file://{}", claude_bare.display()), &dest)
                .unwrap()
                .install()
                .unwrap();
        let claude_loaded = load_plugin(&claude_inst, PluginScope::User, true).unwrap();
        assert_eq!(claude_loaded.id, "claude-git");
        assert_eq!(claude_loaded.commands.len(), 1);

        // Invalid repo without manifest fails and cleans up temp staging dir
        let bad_work = base.join("bad-work");
        let bad_bare = base.join("bad-bare.git");
        std::fs::create_dir_all(&bad_work).unwrap();
        std::fs::create_dir_all(&bad_bare).unwrap();
        run_git(&bad_bare, &["init", "--bare"]);
        run_git(&bad_work, &["init"]);
        write_file(&bad_work.join("README.md"), "not a plugin");
        run_git(&bad_work, &["add", "."]);
        run_git(&bad_work, &["commit", "-m", "empty"]);
        run_git(
            &bad_work,
            &["remote", "add", "origin", bad_bare.to_str().unwrap()],
        );
        run_git(&bad_work, &["push", "origin", "HEAD"]);

        assert!(stage_plugin_from_git(&format!("file://{}", bad_bare.display()), &dest).is_err());
        // A link out of the repository is refused before anything is written through it.
        write_file(
            &bad_work.join(".feather-code/plugin.json"),
            r#"{"name": "linky"}"#,
        );
        std::os::unix::fs::symlink("/etc", bad_work.join("skills")).unwrap();
        run_git(&bad_work, &["add", "."]);
        run_git(&bad_work, &["commit", "-m", "link"]);
        run_git(&bad_work, &["push", "origin", "HEAD"]);
        let err = stage_plugin_from_git(&format!("file://{}", bad_bare.display()), &dest)
            .err()
            .unwrap();
        assert!(err.contains("skills"), "{err}");

        // Staging happens outside the folder that is scanned for plugins, and leaves nothing behind.
        let leftover_tmps: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .chain(std::fs::read_dir(&dest).unwrap())
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with('.')
                    || (n.ends_with("-staging")
                        && std::fs::read_dir(e.path()).unwrap().next().is_some())
            })
            .collect();
        assert!(
            leftover_tmps.is_empty(),
            "temp staging dirs leaked: {leftover_tmps:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
