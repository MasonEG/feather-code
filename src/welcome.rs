//! What an empty chat shows: the steps to a first message, or for someone who has sent one, only what is missing.
use crate::{icons, paint, theme::Theme, Action, Sender};
use fltk::{
    button::Button,
    draw,
    enums::{Align, Font, FrameType},
    frame::Frame,
    prelude::*,
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Folder {
    #[default]
    Chosen,
    /// The whole home folder, which is what a chat starts in until another one is chosen.
    Home,
    Missing,
}

/// What the text depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Nothing has been sent from this app yet.
    pub first: bool,
    /// Name of the chat's agent.
    pub agent: String,
    pub agent_ready: bool,
    /// Some agent can be used, though it need not be this one.
    pub any_ready: bool,
    /// Working folder, as shown.
    pub path: String,
    pub folder: Folder,
    pub ctrl_enter: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Agent,
    Folder,
    Message,
}

struct Row {
    step: Step,
    done: bool,
    title: &'static str,
    detail: String,
}

fn rows(f: &Facts) -> Vec<Row> {
    let mut out = Vec::new();
    if f.first || !f.agent_ready {
        out.push(Row {
            step: Step::Agent,
            done: f.agent_ready,
            title: if f.any_ready || f.first {
                "Connect an agent"
            } else {
                "No agent is connected"
            },
            detail: if f.agent_ready {
                format!(
                    "{} is set up. You can switch below the message box.",
                    f.agent
                )
            } else if f.any_ready {
                format!(
                    "{} is not set up. Set it up, or pick another agent below the message box.",
                    f.agent
                )
            } else {
                "Install Claude Code, Codex or Antigravity and sign in, or add an API endpoint."
                    .into()
            },
        });
    }
    if f.first || f.folder == Folder::Missing {
        out.push(Row {
            step: Step::Folder,
            done: f.folder == Folder::Chosen,
            title: "Choose a project folder",
            detail: match f.folder {
                Folder::Chosen => f.path.clone(),
                Folder::Home => "The agent would work in your whole home folder.".into(),
                Folder::Missing => format!("{} does not exist.", f.path),
            },
        });
    }
    if f.first {
        let key = if f.ctrl_enter { "Ctrl+Enter" } else { "Enter" };
        out.push(Row {
            step: Step::Message,
            done: false,
            title: "Write a message",
            detail: format!("{key} sends it. Type / for commands and @ to mention a file."),
        });
    }
    out
}

fn heading(f: &Facts) -> (&'static str, String) {
    if f.first {
        let text = "A few steps to your first chat with a coding agent.";
        ("Welcome to feather-code", text.into())
    } else {
        ("New chat", format!("{} · {}", f.agent, f.path))
    }
}

const KEYS: &str = "Ctrl+K  All commands      Ctrl+T  New tab      F10  Menu";
const PAD: i32 = 14;
const MARK: i32 = 18;
const MAX_W: i32 = 560;
/// Text narrower than this has its button below it instead of beside it.
const BESIDE: i32 = 200;

/// The parts from top to bottom, in window coordinates.
struct Plan {
    x: i32,
    w: i32,
    /// Left out, like the keys, where the height is needed for the steps.
    title: Option<i32>,
    card: (i32, i32),
    /// Top and height of each row, and the width of its text.
    rows: Vec<(i32, i32, i32)>,
    /// The buttons are below the text.
    stacked: bool,
    keys: Option<i32>,
}

fn title_size(t: &Theme) -> i32 {
    t.size + 7
}

fn button_label(step: &Step) -> &'static str {
    match step {
        Step::Agent => "Connections…",
        Step::Folder => "Choose folder…",
        Step::Message => "",
    }
}

