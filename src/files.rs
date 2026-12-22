//! Workspace file listing and `@file` fuzzy autocomplete.

use crate::theme::Theme;
use fltk::{
    app,
    browser::HoldBrowser,
    enums::{CallbackTrigger, Event, FrameType, Key},
    input::Input,
    prelude::*,
    window::Window,
};
use std::{
    cell::RefCell,
    collections::HashSet,
    fs,
    path::Path,
    process::Command,
    rc::Rc,
};

const DEFAULT_SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];
const MAX_WALK_DEPTH: usize = 24;

/// Lists workspace files relative to `cwd`, respecting `.gitignore`.
/// Uses `git ls-files` inside git repositories and falls back to a `.gitignore`-aware walk otherwise.
pub fn list_workspace_files(cwd: &str, limit: usize) -> Vec<String> {
    if limit == 0 || cwd.trim().is_empty() {
        return Vec::new();
    }
    let root = Path::new(cwd);
    if !root.is_dir() {
        return Vec::new();
    }
    if let Some(git_files) = list_git_files(root, limit) {
        return git_files;
    }
    list_walk_files(root, limit)
}

fn list_git_files(root: &Path, limit: usize) -> Option<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for raw in out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(raw).replace('\\', "/");
        if rel.is_empty() || rel.starts_with(".git/") || rel == ".git" {
            continue;
        }
        if seen.insert(rel.clone()) {
            files.push(rel);
            if files.len() >= limit {
                break;
            }
        }
    }
    Some(files)
}

#[derive(Clone, Debug)]
struct IgnoreRule {
    base_rel: String,
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

impl IgnoreRule {
    fn parse(base_rel: &str, raw_line: &str) -> Option<Self> {
        let mut line = raw_line.trim_end_matches('\r');
        // Trim trailing unescaped spaces
        while line.ends_with(' ') && !line.ends_with("\\ ") {
            line = &line[..line.len() - 1];
        }
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut negated = false;
        if let Some(rest) = line.strip_prefix('!') {
            negated = true;
            line = rest;
        } else if let Some(rest) = line.strip_prefix("\\#") {
            line = rest;
            // Re-prefix '#' literally
            let mut s = String::from("#");
            s.push_str(line);
            return Self::from_clean(base_rel, &s, false);
        } else if let Some(rest) = line.strip_prefix("\\!") {
            let mut s = String::from("!");
            s.push_str(rest);
            return Self::from_clean(base_rel, &s, false);
        }
        Self::from_clean(base_rel, line, negated)
    }

    fn from_clean(base_rel: &str, clean: &str, negated: bool) -> Option<Self> {
        let mut pat = clean.replace("\\ ", " ");
        if pat.is_empty() {
            return None;
        }
        let dir_only = pat.ends_with('/');
        if dir_only {
            pat.pop();
        }
        let anchored = pat.starts_with('/') || pat.contains('/');
        if let Some(stripped) = pat.strip_prefix('/') {
            pat = stripped.to_string();
        }
        if pat.is_empty() {
            return None;
        }
        Some(Self {
            base_rel: base_rel.to_string(),
            pattern: pat,
            negated,
            dir_only,
            anchored,
        })
    }

