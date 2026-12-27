//! Small helpers more than one module needs.
use crate::backends::home;
use std::path::{Path, PathBuf};

/// `~` and `~/…` replaced by the home folder; anything else unchanged.
pub(crate) fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        home()
    } else if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// [`expand_tilde`] for settings and command lines that stay text.
pub(crate) fn expand(path: &str) -> String {
    expand_tilde(path).to_string_lossy().into_owned()
}

/// A path for display, with the home folder written as `~`.
pub(crate) fn shorten_home(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rel) if rel.as_os_str().is_empty() => "~".to_string(),
        Ok(rel) => format!("~/{}", rel.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Text for an FLTK label, which reads `@` as the start of a symbol name.
pub(crate) fn escape_label(text: &str) -> String {
    text.replace('@', "@@")
}

/// Text made safe for an FLTK menu or choice item, where `|`, `/`, `\` and `&` are syntax.
pub(crate) fn escape_menu_label(label: &str) -> String {
    label
        .replace(['|', '\t'], " ")
        .replace('\\', "\\\\")
        .replace('/', "\\/")
        .replace('&', "&&")
}

/// A new empty folder under the system temp dir, unique within this test run.
/// Where the text at `at` in `old` is in `new`, for a view that stays at it: what is before it can have changed or
/// been dropped. None when it is gone.
pub fn find_again(old: &str, at: usize, new: &str) -> Option<usize> {
    if new.as_bytes().get(..at) == old.as_bytes().get(..at) && new.is_char_boundary(at) {
        return Some(at);
    }
    let rest = old.get(at..)?;
    let part = &rest[..rest.floor_char_boundary(200)];
    if part.trim().is_empty() {
        return None;
    }
    let places = new.match_indices(part).map(|(i, _)| i);
    places.min_by_key(|i| i.abs_diff(at))
}

#[cfg(test)]
pub(crate) fn temp_dir(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("fc-test-{}-{n}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_found_again_after_what_was_before_it_changed() {
        let old = "one\ntwo\nthree\nfour";
        assert_eq!(find_again(old, 4, "one\ntwo\nthree"), Some(4));
        assert_eq!(find_again(old, 8, "[cut]\nthree\nfour\nfive"), Some(6));
        let twice = "ä\nthree\nfour. x\nthree\nfour";
        assert_eq!(find_again(old, 8, twice), Some(3));
        assert_eq!(find_again(old, 8, "gone"), None);
        assert_eq!(find_again(old, old.len(), "gone"), None);
    }
}
