//! Modal command & slash-command palette (Ctrl+K, or `/` in an empty composer).
use crate::theme::Theme;
use fltk::{
    app,
    browser::HoldBrowser,
    enums::{CallbackTrigger, Event, FrameType, Key},
    input::Input,
    prelude::*,
    window::Window,
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone)]
pub struct Entry {
    pub title: String,
    pub group: String,
    pub shortcut: String,
    pub tag: String,
}

fn matches_query(entry: &Entry, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let hay = format!("{} {} {}", entry.group, entry.title, entry.shortcut).to_lowercase();
    q.split_whitespace().all(|w| hay.contains(w))
}

fn format_row(entry: &Entry) -> String {
    let esc = |s: &str| s.replace('@', "@@");
    let mut line = String::new();
    if !entry.group.is_empty() {
        line.push('[');
        line.push_str(&esc(&entry.group));
        line.push_str("]  ");
    }
    line.push_str(&esc(&entry.title));
    if !entry.shortcut.is_empty() {
        line.push_str("   ·   ");
        line.push_str(&esc(&entry.shortcut));
    }
    line
}

pub fn pick(title: &str, entries: &[Entry], theme: &Theme) -> Option<String> {
    let mut win = Window::new(0, 0, 560, 400, title).center_screen();
    win.make_modal(true);
    win.set_color(theme.color("bg"));

    let mut input = Input::new(10, 10, 540, 30, None);
    input.set_text_size(theme.size);
    input.set_color(theme.color("field"));
    input.set_text_color(theme.color("field_fg"));
    input.set_cursor_color(theme.color("cursor"));
    input.set_frame(FrameType::ThinDownBox);
    input.set_trigger(CallbackTrigger::Changed);

    let mut list = HoldBrowser::new(10, 48, 540, 342, None);
    list.set_color(theme.color("panel"));
    list.set_label_color(theme.color("text"));
    list.set_selection_color(theme.color("sel_bg"));
    list.set_text_size(theme.size);
    list.set_frame(FrameType::ThinDownBox);

    win.end();

    let all: Rc<Vec<Entry>> = Rc::new(entries.to_vec());
    let shown: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
    let picked: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));

    let mut populate = {
        let all = all.clone();
        let shown = shown.clone();
        let mut list = list.clone();
        move |query: &str| {
            list.clear();
            let mut idx = shown.borrow_mut();
            idx.clear();
            for (i, entry) in all.iter().enumerate() {
                if matches_query(entry, query) {
                    idx.push(i);
                    list.add(&format_row(entry));
                    if idx.len() >= 200 {
                        break;
                    }
                }
            }
            if !idx.is_empty() {
                list.select(1);
            }
        }
    };
    populate("");

    {
        let mut pop = populate;
        input.set_callback(move |inp| pop(&inp.value()));
    }

    let confirm = {
        let all = all.clone();
        let shown = shown.clone();
        let picked = picked.clone();
        let list = list.clone();
        let mut win = win.clone();
        move || {
            let line = list.value();
            if line > 0 {
                if let Some(&idx) = shown.borrow().get((line - 1) as usize) {
                    *picked.borrow_mut() = Some(all[idx].tag.clone());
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
                    Key::Enter | Key::KPEnter => {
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
            Event::KeyDown if matches!(app::event_key(), Key::Enter | Key::KPEnter) => {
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

    #[test]
    fn word_filter_matches_title_and_group() {
        let e = Entry {
            title: "Switch light and dark".into(),
            group: "view".into(),
            shortcut: "Ctrl+Shift+L".into(),
            tag: "theme".into(),
        };
        assert!(matches_query(&e, ""));
        assert!(matches_query(&e, "view dark"));
        assert!(matches_query(&e, "LIGHT"));
        assert!(!matches_query(&e, "session dark"));
    }
}
