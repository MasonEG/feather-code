//! Themed messages, questions and one-line inputs. They replace FLTK's own dialogs, which cannot
//! follow the theme. Text is taken as it is: nothing needs escaping or shortening first.
use crate::{paint, util::escape_label, Theme};
use fltk::{
    app,
    button::Button,
    enums::{Align, Event, Font, Key},
    frame::Frame,
    input::Input,
    prelude::*,
    text::{TextBuffer, TextDisplay, WrapMode},
};
use std::{cell::Cell, rc::Rc};

const PAD: i32 = 18;
const TEXT_W: i32 = 440;
/// Longer text scrolls instead of growing the window past the screen.
const MAX_TEXT_H: i32 = 280;
/// Nobody reads more than this in a message, and wrapping it all would be slow.
const MAX_TEXT: usize = 32 * 1024;

fn shorten(text: &str) -> String {
    if text.len() <= MAX_TEXT {
        return text.trim_end().to_owned();
    }
    format!("{}…", &text[..text.floor_char_boundary(MAX_TEXT)])
}

/// Shows `text` with `buttons`, the last of which is the main one. Returns the picked button and
/// the entered value, or `None` after Escape or a closed window.
fn run(title: &str, text: &str, value: Option<&str>, buttons: &[&str]) -> Option<(usize, String)> {
    let t = Theme::current();
    let text = shorten(text);
    let row = paint::row_height(&t);
    let size = paint::control_size(&t);

    fltk::draw::set_font(Font::Helvetica, size);
    let widest = text
        .lines()
        .take(200)
        .map(|l| fltk::draw::width(l) as i32 + 8)
        .max()
        .unwrap_or(0);
    let widths: Vec<i32> = buttons
        .iter()
        .enumerate()
        .map(|(i, b)| paint::button_width(b, &t, i + 1 == buttons.len(), 88))
        .collect();
    let buttons_w = widths.iter().sum::<i32>() + 8 * (widths.len() as i32 - 1);
    let least = if value.is_some() { TEXT_W } else { 280 };
    let inner = widest.clamp(least, TEXT_W.max(t.size * 36)).max(buttons_w);
    let label = escape_label(&text);
    let full_h = fltk::draw::wrap_measure(&label, inner - 6, true).1 + 6;
    let scrolls = full_h > MAX_TEXT_H;
    let text_h = full_h.clamp(size + 8, MAX_TEXT_H);
    let field_h = if value.is_some() { row + 8 } else { 0 };
    let win_w = inner + 2 * PAD;
    let win_h = PAD + text_h + field_h + 18 + row + PAD;

    let mut win = paint::dialog(win_w, win_h, title, &t);
    if scrolls {
        let mut view = TextDisplay::new(PAD, PAD, inner, text_h, None);
        let mut buf = TextBuffer::default();
        buf.set_text(&text);
        view.set_buffer(buf);
        view.wrap_mode(WrapMode::AtBounds, 0);
        paint::text_view(&mut view, &t, false);
    } else {
        let mut body = Frame::new(PAD, PAD, inner, text_h, None);
        body.set_label(&label);
        paint::caption(&mut body, &t);
        body.set_align(Align::Inside | Align::Left | Align::Top | Align::Wrap);
    }
    let mut field = value.map(|v| {
        let mut f = Input::new(PAD, PAD + text_h + 8, inner, row, None);
        paint::input(&mut f, &t);
        f.set_value(v);
        f.set_position(v.len() as i32).ok();
        f.set_mark(0).ok();
        f
    });

    let picked = Rc::new(Cell::new(None));
    let mut widgets = Vec::new();
    let mut x = win_w - PAD - buttons_w;
    for (i, (name, w)) in buttons.iter().zip(&widths).enumerate() {
        let mut b = Button::new(x, win_h - PAD - row, *w, row, None);
        b.set_label(name);
        paint::button(&mut b, &t, i + 1 == buttons.len());
        let picked = picked.clone();
        b.set_callback(move |b| {
            picked.set(Some(i));
            if let Some(mut w) = b.window() {
                w.hide();
            }
        });
        x += w + 8;
        widgets.push(b);
    }
    win.end();
    {
        let picked = picked.clone();
        let widgets = widgets.clone();
        let main = buttons.len() - 1;
        win.handle(move |w, ev| {
            if !matches!(ev, Event::KeyDown | Event::Shortcut) {
                return false;
            }
            match app::event_key() {
                Key::Enter | Key::KPEnter => {
                    let focused = widgets.iter().position(|b| b.has_focus());
                    picked.set(Some(focused.unwrap_or(main)));
                    w.hide();
                    true
                }
                Key::Escape => {
                    w.hide();
                    true
                }
                _ => false,
            }
        });
    }
    win.show();
    match &mut field {
        Some(f) => f.take_focus().ok(),
        None => widgets.last_mut().and_then(|b| b.take_focus().ok()),
    };
    while win.shown() {
        app::wait();
    }
    let result = picked
        .get()
        .map(|i| (i, field.map(|f| f.value()).unwrap_or_default()));
    app::delete_widget(win);
    result
}

/// Something worth knowing.
pub fn message(text: &str) {
    run("feather-code", text, None, &["OK"]);
}

/// Something that went wrong.
pub fn alert(text: &str) {
    run("Something went wrong", text, None, &["OK"]);
}

/// Asks before doing `action`.
pub fn confirm(text: &str, cancel: &str, action: &str) -> bool {
    run("Please confirm", text, None, &[cancel, action]).is_some_and(|(i, _)| i == 1)
}

/// Which of two actions to take: 1 or 2, or `None` for neither. `first` is the main one.
pub fn choose(text: &str, cancel: &str, first: &str, second: &str) -> Option<i32> {
    match run("Please choose", text, None, &[cancel, second, first])?.0 {
        1 => Some(2),
        2 => Some(1),
        _ => None,
    }
}

/// Asks for one line of text.
pub fn input(text: &str, value: &str) -> Option<String> {
    let (i, value) = run("feather-code", text, Some(value), &["Cancel", "OK"])?;
    (i == 1).then_some(value)
}
