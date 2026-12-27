//! Finds the `/commands`, `@files` and `@folders` in a message.
use std::{ops::Range, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Command,
    File,
    Folder,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub kind: Kind,
    /// With the sign, and the quotes of a path that has spaces.
    pub range: Range<usize>,
}

/// Marks that can follow a link in a sentence without being part of it.
const AFTER: [char; 9] = ['.', ',', ';', ':', '!', '?', ')', '\'', '"'];

/// The words of `text` that begin with `sign`, with their place.
fn words(text: &str, sign: char) -> impl Iterator<Item = (usize, &str)> {
    text.char_indices().filter_map(move |(i, c)| {
        let starts = c == sign && !text[..i].ends_with(|c: char| !c.is_whitespace());
        starts.then(|| {
            let rest = &text[i..];
            (
                i,
                &rest[..rest.find(char::is_whitespace).unwrap_or(rest.len())],
            )
        })
    })
}

/// The longest form of `word` that `known` accepts, without the marks after it.
fn known_part<T>(word: &str, known: impl Fn(&str) -> Option<T>) -> Option<(usize, T)> {
    let mut word = word;
    loop {
        if word.len() < 2 {
            return None;
        }
        if let Some(found) = known(&word[1..]) {
            return Some((word.len(), found));
        }
        word = word.strip_suffix(AFTER)?;
    }
}

/// Every `/name` that `known` accepts, given without the slash, and what it says about it.
pub fn commands<T>(text: &str, known: impl Fn(&str) -> Option<T>) -> Vec<(Range<usize>, T)> {
    words(text, '/')
        .filter_map(|(i, word)| known_part(word, &known).map(|(len, t)| (i..i + len, t)))
        .collect()
}

/// All links in order. A command counts when it is `known`, a path when it is there, seen from `cwd`.
pub fn find(text: &str, cwd: &str, known: impl Fn(&str) -> bool) -> Vec<Link> {
    let path_kind = |path: &str| {
        // `@.` and `@..` are more likely the start of something.
        if path.chars().all(|c| c == '.' || c == '/') {
            return None;
        }
        let meta = Path::new(cwd).join(path).metadata().ok()?;
        Some(if meta.is_dir() {
            Kind::Folder
        } else {
            Kind::File
        })
    };
    let mut out: Vec<Link> = commands(text, |name| known(name).then_some(Kind::Command))
        .into_iter()
        .map(|(range, kind)| Link { kind, range })
        .collect();
    for (i, word) in words(text, '@') {
        let quoted = text[i + 1..].strip_prefix('"');
        let quoted = quoted.and_then(|q| q.split(['"', '\n']).next().zip(Some(q)));
        let found = match quoted {
            Some((path, q)) if q[path.len()..].starts_with('"') => {
                path_kind(path).map(|kind| (path.len() + 3, kind))
            }
            Some(_) => None,
            None => known_part(word, path_kind),
        };
        out.extend(found.map(|(len, kind)| Link {
            kind,
            range: i..i + len,
        }));
    }
    out.sort_by_key(|l| l.range.start);
    // A quoted path can have words in it that look like links.
    let mut end = 0;
    out.retain(|l| {
        let apart = l.range.start >= end;
        end = end.max(l.range.end);
        apart
    });
    out
}

/// The link that Backspace (or Delete, `forward`) at `caret` takes away.
pub fn hit(links: &[Link], caret: usize, forward: bool) -> Option<&Link> {
    links.iter().find(|l| {
        if forward {
            l.range.contains(&caret)
        } else {
            l.range.start < caret && caret <= l.range.end
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_link_in_a_message_is_found() {
        let root = crate::util::temp_dir("links");
        std::fs::create_dir_all(root.join("src/my dir/x ")).unwrap();
        std::fs::write(root.join("src/a.rs"), "").unwrap();
        std::fs::write(root.join("src/my dir/x /plan y.md"), "").unwrap();
        let known = |name: &str| matches!(name, "plan" | "kit:review" | "clear");
        let found = |text: &str| -> Vec<(Kind, String)> {
            let links = find(text, &root.to_string_lossy(), known);
            let part = |l: Link| (l.kind, text[l.range].to_owned());
            links.into_iter().map(part).collect()
        };
        use Kind::*;
        let link = |kind, text: &str| (kind, text.to_owned());
        assert_eq!(
            found("/plan with @src/a.rs, @src/ and /kit:review.\n/clear"),
            [
                link(Command, "/plan"),
                link(File, "@src/a.rs"),
                link(Folder, "@src/"),
                link(Command, "/kit:review"),
                link(Command, "/clear"),
            ]
        );
        assert_eq!(
            found("é @\"src/my dir/x /plan y.md\" @\"src/my dir\"!"),
            [
                link(File, "@\"src/my dir/x /plan y.md\""),
                link(Folder, "@\"src/my dir\"")
            ]
        );
        for plain in [
            "",
            "/",
            "@",
            "@.",
            "a/plan",
            "me@src",
            "/planet",
            "@none.rs",
            "@\"src",
            "/etc/hosts",
        ] {
            assert_eq!(found(plain), [], "{plain}");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_link_is_hit_from_inside_and_from_its_side() {
        let links = [Link {
            kind: Kind::File,
            range: 4..9,
        }];
        let at = |caret, forward| hit(&links, caret, forward).is_some();
        assert_eq!(
            [3, 4, 5, 9, 10].map(|c| at(c, false)),
            [false, false, true, true, false]
        );
        assert_eq!(
            [3, 4, 8, 9].map(|c| at(c, true)),
            [false, true, true, false]
        );
    }
}
