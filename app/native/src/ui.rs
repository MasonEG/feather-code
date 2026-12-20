use crate::{app, backends, navigation::Navigation, paint, Action, Key, Sender, Tab, Theme};
use fltk::{
    button::Button,
    draw,
    enums::{Align, CallbackTrigger, Event, FrameType, Shortcut},
    frame::Frame,
    image::PngImage,
    input::{Input, MultilineInput},
    menu::{Choice, MenuBar, MenuFlag},
    misc::InputChoice,
    prelude::*,
    window::Window,
};

pub struct Ui {
    pub window: Window,
    pub message: MultilineInput,
    pub cwd: Input,
    pub agent: InputChoice,
    pub model: InputChoice,
    pub backend: Choice,
    pub mode: Choice,
    effort: Choice,
    effort_values: Vec<String>,
    pub filter: Input,
    pub nav: Navigation,
    pub sidebar_width: Option<i32>,
    pub right: Option<usize>,
    memory: Frame,
    menu: MenuBar,
    filter_label: Frame,
    pane_titles: [Frame; 2],
    toggle: Button,

    attach: Button,
    send: Button,
    stop: Button,
    folder: Button,
    status: Frame,
}

fn button(label: &str, tip: &str, tx: Sender, action: Action) -> Button {
    let mut b = Button::default().with_label(label);
    b.set_tooltip(tip);
    b.emit(tx, action);
    b
}

// FLTK routes DndRelease and the subsequent Paste to the child under the pointer.
pub fn file_drop(tx: Sender) -> impl FnMut(Event) -> bool {
    let mut drop_pos = None;
    move |e| match e {
        Event::DndEnter | Event::DndDrag => true,
        Event::DndRelease => {
            drop_pos = Some(app::event_coords());
            true
        }
        Event::DndLeave => {
            drop_pos = None;
            true
        }
        Event::Paste if drop_pos.is_some() => {
            let (x, y) = drop_pos.take().unwrap();
            tx.send(Action::DropFiles(x, y, app::event_text()));
            true
        }
        _ => false,
    }
}

