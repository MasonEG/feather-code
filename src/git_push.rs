//! Pushing the current branch: where it would go, what is waiting to go, and doing it. Never forces.

use crate::git_ops::{git_cmd, run_git};
use std::path::Path;

/// The current branch and the branch of the same name on the remote, as of the last fetch or push.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushState {
    pub branch: String,
    /// Empty if the repository has none, or several and nothing says which.
    pub remote: String,
    /// The remote has no branch of this name that we know of.
    pub is_new: bool,
    /// Commits that the remote does not have, and those it has that we do not.
    pub ahead: usize,
    pub behind: usize,
}

fn read(root: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = git_cmd(root);
    cmd.args(args);
    let out = String::from_utf8(run_git(cmd, None).ok()?).ok()?;
    let out = out.trim();
    (!out.is_empty()).then(|| out.to_string())
}

fn config(root: &Path, key: &str) -> Option<String> {
    read(root, &["config", "--get", key])
}

/// The remote git itself would push to. "." is this repository, for a branch that follows a local one.
fn remote_for(root: &Path, branch: &str) -> String {
    let named = [
        format!("branch.{branch}.pushRemote"),
        "remote.pushDefault".to_string(),
        format!("branch.{branch}.remote"),
    ]
    .iter()
    .find_map(|key| config(root, key).filter(|r| r != "."));
    named.unwrap_or_else(|| {
        let all = read(root, &["remote"]).unwrap_or_default();
        let all: Vec<&str> = all.lines().collect();
        match all[..] {
            [only] => only.to_string(),
            _ if all.contains(&"origin") => "origin".to_string(),
            _ => String::new(),
        }
    })
}