    fn matches(&self, rel_path: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let target = if self.base_rel.is_empty() {
            rel_path
        } else {
            let Some(rest) = rel_path.strip_prefix(&self.base_rel) else {
                return false;
            };
            let Some(rest) = rest.strip_prefix('/') else {
                return false;
            };
            rest
        };
        if target.is_empty() {
            return false;
        }
        if self.anchored {
            glob_match(&self.pattern, target)
        } else {
            let name = target.rsplit('/').next().unwrap_or(target);
            glob_match(&self.pattern, name) || glob_match(&self.pattern, target)
        }
    }
}

fn load_gitignore(dir: &Path, base_rel: &str, rules: &mut Vec<IgnoreRule>) {
    let path = dir.join(".gitignore");
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    for line in content.lines() {
        if let Some(rule) = IgnoreRule::parse(base_rel, line) {
            rules.push(rule);
        }
    }
}

fn is_ignored(rel_path: &str, is_dir: bool, rules: &[IgnoreRule]) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.matches(rel_path, is_dir) {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_chars(&p, &t)
}

fn glob_match_chars(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        // `**/` matches zero or more directories
        let rest_p = if p.get(2) == Some(&'/') { &p[3..] } else { &p[2..] };
        if glob_match_chars(rest_p, t) {
            return true;
        }
        for i in 0..t.len() {
            if p.get(2) != Some(&'/') || t[i] == '/' {
                let next_t = if p.get(2) == Some(&'/') { &t[i + 1..] } else { &t[i + 1..] };
                if glob_match_chars(rest_p, next_t) {
                    return true;
                }
            }
        }
        return false;
    }
    match p[0] {
        '*' => {
            for i in 0..=t.len() {
                if glob_match_chars(&p[1..], &t[i..]) {
                    return true;
                }
                if i < t.len() && t[i] == '/' {
                    break;
                }
            }
            false
        }
        '?' => !t.is_empty() && t[0] != '/' && glob_match_chars(&p[1..], &t[1..]),
        '[' => {
            if t.is_empty() || t[0] == '/' {
                return false;
            }
            if let Some(close) = p[1..].iter().position(|&c| c == ']') {
                let class = &p[1..1 + close];
                let (neg, chars) = if class.first() == Some(&'!') || class.first() == Some(&'^') {
                    (true, &class[1..])
                } else {
                    (false, class)
                };
                let mut matched = false;
                let mut idx = 0;
                while idx < chars.len() {
                    if idx + 2 < chars.len() && chars[idx + 1] == '-' {
                        if t[0] >= chars[idx] && t[0] <= chars[idx + 2] {
                            matched = true;
                        }
                        idx += 3;
                    } else {
                        if t[0] == chars[idx] {
                            matched = true;
                        }
                        idx += 1;
                    }
                }
                if neg {
                    matched = !matched;
                }
                matched && glob_match_chars(&p[2 + close..], &t[1..])
            } else {
                !t.is_empty() && t[0] == '[' && glob_match_chars(&p[1..], &t[1..])
            }
        }
        ch => !t.is_empty() && t[0] == ch && glob_match_chars(&p[1..], &t[1..]),
    }
}

pub fn list_walk_files(root: &Path, limit: usize) -> Vec<String> {
    let mut files = Vec::new();
    let mut rules = Vec::new();
    walk_non_git(root, root, "", 0, &mut rules, &mut files, limit);
    files.sort();
    files.truncate(limit);
    files
}