fn plan(rows: &[Row], (x, y, w, h): (i32, i32, i32, i32), t: &Theme) -> Plan {
    let cw = (w - 24).clamp(60, MAX_W);
    let x = x + (w - cw) / 2;
    let line = t.size + 9;
    let head = title_size(t) + 10 + line;
    let buttons: Vec<i32> = rows
        .iter()
        .map(|r| match button_label(&r.step) {
            "" => 0,
            l => paint::button_width(l, t, false, 110) + PAD,
        })
        .collect();
    let full = (cw - 2 * PAD - MARK - 10).max(40);
    let stacked = buttons.iter().any(|b| *b > 0 && full - b < BESIDE);
    draw::set_font(Font::Helvetica, paint::control_size(t));
    let heights: Vec<(i32, i32)> = rows
        .iter()
        .zip(buttons)
        .map(|(r, button)| {
            let text_w = if stacked { full } else { full - button };
            let detail = draw::wrap_measure(&r.detail, text_w, false).1;
            let below = if stacked && button > 0 {
                paint::row_height(t) + 8
            } else {
                0
            };
            (line + detail + 4 + 2 * 9 + below, text_w)
        })
        .collect();
    let card_h: i32 = heights.iter().map(|r| r.0).sum();
    let gap = if rows.is_empty() { 0 } else { 16 };
    let keys_h = line + 14;
    let with_keys = head + gap + card_h + keys_h <= h;
    let with_head = rows.is_empty() || head + gap + card_h <= h;
    let above = if with_head { head + gap } else { 0 };
    let total = above + card_h + if with_keys { keys_h } else { 0 };
    let title = y + ((h - total) * 2 / 5).max(0);
    let card_y = title + above;
    let mut at = card_y;
    let rows = heights
        .into_iter()
        .map(|(rh, tw)| {
            at += rh;
            (at - rh, rh, tw)
        })
        .collect();
    Plan {
        x,
        w: cw,
        title: with_head.then_some(title),
        card: (card_y, card_h),
        rows,
        stacked,
        keys: with_keys.then_some(card_y + card_h + 14),
    }
}

pub struct Welcome {
    art: Frame,
    connect: Button,
    folder: Button,
    facts: Rc<RefCell<Facts>>,
    theme: Option<Theme>,
}

impl Welcome {
    pub fn new(tx: Sender) -> Self {
        let mut art = Frame::default();
        art.hide();
        let make = |step: Step, action| {
            let mut b = Button::default().with_label(button_label(&step));
            b.emit(tx, action);
            b.hide();
            b
        };
        Self {
            art,
            connect: make(Step::Agent, Action::Connections),
            folder: make(Step::Folder, Action::ChooseFolder),
            facts: Default::default(),
            theme: None,
        }
    }

    pub fn style(&mut self, t: &Theme) {
        self.theme = Some(t.clone());
        self.style_buttons();
        self.art.set_frame(FrameType::NoBox);
        let (facts, t) = (self.facts.clone(), t.clone());
        self.art.draw(move |f| {
            let area = (f.x(), f.y(), f.w(), f.h());
            draw::draw_rect_fill(area.0, area.1, area.2, area.3, t.color("bg"));
            draw::push_clip(area.0, area.1, area.2, area.3);
            paint_all(&facts.borrow(), area, &t);
            draw::pop_clip();
        });
    }

    /// The first thing left to do has the button in the accent color.
    fn style_buttons(&mut self) {
        let Some(t) = &self.theme else { return };
        let f = self.facts.borrow();
        paint::button(&mut self.connect, t, !f.agent_ready);
        let next = f.agent_ready && f.folder != Folder::Chosen;
        paint::button(&mut self.folder, t, next);
    }

    pub fn shown(&self) -> bool {
        self.art.visible()
    }

    pub fn set(&mut self, facts: Facts) {
        if *self.facts.borrow() == facts {
            return;
        }
        *self.facts.borrow_mut() = facts;
        self.style_buttons();
        if self.shown() {
            let a = &self.art;
            self.place(a.x(), a.y(), a.w(), a.h());
        }
    }

    pub fn hide(&mut self) {
        self.art.hide();
        self.connect.hide();
        self.folder.hide();
    }