impl Ui {
    pub fn new(tx: Sender) -> Self {
        let mut window = Window::new(90, 90, 1150, 730, "feather-code");
        window.set_icon(PngImage::from_data(include_bytes!("../../src-tauri/icons/icon.png")).ok());
        window.size_range(740, 410, 0, 0);
        window.make_resizable(true);
        window.resize_callback(move |_, _, _, _, _| tx.send(Action::Resize));
        window.set_callback(move |_| {
            if app::event() == Event::Shortcut && app::event_key() == Key::Escape {
                tx.send(Action::Stop);
            } else {
                tx.send(Action::Quit);
            }
        });
        let mut window_drop = file_drop(tx);
        window.handle(move |_, e| window_drop(e));
        let toggle = button("◧", "Toggle sidebar (Ctrl+B)", tx, Action::Sidebar);
        let mut menu = MenuBar::default();
        let ctrl = Shortcut::Ctrl;
        let shift = ctrl | Shortcut::Shift;
        for (label, key, action) in [
            ("Session/New tab", ctrl | 't', Action::New),
            ("Session/Close tab", ctrl | 'w', Action::Close),
            ("Session/Reopen closed tab", shift | 't', Action::Reopen),
            ("Session/Next tab", ctrl | Key::Tab, Action::Next),
            ("Session/Previous tab", shift | Key::Tab, Action::Previous),
            ("Session/Rename tab", Shortcut::None, Action::Rename),
            ("Session/Attach files", shift | 'a', Action::Attach),
            ("Session/Clear attachments", Shortcut::None, Action::Clear),
            ("Session/Copy transcript", Shortcut::None, Action::Copy),
            ("Session/Save transcript", ctrl | 's', Action::Save),
            ("Session/Quit", ctrl | 'q', Action::Quit),
            (
                "View/Refresh saved sessions",
                Shortcut::None,
                Action::Refresh,
            ),
            ("View/Toggle split", ctrl | '\\', Action::Split),
            ("View/Move to other pane", shift | 'm', Action::MovePane),
            (
                "Session/Tab actions",
                Shortcut::Shift | Key::F10,
                Action::TabMenu,
            ),
            ("View/Toggle sidebar", ctrl | 'b', Action::Sidebar),
            ("View/Filter sessions", ctrl | 'f', Action::FocusFilter),
            ("View/Find in transcript", shift | 'f', Action::Find),
            (
                "View/Switch light and dark",
                shift | 'l',
                Action::ToggleTheme,
            ),
            ("Agent/Interrupt", Shortcut::None, Action::Stop),
            ("Agent/Restart", Shortcut::None, Action::Restart),
            ("Agent/Settings and themes", ctrl | ',', Action::Settings),
        ] {
            menu.add_emit(label, key, MenuFlag::Normal, tx, action);
        }
        let filter_label = Frame::default().with_label("Filter");
        let mut filter = Input::default();
        filter.set_tooltip("Filter saved Claude sessions (Ctrl+F)");
        filter.set_trigger(CallbackTrigger::Changed);
        filter.emit(tx, Action::Filter);
        filter.handle(move |_, e| {
            let key = app::event_key();
            if e == Event::KeyDown
                && matches!(
                    key,
                    Key::Up | Key::Down | Key::Enter | Key::KPEnter | Key::Escape
                )
            {
                tx.send(Action::FilterKey(key));
                return true;
            }
            false
        });
        let nav = Navigation::new(tx);
        let pane_titles = std::array::from_fn(|_| {
            let mut title = Frame::default();
            title.set_align(Align::Left | Align::Inside | Align::Clip);
            title.set_frame(FrameType::FlatBox);
            title.hide();
            title
        });
        let mut memory = Frame::default();
        memory.set_align(Align::Right | Align::Inside | Align::Clip);
        let mut message = MultilineInput::default();
        message.set_wrap(true);
        message.set_tooltip("Enter sends, Shift+Enter adds a line");
        let mut message_drop = file_drop(tx);
        message.handle(move |_, ev| {
            if message_drop(ev) {
                return true;
            }
            if ev == Event::KeyDown
                && matches!(app::event_key(), Key::Enter | Key::KPEnter)
                && !app::is_event_shift()
            {
                tx.send(Action::Send);
                true
            } else {
                false
            }
        });
        let mut backend = Choice::default();
        backend.add_choice("Claude|Codex|ACP");
        backend.emit(tx, Action::Backend);
        let mut cwd = Input::default();
        cwd.set_tooltip("Working folder");
        let mut agent = InputChoice::default();
        agent.set_tooltip("Claude agent");
        let mut model = InputChoice::default();
        model.set_tooltip("Model ID (blank for default)");
        model.set_trigger(CallbackTrigger::Release | CallbackTrigger::EnterKey);
        model
            .input()
            .set_trigger(CallbackTrigger::Release | CallbackTrigger::EnterKey);
        model.emit(tx, Action::Model);
        let mut effort = Choice::default();
        effort.set_tooltip("Reasoning effort");
        effort.emit(tx, Action::Effort);
        let mode = Choice::default();
        let send = button("Send", "Send or queue (Enter)", tx, Action::Send);
        let stop = button("Stop", "Interrupt (Esc)", tx, Action::Stop);
        let attach = button("Attach", "Attach files", tx, Action::Attach);
        let folder = button("…", "Choose folder", tx, Action::ChooseFolder);
        let mut status = Frame::default();
        status.set_align(Align::Left | Align::Inside | Align::Clip);
        window.end();
        Self {
            window,
            message,
            cwd,
            agent,
            model,
            backend,
            mode,
            effort,
            effort_values: Vec::new(),
            filter,
            nav,
            sidebar_width: None,
            right: None,
            memory,
            menu,
            filter_label,
            pane_titles,
            toggle,

            attach,
            send,
            stop,
            folder,
            status,
        }
    }