fn walk_non_git(
    _root: &Path,
    dir: &Path,
    base_rel: &str,
    depth: usize,
    rules: &mut Vec<IgnoreRule>,
    out: &mut Vec<String>,
    limit: usize,
) {
    if depth > MAX_WALK_DEPTH || out.len() >= limit {
        return;
    }
    let prev_len = rules.len();
    load_gitignore(dir, base_rel, rules);

    let Ok(rd) = fs::read_dir(dir) else {
        rules.truncate(prev_len);
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        if out.len() >= limit {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if ft.is_dir() && DEFAULT_SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let rel = if base_rel.is_empty() {
            name.clone()
        } else {
            format!("{base_rel}/{name}")
        };
        if is_ignored(&rel, ft.is_dir(), rules) {
            continue;
        }
        if ft.is_dir() {
            walk_non_git(_root, &entry.path(), &rel, depth + 1, rules, out, limit);
        } else if ft.is_file() {
            out.push(rel);
        }
    }
    rules.truncate(prev_len);
}

fn is_boundary(prev: Option<char>, curr: char) -> bool {
    match prev {
        None => true,
        Some('/' | '_' | '-' | '.' | ' ') => true,
        Some(p) => p.is_ascii_lowercase() && curr.is_ascii_uppercase(),
    }
}

fn score_term(path: &str, term: &str) -> Option<i32> {
    let q: Vec<char> = term.chars().collect();
    if q.is_empty() {
        return Some(0);
    }
    let p: Vec<char> = path.chars().collect();
    if q.len() > p.len() {
        return None;
    }
    let q_low: Vec<char> = q.iter().map(|c| c.to_ascii_lowercase()).collect();
    let p_low: Vec<char> = p.iter().map(|c| c.to_ascii_lowercase()).collect();

    // Quick subsequence pre-check
    let mut qi = 0;
    for &pc in &p_low {
        if pc == q_low[qi] {
            qi += 1;
            if qi == q_low.len() {
                break;
            }
        }
    }
    if qi < q_low.len() {
        return None;
    }

    let basename_start = path
        .rfind('/')
        .map(|byte_idx| path[..=byte_idx].chars().count())
        .unwrap_or(0);

    // Greedy-with-boundary-preference DP over positions in `p` for each query char.
    const NEG_INF: i32 = i32::MIN / 4;
    let n = p.len();
    let m = q.len();
    let mut prev_dp = vec![NEG_INF; n];
    let mut curr_dp = vec![NEG_INF; n];

    for j in 0..n {
        if p_low[j] == q_low[0] {
            let mut s = 10;
            if p[j] == q[0] {
                s += 2;
            }
            let prev_ch = if j > 0 { Some(p[j - 1]) } else { None };
            if is_boundary(prev_ch, p[j]) {
                s += 18;
            }
            if j >= basename_start {
                s += 12;
            }
            // Small penalty for starting deep in path
            s -= (j as i32) / 4;
            prev_dp[j] = s;
        }
    }

    for i in 1..m {
        curr_dp.fill(NEG_INF);
        let mut best_prev = NEG_INF;
        let mut best_prev_idx = 0usize;
        for j in 0..n {
            if j > 0 && prev_dp[j - 1] > best_prev {
                best_prev = prev_dp[j - 1];
                best_prev_idx = j - 1;
            }
            if p_low[j] == q_low[i] && best_prev > NEG_INF {
                let mut s = best_prev + 10;
                if p[j] == q[i] {
                    s += 2;
                }
                if j == best_prev_idx + 1 {
                    s += 15;
                } else {
                    s -= ((j - best_prev_idx - 1) as i32).min(10);
                }
                let prev_ch = Some(p[j - 1]);
                if is_boundary(prev_ch, p[j]) {
                    s += 18;
                }
                if j >= basename_start {
                    s += 12;
                }
                // Check direct consecutive from j-1 specifically in case best_prev wasn't j-1
                if prev_dp[j - 1] > NEG_INF {
                    let mut con = prev_dp[j - 1] + 10 + 15;
                    if p[j] == q[i] {
                        con += 2;
                    }
                    if is_boundary(Some(p[j - 1]), p[j]) {
                        con += 18;
                    }
                    if j >= basename_start {
                        con += 12;
                    }
                    s = s.max(con);
                }
                curr_dp[j] = s;
            }
        }
        std::mem::swap(&mut prev_dp, &mut curr_dp);
    }

    let mut best = prev_dp.into_iter().max().unwrap_or(NEG_INF);
    if best <= NEG_INF / 2 {
        return None;
    }

    let base_low: String = p_low[basename_start..].iter().collect();
    let term_low: String = q_low.iter().collect();
    if base_low == term_low {
        best += 60;
    } else if base_low.starts_with(&term_low) {
        best += 40;
    } else if base_low.contains(&term_low) {
        best += 25;
    }
    best -= (p.len() as i32) / 4;
    Some(best)
}

/// Fuzzy-matches `files` against `query`, returning up to `limit` `(score, path)` pairs sorted
/// deterministically by score descending, then shorter path, then lexicographically.
pub fn fuzzy_match_files(files: &[String], query: &str, limit: usize) -> Vec<(i32, String)> {
    if limit == 0 {
        return Vec::new();
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return files
            .iter()
            .take(limit)
            .map(|p| (0, p.clone()))
            .collect();
    }
    let terms: Vec<&str> = trimmed.split_whitespace().collect();
    let mut scored = Vec::new();
    for path in files {
        let mut total = 0i32;
        let mut matched_all = true;
        for term in &terms {
            if let Some(s) = score_term(path, term) {
                total += s;
            } else {
                matched_all = false;
                break;
            }
        }
        if matched_all {
            scored.push((total, path.clone()));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.truncate(limit);
    scored
}

/// Formats a relative path as an `@` mention (`@"path with spaces"` or `@path`).
pub fn format_at_mention(rel_path: &str) -> String {
    if rel_path.chars().any(char::is_whitespace) {
        format!("@\"{rel_path}\"")
    } else {
        format!("@{rel_path}")
    }
}

/// Extracts an `@<query>` token ending at `cursor_byte`, where `@` is at byte 0 or preceded
/// by whitespace and `<query>` contains no whitespace. Returns `(start_byte, end_byte, query)`.
pub fn extract_at_token(text: &str, cursor_byte: usize) -> Option<(usize, usize, String)> {
    if cursor_byte > text.len() || !text.is_char_boundary(cursor_byte) {
        return None;
    }
    let prefix = &text[..cursor_byte];
    for (idx, ch) in prefix.char_indices().rev() {
        if ch.is_whitespace() {
            return None;
        }
        if ch == '@' {
            let preceded_by_boundary = idx == 0
                || prefix[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if !preceded_by_boundary {
                return None;
            }
            return Some((idx, cursor_byte, prefix[idx + 1..].to_string()));
        }
    }
    None
}

/// Modal FLTK fuzzy file picker reusing `palette.rs` styling and key handling.
pub fn pick_file(cwd: &str, initial_query: &str, theme: &Theme) -> Option<String> {
    let files = list_workspace_files(cwd, 10_000);
    let mut win = Window::new(0, 0, 580, 420, "Attach workspace file (@)").center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let mut input = Input::new(10, 10, 560, 30, None);
    input.set_text_size(theme.size);
    input.set_color(theme.color("field"));
    input.set_text_color(theme.color("field_fg"));
    input.set_cursor_color(theme.color("cursor"));
    input.set_frame(FrameType::ThinDownBox);
    input.set_trigger(CallbackTrigger::Changed);
    input.set_value(initial_query);
    let _ = input.set_position(initial_query.len() as i32);

    let mut list = HoldBrowser::new(10, 48, 560, 362, None);
    list.set_color(theme.color("panel"));
    list.set_label_color(theme.color("text"));
    list.set_selection_color(theme.color("sel_bg"));
    list.set_text_size(theme.size);
    list.set_frame(FrameType::ThinDownBox);

    win.end();

    let all: Rc<Vec<String>> = Rc::new(files);
    let shown: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let picked: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let mut populate = {
        let all = all.clone();
        let shown = shown.clone();
        let mut list = list.clone();
        move |query: &str| {
            list.clear();
            let mut items = shown.borrow_mut();
            items.clear();
            for (_, path) in fuzzy_match_files(&all, query, 200) {
                list.add(&path.replace('@', "@@"));
                items.push(path);
            }
            if !items.is_empty() {
                list.select(1);
            }
        }
    };
    populate(initial_query);

    {
        let mut pop = populate;
        input.set_callback(move |inp| pop(&inp.value()));
    }

    let confirm = {
        let shown = shown.clone();
        let picked = picked.clone();
        let list = list.clone();
        let mut win = win.clone();
        move || {
            let line = list.value();
            if line > 0 {
                if let Some(path) = shown.borrow().get((line - 1) as usize) {
                    *picked.borrow_mut() = Some(path.clone());
                }
            }
            win.hide();
        }
    };

    {
        let mut list_nav = list.clone();
        let mut confirm = confirm.clone();
        let mut win_esc = win.clone();
        input.handle(move |_, ev| {
            if ev == Event::KeyDown {
                match app::event_key() {
                    Key::Down => {
                        let n = list_nav.size();
                        if n > 0 {
                            let next = (list_nav.value() + 1).min(n);
                            list_nav.select(next);
                        }
                        return true;
                    }
                    Key::Up => {
                        let n = list_nav.size();
                        if n > 0 {
                            let prev = (list_nav.value() - 1).max(1);
                            list_nav.select(prev);
                        }
                        return true;
                    }
                    Key::Enter | Key::KPEnter | Key::Tab => {
                        confirm();
                        return true;
                    }
                    Key::Escape => {
                        win_esc.hide();
                        return true;
                    }
                    _ => {}
                }
            }
            false
        });
    }

    {
        let mut confirm = confirm.clone();
        let mut win_esc = win.clone();
        list.handle(move |_, ev| match ev {
            Event::Released if app::event_clicks() => {
                confirm();
                true
            }
            Event::KeyDown if matches!(app::event_key(), Key::Enter | Key::KPEnter | Key::Tab) => {
                confirm();
                true
            }
            Event::KeyDown if app::event_key() == Key::Escape => {
                win_esc.hide();
                true
            }
            _ => false,
        });
    }

    win.set_callback(|w| w.hide());
    win.show();
    input.take_focus().ok();
    while win.shown() {
        app::wait();
    }
    let result = picked.borrow_mut().take();
    app::delete_widget(win);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "feather-code-files-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn non_git_walk_respects_gitignore_and_skips_defaults() {
        let root = temp_dir("gitignore");
        fs::write(
            root.join(".gitignore"),
            "*.log\n/dist/\nignored_dir/\n!keep.log\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::create_dir_all(root.join("nested/dist")).unwrap();
        fs::create_dir_all(root.join("ignored_dir")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();

        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("debug.log"), "noise").unwrap();
        fs::write(root.join("keep.log"), "keep").unwrap();
        fs::write(root.join("dist/bundle.js"), "bundle").unwrap();
        fs::write(root.join("nested/dist/ok.js"), "ok").unwrap();
        fs::write(root.join("ignored_dir/secret.txt"), "secret").unwrap();
        fs::write(root.join("target/bin"), "bin").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "nm").unwrap();

        let files = list_workspace_files(&root.to_string_lossy(), 100);
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(files.contains(&"keep.log".to_string()));
        assert!(files.contains(&"nested/dist/ok.js".to_string()));
        assert!(!files.contains(&"debug.log".to_string()));
        assert!(!files.contains(&"dist/bundle.js".to_string()));
        assert!(!files.contains(&"ignored_dir/secret.txt".to_string()));
        assert!(!files.contains(&"target/bin".to_string()));
        assert!(!files.contains(&"node_modules/pkg/index.js".to_string()));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn git_repo_lists_tracked_and_untracked_respecting_gitignore() {
        let root = temp_dir("git");
        let init = Command::new("git")
            .arg("-C")
            .arg(&root)
            .arg("init")
            .output()
            .unwrap();
        assert!(init.status.success());

        fs::write(root.join(".gitignore"), "*.tmp\nbuild/\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("build")).unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn hi() {}").unwrap();
        fs::write(root.join("skip.tmp"), "tmp").unwrap();
        fs::write(root.join("build/out.o"), "obj").unwrap();

        let files = list_workspace_files(&root.to_string_lossy(), 100);
        assert!(files.contains(&".gitignore".to_string()));
        assert!(files.contains(&"src/lib.rs".to_string()));
        assert!(!files.contains(&"skip.tmp".to_string()));
        assert!(!files.contains(&"build/out.o".to_string()));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fuzzy_matching_ranks_boundaries_and_filenames_deterministically() {
        let files = vec![
            "docs/history_notes.md".to_string(),
            "src/history.rs".to_string(),
            "src/deep/nested/his_story.txt".to_string(),
            "src/main.rs".to_string(),
        ];
        let hits = fuzzy_match_files(&files, "hist", 10);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].1, "src/history.rs");

        assert_eq!(format_at_mention("src/main.rs"), "@src/main.rs");
        assert_eq!(format_at_mention("my docs/file.md"), "@\"my docs/file.md\"");
    }

    #[test]
    fn extracts_at_tokens_respecting_boundaries_and_utf8() {
        assert_eq!(
            extract_at_token("@src/ma", 7),
            Some((0, 7, "src/ma".to_string()))
        );
        assert_eq!(
            extract_at_token("open @hi", 8),
            Some((5, 8, "hi".to_string()))
        );
        assert_eq!(
            extract_at_token("hello @", 7),
            Some((6, 7, String::new()))
        );
        assert_eq!(extract_at_token("user@example.com", 16), None);
        assert_eq!(extract_at_token("open @hi there", 14), None);
        assert_eq!(extract_at_token("café @ma", "café @ma".len()), Some((6, 9, "ma".to_string())));
    }
}