/// None without a commit or a branch to push.
pub fn push_state(root: &Path) -> Option<PushState> {
    let branch = read(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
    read(root, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    let mut state = PushState {
        remote: remote_for(root, &branch),
        branch,
        ..Default::default()
    };
    if state.remote.is_empty() {
        return Some(state);
    }
    let there = format!("refs/remotes/{}/{}", state.remote, state.branch);
    state.is_new = read(root, &["rev-parse", "--verify", "--quiet", &there]).is_none();
    if state.is_new {
        let known = format!("--remotes={}", state.remote);
        state.ahead = read(root, &["rev-list", "--count", "HEAD", "--not", &known])
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
    } else if let Some(counts) = read(
        root,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{there}"),
        ],
    ) {
        let mut n = counts.split_whitespace().map(|n| n.parse().unwrap_or(0));
        (state.ahead, state.behind) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
    }
    Some(state)
}

/// Pushes `to.branch` to the branch of the same name on `to.remote`. Fails if another branch is checked out by now,
/// since an agent may switch while the person reads the button.
pub fn push(root: &Path, to: &PushState) -> Result<String, String> {
    let now = push_state(root).ok_or("There is no branch to push.")?;
    if now.branch != to.branch || now.remote != to.remote {
        return Err(format!(
            "The current branch is now {}, not {}. Nothing was pushed.",
            now.branch, to.branch
        ));
    }
    if now.remote.is_empty() {
        return Err("This repository has no remote to push to.".into());
    }
    let mut cmd = git_cmd(root);
    // Without a password dialog, ssh would ask on the terminal the app was started from, which nobody watches.
    if std::env::var_os("SSH_ASKPASS").is_none()
        && std::env::var_os("GIT_SSH_COMMAND").is_none()
        && std::env::var_os("GIT_SSH").is_none()
        && config(root, "core.sshCommand").is_none()
    {
        cmd.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
    }
    cmd.arg("push");
    // A branch made from origin/main may follow that one: then what it follows stays as it is.
    if config(root, &format!("branch.{}.merge", now.branch)).is_none() {
        cmd.arg("--set-upstream");
    }
    let name = &now.branch;
    cmd.args(["--", &now.remote])
        .arg(format!("refs/heads/{name}:refs/heads/{name}"));
    run_git(cmd, None).map_err(|e| {
        if e.contains("(fetch first)") || e.contains("(non-fast-forward)") {
            format!(
                "{}/{name} has commits that you do not have yet. Pull them first, then push again.\n\n{e}",
                now.remote
            )
        } else {
            e
        }
    })?;
    Ok(match now.ahead {
        _ if now.is_new => format!("new branch {name} to {}", now.remote),
        1 => format!("1 commit to {}/{name}", now.remote),
        n => format!("{n} commits to {}/{name}", now.remote),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = git_cmd(dir);
        cmd.args(args);
        String::from_utf8(run_git(cmd, None).unwrap()).unwrap()
    }

    fn commit(dir: &Path, text: &str) {
        git(dir, &["commit", "-q", "--allow-empty", "-m", text]);
    }

    fn identity(dir: &Path) {
        for (k, v) in [
            ("user.email", "test@example.com"),
            ("user.name", "Test"),
            ("commit.gpgsign", "false"),
        ] {
            git(dir, &["config", k, v]);
        }
    }

    /// A folder with a bare repository `remote` and a repository `repo` with one commit on `main`.
    fn repo(name: &str) -> (PathBuf, PathBuf) {
        let dir = crate::util::temp_dir(name);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&dir, &["init", "-q", "--bare", "remote"]);
        git(&repo, &["init", "-q", "-b", "main"]);
        identity(&repo);
        commit(&repo, "one");
        (dir, repo)
    }

    #[test]
    fn a_branch_is_published_then_pushed_and_never_forced() {
        let (dir, repo) = repo("push");
        assert_eq!(push_state(&repo).unwrap().remote, "");
        assert!(push(&repo, &push_state(&repo).unwrap()).is_err());
        let remote = dir.join("remote");
        git(
            &repo,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        let state = push_state(&repo).unwrap();
        assert_eq!((state.is_new, state.ahead), (true, 1));
        assert_eq!(push(&repo, &state).unwrap(), "new branch main to origin");
        assert_eq!(
            git(&repo, &["rev-parse", "--abbrev-ref", "main@{u}"]).trim(),
            "origin/main"
        );

        commit(&repo, "two");
        let state = push_state(&repo).unwrap();
        assert_eq!((state.is_new, state.ahead, state.behind), (false, 1, 0));
        assert_eq!(push(&repo, &state).unwrap(), "1 commit to origin/main");
        assert_eq!(push_state(&repo).unwrap().ahead, 0);

        // Someone else was faster.
        git(&dir, &["clone", "-q", "-b", "main", "remote", "other"]);
        let other = dir.join("other");
        identity(&other);
        commit(&other, "theirs");
        push(&other, &push_state(&other).unwrap()).unwrap();
        commit(&repo, "mine");
        let err = push(&repo, &push_state(&repo).unwrap()).unwrap_err();
        assert!(err.starts_with("origin/main has commits"), "{err}");
        assert_eq!(
            git(&remote, &["log", "-1", "--format=%s", "main"]).trim(),
            "theirs"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_branch_that_follows_main_is_not_pushed_to_main() {
        let (dir, repo) = repo("push-follow");
        let remote = dir.join("remote");
        git(
            &repo,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        push(&repo, &push_state(&repo).unwrap()).unwrap();
        git(
            &repo,
            &["checkout", "-q", "-b", "topic/x", "--track", "origin/main"],
        );
        commit(&repo, "topic");
        let state = push_state(&repo).unwrap();
        assert_eq!((state.is_new, state.ahead), (true, 1));

        // The branch changed under the button.
        git(&repo, &["checkout", "-q", "main"]);
        assert!(push(&repo, &state).unwrap_err().contains("is now main"));
        git(&repo, &["checkout", "-q", "topic/x"]);
        push(&repo, &state).unwrap();
        assert_eq!(
            git(&remote, &["log", "-1", "--format=%s", "main"]).trim(),
            "one"
        );
        assert_eq!(
            git(&remote, &["log", "-1", "--format=%s", "topic/x"]).trim(),
            "topic"
        );

        git(&repo, &["checkout", "-q", "--detach"]);
        assert!(push_state(&repo).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
