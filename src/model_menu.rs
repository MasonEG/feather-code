//! The menu of the button under the message box that sets the model and its effort. It lies inside
//! the main window, so it opens beside its button on Wayland too. A click beside it closes it.
use crate::{
    chat_layout::Rect,
    model_picker::{display_model_value, matches_model_query, normalize_model_value},
    paint, preview,
    theme::{mix, Theme},
};
use fltk::{
    app,
    browser::HoldBrowser,
    draw::*,
    enums::{Align, CallbackTrigger, Event, Font, Key},
    frame::Frame,
    input::Input,
    prelude::*,
    window::Window,
};
use std::{cell::RefCell, rc::Rc};

const WIDTH: i32 = 380;
const PAD: i32 = 12;
const MAX_LIST_H: i32 = 260;

/// The values of a setting with their names.
pub type Choices = Vec<(String, String)>;

struct State {
    models: Vec<String>,
    shown: Vec<String>,
    model: String,
    efforts: Choices,
    effort: String,
    /// The model was picked since the efforts were last looked up.
    picked: bool,
    done: bool,
}

impl State {
    fn search(&mut self, query: &str) {
        let query = query.trim();
        self.shown = self
            .models
            .iter()
            .filter(|m| matches_model_query(display_model_value(m), query))
            .cloned()
            .collect();
        // A model that is not in the list can be typed.
        if self.shown.is_empty() {
            self.shown.push(normalize_model_value(query));
        }
    }

    fn pick(&mut self, line: i32) -> bool {
        let Some(model) = self.shown.get((line - 1).max(0) as usize) else {
            return false;
        };
        self.model = model.clone();
        self.picked = true;
        true
    }

    fn step_effort(&mut self, forward: bool) {
        let at = self.efforts.iter().position(|e| e.0 == self.effort);
        let at = at.unwrap_or(0) as i32 + if forward { 1 } else { -1 };
        if let Some(e) = self.efforts.get(at.max(0) as usize) {
            self.effort = e.0.clone();
        }
    }
}

/// The name of an effort for a label: "Medium" for "medium".
pub fn effort_name(name: &str) -> String {
    let mut chars = name.chars();
    match (name, chars.next()) {
        ("xhigh", _) => "Extra".into(),
        (_, Some(first)) => first.to_uppercase().chain(chars).collect(),
        _ => String::new(),
    }
}

/// Puts `n` cells into rows of `w`, each at least `cell` wide. Returns the columns and rows.
fn grid(n: i32, w: i32, cell: i32) -> (i32, i32) {
    let columns = (w / cell.max(1)).clamp(1, n.max(1));
    (columns, (n + columns - 1) / columns)
}