    pub fn style(&mut self, t: &Theme) {
        self.window.set_color(t.color("bg"));
        for mut widget in self.window.clone().into_iter() {
            widget.set_label_size(t.size);
            widget.set_label_color(t.color("text"));
            widget.set_color(t.color("panel"));
            widget.set_selection_color(t.color("sel_bg"));
            widget.set_frame(FrameType::FlatBox);
        }
        self.nav.style(t);
        for b in [
            &mut self.stop,
            &mut self.attach,
            &mut self.folder,
            &mut self.toggle,
        ] {
            paint::button(b, t, false);
        }
        paint::button(&mut self.send, t, true);
        for mut field in [self.cwd.clone(), self.filter.clone()] {
            field.set_text_size(t.size - 1);
            field.set_text_color(t.color("field_fg"));
            field.set_frame(FrameType::ThinDownBox);
            field.set_color(t.color("field"));
            field.set_cursor_color(t.color("cursor"));
        }
        for pick in [&mut self.model, &mut self.agent] {
            pick.set_frame(FrameType::ThinDownBox);
            pick.set_color(t.color("button"));
            pick.input().set_color(t.color("button"));
            pick.input().set_text_color(t.color("button_fg"));
            pick.input().set_text_size(t.size - 1);
            pick.menu_button().set_label_color(t.color("dim"));
            pick.menu_button().set_text_size(t.size - 1);
        }
        self.message.set_frame(FrameType::ThinDownBox);
        self.message.set_text_size(t.size);
        self.message.set_color(t.color("field"));
        self.message.set_cursor_color(t.color("cursor"));
        self.message.set_text_color(t.color("field_fg"));
        for frame in [&mut self.status, &mut self.memory, &mut self.filter_label] {
            frame.set_label_color(t.color("dim"));
            frame.set_label_size(t.size - 2);
        }
        self.filter_label.set_label("Filter");
        self.menu.set_text_size(t.size - 1);
        self.menu.set_text_color(t.color("text"));
        for choice in [&mut self.backend, &mut self.mode, &mut self.effort] {
            choice.set_text_size(t.size - 1);
            choice.set_text_color(t.color("text"));
            choice.set_frame(FrameType::ThinUpBox);
            let theme = t.clone();
            choice.draw(move |w| {
                let (x, y, width, h) = (w.x(), w.y(), w.w(), w.h());
                paint::surface(
                    x,
                    y,
                    width,
                    h,
                    theme.color("button"),
                    theme.color(if w.has_focus() { "accent" } else { "outline" }),
                    theme.radius,
                );
                draw::set_font(fltk::enums::Font::Helvetica, theme.size - 1);
                let value = w.choice().unwrap_or_default();
                let text = match value.as_str() {
                    "workspace-write" => "Workspace write",
                    "read-only" => "Read only",
                    "danger-full-access" => "Full access",
                    "default" => "Ask first",
                    "acceptEdits" => "Accept edits",
                    "bypassPermissions" => "Bypass",
                    "auto" => "Auto",
                    "plan" => "Plan",
                    _ => &value,
                };
                paint::label(
                    &paint::truncate(text, width - 28),
                    x + 8,
                    y,
                    width - 26,
                    h,
                    theme.color(if w.active() { "text" } else { "dim" }),
                    Align::Left,
                );
                draw::set_draw_color(theme.color("dim"));
                let cx = x + width - 12;
                let cy = y + h / 2;
                draw::draw_line(cx - 4, cy - 2, cx, cy + 2);
                draw::draw_line(cx, cy + 2, cx + 4, cy - 2);
            });
        }
    }

    pub fn update_models(&mut self, tab: &Tab) {
        let s = &tab.session;
        let selected = self.model.value().unwrap_or_default();
        self.model.clear();
        self.model.add("Default");
        let names = match s.backend.as_str() {
            "codex" => backends::codex::models(),
            "claude" if tab.models.is_empty() => vec![
                "opus".into(),
                "sonnet".into(),
                "haiku".into(),
                "fable".into(),
            ],
            _ => tab.models.clone(),
        };
        for name in names {
            self.model.add(&name);
        }
        self.model.set_value(&selected);
    }

