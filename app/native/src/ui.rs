use crate::{app, backends, Action, Key, Sender, Tab, Theme};
use fltk::{
    browser::HoldBrowser,
    button::Button,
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
    pub filter: Input,
    pub history: HoldBrowser,
    menu: MenuBar,
    filter_label: Frame,
    toggle: Button,
    new: Button,
    close: Button,
    attach: Button,
    send: Button,
    stop: Button,
    folder: Button,
    status: Frame,
    tab_buttons: Vec<Button>,
    tx: Sender,
}

fn button(label: &str, tip: &str, tx: Sender, action: Action) -> Button {
    let mut b = Button::default().with_label(label);
    b.set_tooltip(tip);
    b.emit(tx, action);
    b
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
        let mut history = HoldBrowser::default();
        history.set_format_char('\0');
        history.emit(tx, Action::Select);
        let new = button("+", "New tab", tx, Action::New);
        let close = button("×", "Close tab", tx, Action::Close);
        let mut message = MultilineInput::default();
        message.set_wrap(true);
        message.set_tooltip("Enter sends, Shift+Enter adds a line");
        message.handle(move |_, ev| {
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
            filter,
            history,
            menu,
            filter_label,
            toggle,
            new,
            close,
            attach,
            send,
            stop,
            folder,
            status,
            tab_buttons: vec![],
            tx,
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
        for b in [
            &mut self.new,
            &mut self.close,
            &mut self.stop,
            &mut self.attach,
            &mut self.folder,
            &mut self.toggle,
        ] {
            b.set_color(t.color("button"));
            b.set_label_color(t.color("button_fg"));
        }
        self.send.set_color(t.color("accent_bg"));
        self.send.set_label_color(t.color("accent_fg"));
        for mut input in [
            self.cwd.clone(),
            self.filter.clone(),
            self.model.input(),
            self.agent.input(),
        ] {
            input.set_text_size(t.size);
            input.set_text_color(t.color("field_fg"));
            input.set_frame(FrameType::ThinDownBox);
            input.set_color(t.color("field"));
        }
        self.message.set_frame(FrameType::ThinDownBox);
        self.message.set_text_size(t.size + 1);
        self.message.set_color(t.color("field"));
        self.message.set_text_color(t.color("field_fg"));
        self.history.set_text_size(t.size);
        self.status.set_label_color(t.color("dim"));
        self.status.set_label_size(t.size - 1);
        self.menu.set_text_size(t.size);
        self.menu.set_text_color(t.color("text"));
        for choice in [&mut self.backend, &mut self.mode] {
            choice.set_text_size(t.size);
            choice.set_text_color(t.color("text"));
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
        self.agent.clear();
        if s.backend == "claude" {
            for a in crate::agents::scan(&s.cwd) {
                if let Some(name) = a["name"].as_str() {
                    self.agent.add(name);
                }
            }
        }
        self.agent.set_value(&s.agent);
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
        self.status.set_label(&format!(
            "  {}   ·   {state}{queue}      {mem}     {files}",
            s.backend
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

    pub fn layout(&mut self, tabs: &mut [Tab], active: usize, side: bool, t: &Theme) {
        let w = self.window.w();
        let h = self.window.h();
        let row = t.size + 15;
        let x = if side {
            (w / 4).clamp(180, 280).min(w - 550)
        } else {
            0
        };
        self.toggle.resize(6, 4, 34, row);
        self.menu.resize(44, 4, w - 50, row);
        let y = row + 10;
        if side {
            self.filter_label.resize(6, y, 50, row);
            self.filter_label.show();
            self.filter.resize(56, y, x - 62, row);
            self.history
                .resize(6, y + row + 5, x - 12, h - y - row * 2 - 11);
            self.filter.show();
            self.history.show();
        } else {
            self.filter_label.hide();
            self.filter.hide();
            self.history.hide();
        }
        let left = x + 6;
        let space = w - left - 6;
        let count = (((space - 72) / 105).max(1) as usize).min(tabs.len());
        let start = active.saturating_sub(count / 2).min(tabs.len() - count);
        let width = ((space - 72) / count as i32).min(220);
        while self.tab_buttons.len() < count {
            self.window.begin();
            let mut btn = Button::default();
            btn.set_frame(FrameType::FlatBox);
            btn.set_align(Align::Center | Align::Inside | Align::Clip);
            self.tab_buttons.push(btn);
            self.window.end();
        }
        for (j, b) in self.tab_buttons.iter_mut().enumerate() {
            if j >= count {
                b.hide();
                continue;
            }
            let tab = &tabs[start + j];
            let title = tab.title();
            let mark = if tab.session.running {
                "● "
            } else if tab.unread {
                "• "
            } else {
                ""
            };
            let label = if title.is_empty() {
                &tab.session.backend
            } else {
                &title
            };
            let max_chars = ((width - 18) * 10 / (t.size * 6)).max(4) as usize;
            let mut caption = format!("{mark}{label}");
            if caption.chars().count() > max_chars {
                caption = caption.chars().take(max_chars - 1).collect();
                caption.push('…');
            }
            b.set_label(&caption.replace('@', "@@"));
            b.set_tooltip(label);
            b.set_label_size(t.size);
            b.set_label_color(t.color(if start + j == active { "accent" } else { "dim" }));
            b.set_color(t.color(if start + j == active {
                "section"
            } else {
                "panel"
            }));
            b.resize(left + j as i32 * width, y, width - 2, row);
            b.emit(self.tx, Action::Tab(tab.id));
            b.show();
        }
        self.new.resize(w - 74, y, 32, row);
        self.close.resize(w - 39, y, 32, row);
        let options = h - 2 * row - 6;
        let compose = options - row * 2 - 6;
        let tab = &mut tabs[active];
        if let Some(log) = &mut tab.log {
            log.display
                .resize(left, y + row + 5, space, compose - y - row - 10);
        }
        self.message.resize(left, compose, space - 84, row * 2);
        self.send.resize(w - 84, compose, 78, row - 1);
        self.stop.resize(w - 84, compose + row + 1, 78, row - 1);
        self.attach.resize(left, options, 76, row);
        self.backend.resize(left + 80, options, 92, row);
        let claude = tab.session.backend == "claude";
        let acp = tab.session.backend == "acp";
        let show_agent = claude && space >= 740;
        let mode_width = (space / 5).clamp(120, 190);
        let model_width = if acp { 0 } else { (space / 5).clamp(116, 190) };
        let right = w - 6 - mode_width;
        self.mode.resize(right, options, mode_width, row);
        if acp {
            self.model.hide()
        } else {
            self.model
                .resize(right - model_width - 4, options, model_width, row);
            self.model.show();
        }
        let folder_x = right - model_width - 44 - if show_agent { 124 } else { 0 };
        if show_agent {
            self.agent.resize(folder_x + 36, options, 120, row);
            self.agent.show()
        } else {
            self.agent.hide()
        }
        self.folder.resize(folder_x, options, 32, row);
        self.cwd
            .resize(left + 176, options, folder_x - left - 180, row);
        self.status.resize(0, h - row, w, row);
        self.window.redraw();
    }
}