    pub fn place(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let Some(t) = self.theme.clone() else { return };
        self.hide();
        self.art.resize(x, y, w, h);
        self.art.show();
        let rows = rows(&self.facts.borrow());
        let p = plan(&rows, (x, y, w, h), &t);
        let bh = paint::row_height(&t);
        for (r, (top, rh, _)) in rows.iter().zip(&p.rows) {
            let b = match r.step {
                Step::Agent => &mut self.connect,
                Step::Folder => &mut self.folder,
                Step::Message => continue,
            };
            let bw = paint::button_width(button_label(&r.step), &t, false, 110);
            let (bx, by) = if p.stacked {
                (p.x + PAD + MARK + 10, top + rh - 9 - bh)
            } else {
                (p.x + p.w - PAD - bw, top + (rh - bh) / 2)
            };
            // A very low window has no room for the last rows.
            if by + bh <= y + h {
                b.resize(bx, by, bw, bh);
                b.show();
            }
        }
        self.art.redraw();
    }
}

fn paint_all(f: &Facts, area: (i32, i32, i32, i32), t: &Theme) {
    let rows = rows(f);
    let p = plan(&rows, area, t);
    let dim = t.color("dim");
    let line = t.size + 9;
    if let Some(y) = p.title {
        let (title, sub) = heading(f);
        let big = title_size(t);
        draw::set_font(Font::HelveticaBold, big);
        let ink = t.color("heading");
        paint::label(title, p.x, y, p.w, big + 10, ink, Align::Center);
        draw::set_font(Font::Helvetica, t.size);
        let sub = paint::truncate(&sub, p.w);
        paint::label(&sub, p.x, y + big + 10, p.w, line, dim, Align::Center);
    }
    if !rows.is_empty() {
        let (y, h) = p.card;
        let (fill, edge) = (t.color("panel"), t.color("outline"));
        paint::surface(p.x, y, p.w, h, fill, edge, t.radius + 4);
    }
    for (i, (r, (top, _, text_w))) in rows.iter().zip(&p.rows).enumerate() {
        if i > 0 {
            draw::set_draw_color(t.color("outline"));
            draw::draw_line(p.x + PAD, *top, p.x + p.w - PAD, *top);
        }
        let (left, y) = (p.x + PAD, top + 9);
        let mark = y + (line - MARK) / 2;
        if r.done {
            icons::draw(icons::CHECK, left, mark, MARK, t.color("good"));
        } else if f.first {
            draw::set_draw_color(dim);
            draw::draw_arc(left, mark, MARK, MARK, 0., 360.);
            draw::set_font(Font::HelveticaBold, paint::hint_size(t));
            let number = (i + 1).to_string();
            paint::label(&number, left, mark, MARK, MARK, dim, Align::Center);
        } else {
            icons::draw(icons::FAILED, left, mark, MARK, t.color("bad"));
        }
        let left = left + MARK + 10;
        draw::set_font(Font::HelveticaBold, t.size);
        let ink = t.color("text");
        paint::label(r.title, left, y, *text_w, line, ink, Align::Left);
        draw::set_font(Font::Helvetica, paint::control_size(t));
        let align = Align::Left | Align::Top | Align::Wrap;
        let area = (left, y + line, *text_w, area.3);
        paint::label(&r.detail, area.0, area.1, area.2, area.3, dim, align);
    }
    if let Some(y) = p.keys {
        draw::set_font(Font::Helvetica, paint::hint_size(t));
        paint::label(KEYS, p.x, y, p.w, line, dim, Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_user_sees_every_step_and_others_only_what_is_missing() {
        let mut f = Facts {
            first: true,
            agent: "Claude".into(),
            folder: Folder::Home,
            ..Default::default()
        };
        let all = rows(&f);
        let steps: Vec<_> = all.iter().map(|r| &r.step).collect();
        assert_eq!(steps, [&Step::Agent, &Step::Folder, &Step::Message]);
        assert!(all.iter().all(|r| !r.done));
        assert!(all[0].detail.contains("API endpoint"));

        f.any_ready = true;
        assert!(rows(&f)[0].detail.starts_with("Claude is not set up"));
        (f.agent_ready, f.folder) = (true, Folder::Chosen);
        assert!(rows(&f)[0].done && rows(&f)[1].done);

        f.first = false;
        assert!(rows(&f).is_empty());
        // The home folder is a choice by then. One that is gone is not.
        f.folder = Folder::Home;
        assert!(rows(&f).is_empty());
        f.folder = Folder::Missing;
        assert_eq!(rows(&f)[0].step, Step::Folder);
        f.agent_ready = false;
        assert_eq!(rows(&f).len(), 2);
    }
}