    pub fn update_efforts(&mut self, s: &crate::session::Session) {
        let choices: Vec<(String, String)> = if s.backend == "acp" {
            s.acp_effort["choices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| Some((o["value"].as_str()?.into(), o["name"].as_str()?.into())))
                .collect()
        } else {
            let levels = if s.backend == "codex" {
                let model = if s.model.is_empty() {
                    "default"
                } else {
                    &s.model
                };
                backends::codex::model_efforts()
                    .remove(model)
                    .unwrap_or_else(|| ["low", "medium", "high"].map(String::from).to_vec())
            } else {
                let model = if s.model.is_empty() {
                    "default"
                } else {
                    &s.model
                };
                s.claude_efforts[model]
                    .as_array()
                    .map(|levels| {
                        levels
                            .iter()
                            .filter_map(|level| level.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_else(|| {
                        ["low", "medium", "high", "xhigh", "max"]
                            .map(String::from)
                            .to_vec()
                    })
            };
            if levels.is_empty() {
                Vec::new()
            } else {
                std::iter::once((String::new(), "Effort: default".into()))
                    .chain(levels.into_iter().map(|level| {
                        let label = format!("Effort: {level}");
                        (level, label)
                    }))
                    .collect()
            }
        };
        self.effort.clear();
        self.effort_values.clear();
        for (value, label) in choices {
            let label = label
                .replace(['|', '\t'], " ")
                .replace('\\', "\\\\")
                .replace('/', "\\/")
                .replace('&', "&&");
            self.effort.add_choice(&label);
            self.effort_values.push(value);
        }
        let current = if s.backend == "acp" {
            s.acp_effort["current"].as_str().unwrap_or_default()
        } else {
            &s.effort
        };
        self.effort.set_value(
            self.effort_values
                .iter()
                .position(|v| v == current)
                .unwrap_or(0) as i32,
        );
    }

    pub fn effort_value(&self) -> Option<&str> {
        self.effort_values
            .get(self.effort.value() as usize)
            .map(String::as_str)
    }

    pub fn load(&mut self, tab: &Tab) {
        let s = &tab.session;
        self.backend.set_value(match s.backend.as_str() {
            "claude" => 0,
            "codex" => 1,
            _ => 2,
        });
        self.cwd.set_value(&s.cwd);
        self.update_models(tab);
        self.model.set_value(if s.model.is_empty() {
            "Default"
        } else {
            &s.model
        });
        self.update_efforts(s);
        self.agent.clear();
        self.agent.add("Default agent");
        if s.backend == "claude" {
            for a in crate::agents::scan(&s.cwd) {
                if let Some(name) = a["name"].as_str() {
                    self.agent.add(name);
                }
            }
        }
        self.agent.set_value(if s.agent.is_empty() {
            "Default agent"
        } else {
            &s.agent
        });
        self.mode.clear();
        let modes: &[&str] = match s.backend.as_str() {
            "codex" => &["read-only", "workspace-write", "danger-full-access"],
            "claude" => &[
                "default",
                "acceptEdits",
                "auto",
                "plan",
                "bypassPermissions",
            ],
            _ => &["Default"],
        };
        self.mode.add_choice(&modes.join("|"));
        self.mode
            .set_value(modes.iter().position(|m| *m == s.mode).unwrap_or(0) as i32);
        self.message.set_value(&s.draft);
        self.lock_options(s.live.is_some());
    }

    pub fn lock_options(&mut self, locked: bool) {
        for mut w in [
            self.cwd.as_base_widget(),
            self.folder.as_base_widget(),
            self.agent.as_base_widget(),
            self.backend.as_base_widget(),
        ] {
            if locked {
                w.deactivate()
            } else {
                w.activate()
            }
        }
    }

    pub fn status(&mut self, tab: &Tab, mem: &str) {
        let s = &tab.session;
        let state = if tab.replay.is_some() {
            "Loading history"
        } else if s.running {
            "Running"
        } else {
            "Ready"
        };
        let queue = if s.queue.is_empty() {
            String::new()
        } else {
            format!("   {} queued", s.queue.len())
        };
        let files = s
            .attachments
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        self.memory.set_label(&format!("{mem}   "));
        self.status.set_label(&format!(
            "   {}   ·   {state}{queue}   {}",
            s.backend,
            files.replace('@', "@@")
        ));
        self.attach.set_label(&if files.is_empty() {
            "Attach".into()
        } else {
            format!("Files {}", s.attachments.len())
        });
        self.send
            .set_label(if s.running { "Queue" } else { "Send" });
        if s.running {
            self.stop.activate()
        } else {
            self.stop.deactivate()
        }
    }

    pub fn layout(
        &mut self,
        tabs: &mut [Tab],
        active: usize,
        peer: Option<usize>,
        side: bool,
        t: &Theme,
    ) {
        let w = self.window.w();
        let h = self.window.h();
        let row = t.size + 12;
        let bar = row + 3;
        let x = if side {
            self.sidebar_width
                .unwrap_or((w / 4).clamp(176, 300))
                .clamp(150, 520)
                .min(w - 530)
        } else {
            0
        };
        let top = bar + 5;
        let menu_w = 13 * t.size + 12;
        self.toggle.resize(5, 4, 32, row);
        self.menu.resize(41, 4, menu_w, row);
        self.folder.resize(45 + menu_w, 4, 32, row);
        self.cwd.resize(81 + menu_w, 4, w - 87 - menu_w, row);
        let status_h = t.size + 7;
        self.nav
            .layout(tabs, active, peer, (x, top, w, h - top - status_h), t);
        if side {
            let lw = t.size * 3 + 3;
            self.filter_label.resize(0, top, lw, bar);
            self.filter_label.show();
            self.filter.resize(lw, top + 2, x - lw - 5, bar - 4);
            self.filter.show();
        } else {
            self.filter_label.hide();
            self.filter.hide();
        }
        let left = x + 9;
        let space = w - left - 9;
        let options = h - status_h - row - 6;
        let compose = options - 2 * row - 3;
        let mut y = top + bar + 7;
        let title_h = t.size + 5;
        if peer.is_some() {
            y += title_h + 3;
        } else {
            for title in &mut self.pane_titles {
                title.hide();
            }
        }
        let active_id = tabs[active].id;
        let right_active = peer.is_some() && self.right == Some(active_id);
        for tab in tabs.iter_mut() {
            let Some(log) = &mut tab.log else { continue };
            let current = tab.id == active_id;
            if !current && peer != Some(tab.id) {
                log.display.hide();
                continue;
            }
            let width = if peer.is_some() {
                (space - 12) / 2
            } else {
                space
            };
            let pos = if current == right_active {
                left + width + 12
            } else {
                left
            };
            if peer.is_some() {
                let title = &mut self.pane_titles[usize::from(pos != left)];
                title.resize(pos, y - title_h - 3, width, title_h);
                title.set_color(t.color(if current { "sel_bg" } else { "panel" }));
                title.set_label_color(t.color(if current { "sel_fg" } else { "dim" }));
                title.set_label_size(t.size - 2);
                let name = if tab.session.title.is_empty() {
                    &tab.session.cwd
                } else {
                    &tab.session.title
                };
                title.set_label(&format!(
                    "  {}   ·   {}",
                    tab.session.backend,
                    name.replace('@', "@@")
                ));
                title.show();
            }
            let follow = log.display.w() != width && log.following();
            log.display.resize(pos, y, width, compose - y - 6);
            if follow {
                log.scroll_to_end();
            }
            log.display.show();
        }
        self.message.resize(left, compose, space, 2 * row - 2);
        let tab = &tabs[active];
        let acp = tab.session.backend == "acp";
        let gap = 4;
        let bw = (t.size * 5).min(83);
        let send_width = bw + 4;
        self.send
            .resize(w - 9 - send_width, options, send_width, row);
        let mut end = w - 9 - send_width - gap;
        if tab.session.running {
            end -= bw;
            self.stop.resize(end, options, bw, row);
            self.stop.show();
            end -= gap;
        } else {
            self.stop.hide();
        }
        let show_agent = tab.session.backend == "claude" && end - left > t.size * 44;
        let show_effort = !self.effort_values.is_empty();
        let slots = if acp { 1 } else { 2 } + i32::from(show_agent) + i32::from(show_effort);
        let bw = bw.min((end - left - 210) / 2);
        self.attach.resize(left, options, bw, row);
        self.backend.resize(left + bw + gap, options, bw + 14, row);
        let mut pos = left + 2 * bw + 14 + 2 * gap;
        let field = ((end - pos) / slots - gap).min(t.size * 11);
        if acp {
            self.model.hide()
        } else {
            self.model.resize(pos, options, field, row);
            self.model.show();
            pos += field + gap;
        }
        if show_effort {
            self.effort.resize(pos, options, field, row);
            self.effort.show();
            pos += field + gap;
        } else {
            self.effort.hide();
        }
        if show_agent {
            self.agent.resize(pos, options, field, row);
            self.agent.show();
            pos += field + gap;
        } else {
            self.agent.hide();
        }
        self.mode.resize(pos, options, field, row);
        let mem_width = 17 * t.size;
        self.status.resize(0, h - status_h, w - mem_width, status_h);
        self.memory
            .resize(w - mem_width, h - status_h, mem_width, status_h);
        self.window.redraw();
    }
}