/// Shows the menu above `anchor`, a place in `parent`, until it is closed. Returns the model and
/// the effort, which are the given ones when nothing was picked.
pub fn pick(
    parent: &Window,
    anchor: Rect,
    current: (&str, &str),
    models: &[String],
    efforts: impl Fn(&str) -> Choices,
    t: &Theme,
) -> (String, String) {
    let (w, h) = (parent.w(), parent.h());
    let mut all = vec![String::new()];
    for m in models.iter().map(|m| m.trim()) {
        if !m.is_empty() && !all.iter().any(|x| x == m) {
            all.push(m.into());
        }
    }
    let state = Rc::new(RefCell::new(State {
        models: all,
        shown: Vec::new(),
        model: current.0.into(),
        efforts: efforts(current.0),
        effort: current.1.into(),
        picked: false,
        done: false,
    }));

    let width = WIDTH.min(w - 16);
    let inner = width - 2 * PAD;
    let field_h = paint::row_height(t);
    let title_h = t.size + 10;
    let cell_h = t.size + 14;
    let (columns, rows) = {
        let s = state.borrow();
        let cell = s.efforts.iter().map(|e| {
            paint::measure_text(&effort_name(&e.1), Font::Helvetica, paint::control_size(t)) + 10
        });
        match s.efforts.len() as i32 {
            0 => (1, 0),
            n => grid(n, inner, cell.max().unwrap_or(1)),
        }
    };
    let effort_h = if rows > 0 {
        title_h + rows * cell_h + 6
    } else {
        0
    };
    let fixed = 2 * PAD + field_h + 8 + effort_h;
    set_font(Font::Helvetica, paint::control_size(t));
    let wanted = state.borrow().models.len() as i32 * height() + 6;
    let list_h = wanted
        .min(MAX_LIST_H)
        .min(anchor.y - 6 - 8 - fixed)
        .max(3 * height() + 6);
    let full = fixed + list_h;
    let x = anchor.x.clamp(8, (w - width - 8).max(8));
    let card = Rect::new(x, (anchor.y - 6 - full).max(8), width, full);

    let mut back = preview::backdrop(parent, 0);
    parent.begin();
    let mut win = Window::new(0, 0, w, h, None);
    let mut canvas = Frame::new(0, 0, w, h, None);
    let mut y = card.y + PAD;
    let left = card.x + PAD;
    let mut search = Input::new(left, y, inner, field_h, None);
    y += field_h + 8;
    let mut list = HoldBrowser::new(left, y, inner, list_h, None);
    y += list_h;
    let mut strip = Frame::new(left, y + title_h, inner, rows * cell_h, None);
    win.end();
    parent.end();

    let theme = t.clone();
    canvas.draw(move |f| {
        draw_rect_fill(0, 0, f.w(), f.h(), theme.color("bg"));
        if let Some(back) = &mut back {
            back.draw(0, 0, f.w(), f.h());
        }
        let (fill, line) = (theme.color("panel"), theme.color("outline"));
        paint::surface(card.x, card.y, card.w, card.h, fill, line, 12);
        if rows > 0 {
            set_font(Font::HelveticaBold, paint::hint_size(&theme));
            let dim = theme.color("dim");
            paint::label("Effort", left + 2, y + 3, inner, title_h, dim, Align::Left);
        }
    });
    let st = state.clone();
    canvas.handle(move |_, e| {
        let (x, y) = app::event_coords();
        if e == Event::Push && !card.has(x, y) {
            st.borrow_mut().done = true;
        }
        // Nothing below the menu may react.
        matches!(
            e,
            Event::Push | Event::Released | Event::Drag | Event::MouseWheel | Event::Enter
        )
    });

    paint::restyle_input(&mut search, t);
    paint::placeholder(&mut search, t, "Search models");
    search.set_trigger(CallbackTrigger::Changed);
    paint::list_or(&mut list, t, "No matching models");

    let fill_list = |s: &State, list: &mut HoldBrowser| {
        list.clear();
        for m in &s.shown {
            list.add(&display_model_value(m).replace('@', "@@"));
        }
        let at = s.shown.iter().position(|m| *m == s.model).unwrap_or(0) as i32 + 1;
        list.select(at);
        list.middle_line(at);
    };
    {
        let mut s = state.borrow_mut();
        s.search("");
        fill_list(&s, &mut list);
    }
    let (st, mut rows_of) = (state.clone(), list.clone());
    search.set_callback(move |i| {
        let mut s = st.borrow_mut();
        s.search(&i.value());
        fill_list(&s, &mut rows_of);
    });
    let (st, mut rows_of, mut efforts_of) = (state.clone(), list.clone(), strip.clone());
    search.handle(move |i, e| {
        if e != Event::KeyDown {
            return false;
        }
        let mut s = st.borrow_mut();
        let line = rows_of.value();
        let mut go = |by: i32| {
            let line = (line + by).clamp(1, rows_of.size().max(1));
            rows_of.select(line);
            rows_of.make_visible(line);
        };
        match app::event_key() {
            Key::Down => go(1),
            Key::Up => go(-1),
            Key::PageDown => go(8),
            Key::PageUp => go(-8),
            Key::Enter | Key::KPEnter => {
                s.pick(line);
                s.done = true;
            }
            Key::Escape => s.done = true,
            k @ (Key::Left | Key::Right) if i.value().is_empty() => {
                s.step_effort(k == Key::Right);
                efforts_of.redraw();
            }
            _ => return false,
        }
        true
    });
    let st = state.clone();
    list.set_callback(move |b| {
        st.borrow_mut().pick(b.value());
    });
    let st = state.clone();
    list.handle(move |_, e| {
        let escape = e == Event::KeyDown && app::event_key() == Key::Escape;
        st.borrow_mut().done |= escape;
        escape
    });

    let cell_at = move |f: &Frame, i: i32| {
        let (column, row) = (i % columns, i / columns);
        let edge = |c: i32| f.x() + f.w() * c / columns;
        let x = edge(column);
        Rect::new(x, f.y() + row * cell_h, edge(column + 1) - x, cell_h)
    };
    let (st, theme) = (state.clone(), t.clone());
    strip.draw(move |f| {
        let s = st.borrow();
        let (panel, text) = (theme.color("panel"), theme.color("text"));
        draw_rect_fill(f.x(), f.y(), f.w(), f.h(), panel);
        paint::surface(
            f.x(),
            f.y(),
            f.w(),
            f.h(),
            theme.color("field"),
            theme.color("outline"),
            theme.radius,
        );
        set_font(Font::Helvetica, paint::control_size(&theme));
        let on = s.efforts.iter().position(|e| e.0 == s.effort).unwrap_or(0);
        for (i, (_, name)) in s.efforts.iter().enumerate() {
            let r = cell_at(f, i as i32);
            let over = app::event_inside(r.x, r.y, r.w, r.h);
            let ink = if i == on {
                let fill = theme.color("sel_bg");
                paint::surface(r.x + 2, r.y + 2, r.w - 4, r.h - 4, fill, fill, theme.radius);
                theme.color("sel_fg")
            } else if over {
                text
            } else {
                mix(text, panel, 0.65)
            };
            let name = paint::truncate(&effort_name(name), r.w - 6);
            paint::label(&name, r.x, r.y, r.w, r.h, ink, Align::Center);
        }
    });
    let st = state.clone();
    strip.handle(move |f, e| match e {
        Event::Enter | Event::Leave | Event::Move => {
            f.redraw();
            true
        }
        Event::Push => {
            let mut s = st.borrow_mut();
            let (x, y) = app::event_coords();
            let hit = (0..s.efforts.len()).find(|i| cell_at(f, *i as i32).has(x, y));
            if let Some(i) = hit {
                s.effort = s.efforts[i].0.clone();
            }
            f.redraw();
            true
        }
        _ => false,
    });

    win.show();
    search.take_focus().ok();
    // The picture behind the menu fits this size only.
    while !win.was_deleted() && win.shown() && (parent.w(), parent.h()) == (w, h) {
        if !app::wait() {
            break;
        }
        let picked = std::mem::take(&mut state.borrow_mut().picked);
        if picked {
            let mut s = state.borrow_mut();
            s.efforts = efforts(&s.model);
            if !s.efforts.iter().any(|e| e.0 == s.effort) {
                s.effort.clear();
            }
            // Without efforts there is nothing more to set.
            s.done |= s.efforts.is_empty() || rows == 0;
            strip.redraw();
        }
        if state.borrow().done {
            break;
        }
        if picked {
            search.take_focus().ok();
        }
    }
    if !win.was_deleted() {
        win.hide();
        app::delete_widget(win);
    }
    let s = state.borrow();
    (s.model.clone(), s.effort.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_model_can_be_picked() {
        let mut s = State {
            models: vec![String::new(), "opus".into(), "sonnet".into()],
            shown: Vec::new(),
            model: "opus".into(),
            efforts: vec![
                (String::new(), "Default".into()),
                ("low".into(), "low".into()),
            ],
            effort: String::new(),
            picked: false,
            done: false,
        };
        s.search("son");
        assert_eq!(s.shown, ["sonnet"]);
        s.search(" my-model ");
        assert!(s.pick(1) && s.picked);
        assert_eq!(s.model, "my-model");
        s.step_effort(false);
        assert_eq!(s.effort, "");
        s.step_effort(true);
        s.step_effort(true);
        assert_eq!(s.effort, "low");
    }

    #[test]
    fn efforts_wrap_when_they_do_not_fit() {
        assert_eq!(grid(6, 356, 59), (6, 1));
        assert_eq!(grid(6, 356, 90), (3, 2));
        assert_eq!(grid(2, 356, 900), (1, 2));
        assert_eq!(effort_name("medium"), "Medium");
        assert_eq!(effort_name(""), "");
    }
}
