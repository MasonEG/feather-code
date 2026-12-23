//! Private message queue for modal dialogs.
//!
//! `fltk::app::channel` is one global queue shared by every message type, and `recv` drops a message
//! whose type does not match. A dialog that used it would swallow the agent events meant for the main
//! loop. Only `Action` (the main loop) may use it; dialogs use this instead, so the main loop's messages
//! wait in their own queue until the dialog closes.
use fltk::{app, prelude::*};
use std::sync::mpsc;

pub struct Sender<T>(mpsc::Sender<T>);

// Not derived: that would ask for `T: Clone`.
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Sender<T> {
    /// Queues a message and wakes the UI loop. Does nothing once the dialog has closed.
    pub fn send(&self, msg: T) {
        if self.0.send(msg).is_ok() {
            app::awake();
        }
    }
}

pub struct Receiver<T>(mpsc::Receiver<T>);

impl<T> Receiver<T> {
    pub fn recv(&self) -> Option<T> {
        self.0.try_recv().ok()
    }
}

pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = mpsc::channel();
    (Sender(tx), Receiver(rx))
}

/// `WidgetExt::emit` for a dialog's own queue.
pub trait EmitTo {
    fn emit_to<T: Clone + 'static>(&mut self, tx: &Sender<T>, msg: T);
}

impl<W: WidgetExt> EmitTo for W {
    fn emit_to<T: Clone + 'static>(&mut self, tx: &Sender<T>, msg: T) {
        let tx = tx.clone();
        self.set_callback(move |_| tx.send(msg.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn only_action_uses_the_global_fltk_channel() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        assert!(files.len() > 10);
        // Assembled here so that this test does not find itself.
        let banned: Vec<String> = ["channel", "Sender", "Receiver"]
            .iter()
            .map(|name| format!("app::{name}"))
            .collect();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                for name in &banned {
                    for (at, _) in code.match_indices(name.as_str()) {
                        let rest = code[at + name.len()..].trim_start_matches("::");
                        assert!(
                            rest.starts_with("<Action>"),
                            "{}:{}: dialogs must use crate::modal::channel, not {name}: {line}",
                            file.display(),
                            n + 1
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn questions_and_alerts_go_through_prompt() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        // Assembled here so that this test does not find itself.
        let banned: Vec<String> = ["alert", "message", "choice", "input", "password"]
            .iter()
            .map(|name| format!("dialog::{name}"))
            .collect();
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for name in &banned {
                assert!(
                    !text.contains(name.as_str()),
                    "{}: use crate::prompt, not the unthemed {name}",
                    file.display()
                );
            }
        }
    }

    #[test]
    fn dialog_queues_are_separate_and_survive_a_closed_dialog() {
        let (a_tx, a_rx) = channel::<u32>();
        let (b_tx, b_rx) = channel::<&str>();
        a_tx.0.send(1).unwrap();
        b_tx.0.send("x").unwrap();
        a_tx.clone().0.send(2).unwrap();
        assert_eq!(b_rx.recv(), Some("x"));
        assert_eq!(b_rx.recv(), None);
        assert_eq!(
            (a_rx.recv(), a_rx.recv(), a_rx.recv()),
            (Some(1), Some(2), None)
        );
        drop(a_rx);
        a_tx.send(3);
    }
}
