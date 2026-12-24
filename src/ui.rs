use crate::{
    app, backends,
    inspector::{Inspector, DEFAULT_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH, MIN_INSPECTOR_WIDTH},
    navigation::Navigation,
    orchestrator_schema::DEFAULT_SCHEMA_SLUG,
    paint,
    thumbs::ThumbStrip,
    Action, Key, Sender, Tab, Theme,
};
use fltk::{
    button::Button,
    draw,
    enums::{Align, CallbackTrigger, Color, Cursor, Event, Font, FrameType, Shortcut},
    frame::Frame,
    image::PngImage,
    input::{Input, MultilineInput},
    menu::{Choice, MenuBar, MenuFlag},
    prelude::*,
    window::Window,
};
use std::{cell::Cell, rc::Rc};

const MAX_AUTO_COMPOSE_ROWS: usize = 5;
const COMPOSE_DRAG_H: i32 = 7;

/// Between the edge of the message box and what is in it.
const CARD_PAD: i32 = 10;
const CARD_RADIUS: i32 = 16;

/// Side of the buttons in the message box.
fn tool_size(t: &Theme) -> i32 {
    (t.size + 17).max(28)
}

/// Height of the message box below its text.
fn tools_height(t: &Theme) -> i32 {
    tool_size(t) + 4 + CARD_PAD - 2
}

fn compose_line_height(t: &Theme) -> i32 {
    draw::set_font(Font::Times, t.chat_size);
    let h = draw::height();
    if h >= t.chat_size {
        h
    } else {
        t.chat_size + 4
    }
}

/// Counts visual rows after both hard newlines and word-wrapping against `max_width`.
pub(crate) fn count_wrapped_lines(
    text: &str,
    max_width: f64,
    measure: impl Fn(&str) -> f64,
) -> usize {
    if text.is_empty() {
        return 1;
    }
    if max_width <= 1.0 {
        return text.split('\n').count().max(1);
    }
    let mut total = 0usize;
    for line in text.split('\n') {
        if line.is_empty() || measure(line) <= max_width {
            total += 1;
            continue;
        }
        let mut rows = 1usize;
        let mut cur_w = 0.0f64;
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < line.len() {
            let is_ws = bytes[i].is_ascii_whitespace();
            let start = i;
            while i < line.len() && bytes[i].is_ascii_whitespace() == is_ws {
                i += 1;
            }
            let tok = &line[start..i];
            let tok_w = measure(tok);
            if cur_w > 0.0 && cur_w + tok_w > max_width {
                rows += 1;
                cur_w = 0.0;
                if is_ws {
                    continue;
                }
            }
            if tok_w > max_width {
                for cluster in crate::emoji::clusters(tok) {
                    let cw = measure(cluster);
                    if cur_w > 0.0 && cur_w + cw > max_width {
                        rows += 1;
                        cur_w = cw;
                    } else {
                        cur_w += cw;
                    }
                }
            } else {
                cur_w += tok_w;
            }
        }
        total += rows;
    }
    total.max(1)
}

const CLI_BACKENDS: [(&str, &str); 5] = [
    ("claude", "Claude"),
    ("codex", "Codex"),
    ("antigravity", "Antigravity"),
    ("gemini", "Gemini"),
    ("acp", "ACP"),
];

pub fn backend_choices_for(current: &str, cfg: &serde_json::Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = CLI_BACKENDS
        .iter()
        .filter(|(id, _)| *id == current || crate::connections::quick_warning(id, cfg).is_none())
        .map(|(id, label)| ((*id).to_string(), (*label).to_string()))
        .collect();
    for ep in backends::api::endpoints_from_cfg(cfg) {
        if !out.iter().any(|(id, _)| id == &ep.id) {
            out.push((ep.id, ep.name));
        }
    }
    if !current.is_empty()
        && backends::api::is_api_backend(current)
        && !out.iter().any(|(id, _)| id == current)
    {
        out.push((
            current.to_string(),
            backends::api::endpoint_name(cfg, current),
        ));
    }
    out
}

pub fn model_list_for(tab: &Tab, cfg: &serde_json::Value) -> Vec<String> {
    let s = &tab.session;
    let cached = crate::connections::cached_models(cfg, &s.backend);
    if !tab.models.is_empty() {
        tab.models.clone()
    } else if !cached.is_empty() {
        cached
    } else {
        match s.backend.as_str() {
            "codex" => backends::codex::models(),
            "gemini" => backends::gemini::models(),
            "claude" => vec![
                "opus".into(),
                "sonnet".into(),
                "haiku".into(),
                "fable".into(),
            ],
            b if backends::api::is_api_backend(b) => backends::api::default_models_for_cfg(b, cfg),
            _ => vec![],
        }
    }
}

pub fn effort_choices_for(s: &crate::session::Session, model: &str) -> Vec<(String, String)> {
    if s.backend == "gemini" || backends::api::is_api_backend(&s.backend) {
        Vec::new()
    } else if matches!(s.backend.as_str(), "acp" | "antigravity") {
        let live_choices: Vec<(String, String)> = s.acp_effort["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                let val = o["value"].as_str()?;
                let name = o["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(val);
                Some((val.into(), name.into()))
            })
            .collect();
        if !live_choices.is_empty() {
            live_choices
        } else if s.backend == "antigravity" {
            vec![
                (String::new(), "Default".into()),
                ("low".into(), "Low".into()),
                ("medium".into(), "Medium".into()),
                ("high".into(), "High".into()),
                ("xhigh".into(), "Extra".into()),
            ]
        } else {
            Vec::new()
        }
    } else {
        let model = if model.is_empty() { "default" } else { model };
        let levels = if s.backend == "codex" {
            backends::codex::model_efforts()
                .remove(model)
                .unwrap_or_else(|| ["low", "medium", "high"].map(String::from).to_vec())
        } else {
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
            std::iter::once((String::new(), "Default".into()))
                .chain(levels.into_iter().map(|level| {
                    let label = level.clone();
                    (level, label)
                }))
                .collect()
        }
    }
}

pub fn mode_choices_for(s: &crate::session::Session) -> Vec<(String, String)> {
    match s.backend.as_str() {
        "codex" => vec![
            ("read-only".into(), "Read only".into()),
            ("workspace-write".into(), "Workspace write".into()),
            ("danger-full-access".into(), "Full access".into()),
        ],
        "gemini" => vec![
            ("auto_edit".into(), "Auto edit".into()),
            ("default".into(), "Ask first".into()),
            ("yolo".into(), "YOLO".into()),
            ("plan".into(), "Plan".into()),
        ],
        "claude" => vec![
            ("default".into(), "Ask first".into()),
            ("acceptEdits".into(), "Accept edits".into()),
            ("auto".into(), "Auto".into()),
            ("plan".into(), "Plan".into()),
            ("bypassPermissions".into(), "Bypass".into()),
        ],
        b if backends::api::is_api_backend(b) => vec![
            ("default".into(), "Ask first".into()),
            ("accept-edits".into(), "Accept edits".into()),
            ("auto".into(), "Auto".into()),
            ("plan".into(), "Plan (read-only)".into()),
            ("chat".into(), "Chat only".into()),
        ],
        _ => {
            let live_choices: Vec<(String, String)> = s.acp_modes["choices"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| {
                    let val = o["value"].as_str()?;
                    let name = o["name"].as_str().filter(|n| !n.is_empty()).unwrap_or(val);
                    let label = if val == "default" && name == "Default" {
                        "Ask first"
                    } else {
                        name
                    };
                    Some((val.into(), label.into()))
                })
                .collect();
            if !live_choices.is_empty() {
                live_choices
            } else if s.backend == "antigravity" {
                vec![
                    ("default".into(), "Ask first".into()),
                    ("accept-edits".into(), "Accept edits".into()),
                    ("auto".into(), "Auto".into()),
                    ("plan".into(), "Plan".into()),
                ]
            } else {
                vec![("default".into(), "Default".into())]
            }
        }
    }
}

/// The titles of the menu bar, in the order their first entries are added. FLTK sizes a title by its text, so the
/// spaces are its padding.
const MENUS: [&str; 3] = [" Session ", " View ", " Agent "];

pub struct Ui {
    pub window: Window,
    icon_dark: Option<bool>,
    pub message: MultilineInput,
    pub cwd: Input,
    pub agent: Choice,
    agent_values: Vec<String>,
    /// Shows the model and its effort, and opens the menu for them.
    pub model_btn: Button,
    model: String,
    pub backend: Choice,
    backend_values: Vec<String>,
    pub mode: Choice,
    mode_values: Vec<String>,
    efforts: Vec<(String, String)>,
    effort: String,
    pub filter: Input,
    pub nav: Navigation,
    pub thumbs: ThumbStrip,
    pub inspector: Inspector,
    pub inspector_open: bool,
    pub inspector_width: i32,
    pub toggle_inspector: Button,
    pub last_schema_slug: String,
    pub sidebar_width: Option<i32>,
    pub composer_max_width_pct: i32,
    pub right: Option<usize>,
    pub window_focused: bool,
    pub attention_perms: usize,
    pub attention_unread: usize,
    memory: Frame,
    menu: MenuBar,
    filter_box: Frame,
    pane_titles: [Frame; 2],
    toggle: Button,
    compose_drag: Frame,
    compose_box: Frame,
    pub emoji_btn: Button,
    expand: Button,
    edit_mode: Rc<Cell<bool>>,
    /// Only Ctrl+Enter sends; Enter adds a line.
    ctrl_enter: Rc<Cell<bool>>,
    drag_state: Rc<Cell<(bool, bool)>>,
    compose_manual_h: Option<i32>,
    compose_last_h: i32,
    compose_bounds: (i32, i32, i32),
    /// Height of the message box above its text.
    compose_above: i32,
    chat_menu: Button,
    attach: Button,
    has_attachments: Rc<Cell<bool>>,
    compare_toggle: Button,
    send: Button,
    stop: Button,
    /// Around the folder button and the path.
    cwd_box: Frame,
    folder: Button,
    status: Frame,
}

fn button(label: &str, tip: &str, tx: Sender, action: Action) -> Button {
    let mut b = Button::default().with_label(label);
    b.set_tooltip(tip);
    b.emit(tx, action);
    b
}

fn field_shortcut(tx: Sender) -> bool {
    if !app::is_event_ctrl() || app::is_event_alt() {
        return false;
    }
    let action = app::event_key()
        .to_char()
        .and_then(|key| crate::composer::field_shortcut(key, app::is_event_shift()));
    let found = action.is_some();
    if let Some(action) = action {
        tx.send(action);
    }
    found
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
        window.handle(move |_, e| {
            match e {
                Event::Focus | Event::Activate => {
                    tx.send(Action::WindowFocus(true));
                }
                Event::Unfocus | Event::Deactivate => {
                    tx.send(Action::WindowFocus(false));
                }
                _ => {}
            }
            if window_drop(e) {
                return true;
            }
            if e == Event::Shortcut || e == Event::KeyDown {
                if app::is_event_ctrl() && !app::is_event_alt() {
                    let key = app::event_key();
                    let text = app::event_text();
                    if key == Key::from_char('=')
                        || key == Key::from_char('+')
                        || text == "+"
                        || text == "="
                    {
                        tx.send(Action::ZoomIn);
                        return true;
                    }
                    if key == Key::from_char('-') || text == "-" {
                        tx.send(Action::ZoomOut);
                        return true;
                    }
                    if key == Key::from_char('0') && !app::is_event_shift() {
                        tx.send(Action::ZoomReset);
                        return true;
                    }
                    if let Some(n) = (1..=9).find(|n| key == Key::from_char((b'0' + n) as char)) {
                        tx.send(Action::TabNumber(n as usize));
                        return true;
                    }
                }
                if field_shortcut(tx) {
                    return true;
                }
                if app::event_key() == Key::Menu {
                    tx.send(Action::TabMenu);
                    return true;
                }
            }
            false
        });
        let toggle = button("◧", "Toggle sidebar (Ctrl+B)", tx, Action::Sidebar);
        let toggle_inspector = button(
            "◨",
            "Toggle right inspector (Ctrl+Shift+B)",
            tx,
            Action::ToggleInspector,
        );
        let mut menu = MenuBar::default();
        let ctrl = Shortcut::Ctrl;
        let shift = ctrl | Shortcut::Shift;
        for (label, key, action) in [
            ("Session/New tab", ctrl | 't', Action::New),
            ("Session/Command palette…", ctrl | 'k', Action::Palette),
            ("Session/Close tab", ctrl | 'w', Action::Close),
            ("Session/Reopen closed tab", shift | 't', Action::Reopen),
            ("Session/Next tab", ctrl | Key::Tab, Action::Next),
            ("Session/Previous tab", shift | Key::Tab, Action::Previous),
            ("Session/Rename tab", Shortcut::None, Action::Rename),
            ("Session/Attach files", shift | 'a', Action::Attach),
            (
                "Session/Paste image from clipboard",
                Shortcut::None,
                Action::PasteImage,
            ),
            ("Session/Insert emoji…", shift | 'e', Action::InsertEmoji),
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
            (
                "View/Toggle inspector",
                shift | 'b',
                Action::ToggleInspector,
            ),
            ("View/Jump to attention", ctrl | 'j', Action::JumpAttention),
            ("View/Compare in parallel…", Shortcut::None, Action::Compare),
            ("View/Filter sessions", ctrl | 'f', Action::FocusFilter),
            ("View/Find in transcript", shift | 'f', Action::Find),
            (
                "View/Find next",
                Shortcut::None | Key::F3,
                Action::FindAgain(true),
            ),
            (
                "View/Find previous",
                Shortcut::Shift | Key::F3,
                Action::FindAgain(false),
            ),
            (
                "View/Switch light and dark",
                shift | 'l',
                Action::ToggleTheme,
            ),
            ("View/Choose theme…", shift | 'k', Action::PickTheme),
            ("View/Zoom in", ctrl | '=', Action::ZoomIn),
            ("View/Zoom out", ctrl | '-', Action::ZoomOut),
            ("View/Reset zoom", ctrl | '0', Action::ZoomReset),
            ("Agent/Interrupt", Shortcut::None, Action::Stop),
            (
                "Agent/Send work to background",
                Shortcut::None,
                Action::BackgroundWork,
            ),
            ("Agent/Compact context", Shortcut::None, Action::Compact),
            (
                "Agent/Continue in a new chat",
                Shortcut::None,
                Action::ContinueInNewChat,
            ),
            ("Agent/Restart", Shortcut::None, Action::Restart),
            (
                "Agent/System prompt…",
                Shortcut::None,
                Action::OpenSystemPrompt,
            ),
            (
                "Agent/Multi-agent schemas…",
                Shortcut::None,
                Action::OpenSchemas,
            ),
            ("Agent/Connections…", Shortcut::None, Action::Connections),
            (
                "Agent/Test current connection",
                Shortcut::None,
                Action::TestConnection,
            ),
            ("Agent/Plugins…", Shortcut::None, Action::Plugins),
            ("Agent/MCP servers…", Shortcut::None, Action::McpSettings),
            ("Agent/Settings and themes", ctrl | ',', Action::Settings),
        ] {
            menu.add_emit(label, key, MenuFlag::Normal, tx, action);
        }
        for title in MENUS {
            if let Some(mut item) = menu.find_item(title.trim()) {
                item.set_label(title);
            }
        }
        // The filter field lies on the top of the sidebar.
        let nav = Navigation::new(tx);
        let filter_box = Frame::default();
        let mut filter = Input::default();
        filter.set_tooltip("Filter saved sessions (Ctrl+F)");
        filter.set_trigger(CallbackTrigger::Changed);
        filter.emit(tx, Action::Filter);
        let mut outline = filter_box.clone();
        filter.handle(move |f, e| {
            if matches!(e, Event::Focus | Event::Unfocus) {
                outline.redraw();
                f.redraw();
            }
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
            e == Event::KeyDown && field_shortcut(tx)
        });
        let pane_titles = std::array::from_fn(|_| {
            let mut title = Frame::default();
            title.set_align(Align::Left | Align::Inside | Align::Clip);
            title.set_frame(FrameType::ThinUpBox);
            title.hide();
            title
        });
        let mut memory = Frame::default();
        memory.set_align(Align::Right | Align::Inside | Align::Clip);
        let edit_mode = Rc::new(Cell::new(false));
        let ctrl_enter = Rc::new(Cell::new(false));
        let drag_state = Rc::new(Cell::new((false, false)));

        let mut compose_drag = Frame::default();
        compose_drag.set_tooltip("Drag to resize composer (double-click to reset)");
        let drag_ev = drag_state.clone();
        compose_drag.handle(move |f, ev| {
            let (mut hovered, mut dragging) = drag_ev.get();
            let handled = match ev {
                Event::Enter | Event::Move => {
                    hovered = true;
                    if let Some(mut w) = f.window() {
                        w.set_cursor(Cursor::NS);
                    }
                    true
                }
                Event::Leave => {
                    hovered = false;
                    if !dragging {
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::Default);
                        }
                    }
                    true
                }
                Event::Push if app::event_button() == 1 => {
                    if app::event_clicks() {
                        dragging = false;
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::Default);
                        }
                        tx.send(Action::ComposeReset);
                    } else {
                        dragging = true;
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::NS);
                        }
                    }
                    true
                }
                Event::Drag if dragging => {
                    let (_, my) = app::event_coords();
                    tx.send(Action::ComposeResize(my, false));
                    true
                }
                Event::Released if dragging => {
                    dragging = false;
                    if !hovered {
                        if let Some(mut w) = f.window() {
                            w.set_cursor(Cursor::Default);
                        }
                    }
                    let (_, my) = app::event_coords();
                    tx.send(Action::ComposeResize(my, true));
                    true
                }
                _ => false,
            };
            if handled {
                drag_ev.set((hovered, dragging));
                f.redraw();
            }
            handled
        });

        let mut compose_box = Frame::default();
        let thumbs = ThumbStrip::new(tx);
        let mut message = MultilineInput::default();
        message.set_wrap(true);
        message.set_tooltip("Enter sends, Shift+Enter adds a line");
        message.set_trigger(CallbackTrigger::Changed);
        message.emit(tx, Action::ComposeChanged);

        let mut box_drop = file_drop(tx);
        let mut box_msg = message.clone();
        compose_box.handle(move |_, ev| {
            if box_drop(ev) {
                return true;
            }
            if ev == Event::Push && app::event_button() == 1 {
                box_msg.take_focus().ok();
                return true;
            }
            false
        });

        let mut message_drop = file_drop(tx);
        let edit_mode_key = edit_mode.clone();
        let ctrl_enter_key = ctrl_enter.clone();
        let mut box_focus = compose_box.clone();
        let mut backspace_held = false;
        message.handle(move |inp, ev| {
            if message_drop(ev) {
                return true;
            }
            if matches!(ev, Event::KeyUp | Event::Unfocus) {
                backspace_held = false;
            }
            if matches!(ev, Event::Focus | Event::Unfocus) {
                box_focus.redraw();
                inp.redraw();
            }
            if ev == Event::KeyDown {
                if field_shortcut(tx) {
                    return true;
                }
                let key = app::event_key();
                let plain = !app::is_event_ctrl() && !app::is_event_alt() && !app::is_event_shift();
                if plain && matches!(key, Key::Up | Key::Down) {
                    // FLTK moves the caret after this. If it cannot, the caret was on the first or
                    // last row and Recall steps through the sent messages.
                    tx.send(Action::Recall(key == Key::Up, inp.position()));
                }
                if key == Key::BackSpace {
                    // Holding the key to clear the text must not go on to the attachments.
                    if plain && !backspace_held && inp.value().is_empty() {
                        tx.send(Action::RemoveLastAttachment);
                    }
                    backspace_held = true;
                }
                if matches!(key, Key::Enter | Key::KPEnter) {
                    let ctrl = app::is_event_ctrl();
                    let shift = app::is_event_shift();
                    if ctrl && shift {
                        tx.send(Action::SendBroadcastSplit);
                        return true;
                    }
                    if ctrl || (!edit_mode_key.get() && !ctrl_enter_key.get() && !shift) {
                        tx.send(Action::Send);
                        return true;
                    }
                }
                if app::event_text() == "@" {
                    let val = inp.value();
                    let pos = (inp.position().max(0) as usize).min(val.len());
                    let at_boundary = pos == 0
                        || val
                            .get(..pos)
                            .and_then(|s| s.chars().next_back())
                            .is_some_and(char::is_whitespace);
                    if at_boundary {
                        tx.send(Action::AtFileComplete);
                    }
                }
                if app::is_event_ctrl()
                    && !app::is_event_alt()
                    && (key == Key::from_char(' ') || app::event_text() == " ")
                {
                    let val = inp.value();
                    let pos = (inp.position().max(0) as usize).min(val.len());
                    if crate::files::extract_at_token(&val, pos).is_some() {
                        tx.send(Action::AtFileComplete);
                        return true;
                    }
                }
                if app::event_text() == "/" && inp.value().is_empty() {
                    tx.send(Action::Palette);
                    return true;
                }
                if app::is_event_ctrl()
                    && !app::is_event_shift()
                    && key == Key::from_char('v')
                    && crate::sys::clipboard_image().is_some()
                {
                    tx.send(Action::PasteImage);
                    return true;
                }
            }
            false
        });
        let mut backend = Choice::default();
        backend.emit(tx, Action::Backend);
        let cwd_box = Frame::default();
        let folder = button("", "Choose folder", tx, Action::ChooseFolder);
        let mut cwd = Input::default();
        cwd.set_tooltip("Working folder");
        let mut outline = cwd_box.clone();
        cwd.handle(move |_, e| {
            if matches!(e, Event::Focus | Event::Unfocus) {
                outline.redraw();
            }
            false
        });
        let mut agent = Choice::default();
        agent.emit(tx, Action::Agent);
        agent.set_tooltip("Claude agent");
        let model_btn = button("", "Model and effort", tx, Action::PickModel);
        let mut mode = Choice::default();
        mode.set_tooltip("Permission / approval mode");
        mode.emit(tx, Action::Mode);
        let chat_menu = button("≡", "Chat menu", tx, Action::ChatMenu);
        let mut emoji_btn = button("", "Insert emoji (Ctrl+Shift+E)", tx, Action::InsertEmoji);
        emoji_btn.clear_visible_focus();
        let mut expand = button("", "Text edit mode", tx, Action::ToggleEditMode);
        expand.clear_visible_focus();
        let attach = button("", "Attach files (Ctrl+Shift+A)", tx, Action::Attach);
        let compare_toggle = button(
            "⇄ All",
            "Toggle broadcast to compare group",
            tx,
            Action::ToggleBroadcast,
        );
        let send = button("", "Send or queue (Enter)", tx, Action::Send);
        let stop = button("", "Interrupt (Esc)", tx, Action::Stop);
        let mut status = Frame::default();
        status.set_align(Align::Left | Align::Inside | Align::Clip);
        status.handle(move |_, ev| {
            if ev == Event::Push && app::event_button() == 1 {
                tx.send(Action::JumpAttention);
                return true;
            }
            false
        });
        let inspector = Inspector::new(move |cmd| tx.send(Action::InspectorCmd(cmd)));
        window.end();
        Self {
            window,
            icon_dark: None,
            message,
            cwd,
            agent,
            agent_values: vec![String::new()],
            model_btn,
            model: String::new(),
            backend,
            backend_values: Vec::new(),
            mode,
            mode_values: Vec::new(),
            efforts: Vec::new(),
            effort: String::new(),
            filter,
            filter_box,
            nav,
            thumbs,
            inspector,
            inspector_open: true,
            inspector_width: DEFAULT_INSPECTOR_WIDTH,
            toggle_inspector,
            last_schema_slug: DEFAULT_SCHEMA_SLUG.to_string(),
            sidebar_width: None,
            composer_max_width_pct: crate::theme::DEFAULT_COMPOSER_MAX_WIDTH_PCT,
            right: None,
            window_focused: true,
            attention_perms: 0,
            attention_unread: 0,
            memory,
            menu,
            pane_titles,
            toggle,
            compose_drag,
            compose_box,
            emoji_btn,
            expand,
            edit_mode,
            ctrl_enter,
            drag_state,
            compose_manual_h: None,
            compose_last_h: 0,
            compose_bounds: (0, 0, 0),
            compose_above: 0,
            chat_menu,
            attach,
            has_attachments: Rc::new(Cell::new(false)),
            compare_toggle,
            send,
            stop,
            cwd_box,
            folder,
            status,
        }
    }

    pub fn style(&mut self, t: &Theme) {
        // Theme previews also restyle the window. Decode only when the appearance changes.
        if self.icon_dark != Some(t.dark) {
            let data: &[u8] = if t.dark {
                include_bytes!("../assets/icon.png")
            } else {
                include_bytes!("../assets/icon-light.png")
            };
            self.window.set_icon(PngImage::from_data(data).ok());
            self.icon_dark = Some(t.dark);
        }
        self.window.set_color(t.color("bg"));
        for mut widget in self.window.clone().into_iter() {
            widget.set_label_size(t.size);
            widget.set_label_color(t.color("text"));
            widget.set_color(t.color("panel"));
            widget.set_selection_color(t.color("sel_bg"));
            widget.set_frame(FrameType::FlatBox);
        }
        self.nav.style(t);
        self.thumbs.style(t);
        self.inspector.apply_theme(t);
        for b in [
            &mut self.compare_toggle,
            &mut self.toggle,
            &mut self.toggle_inspector,
        ] {
            paint::button(b, t, false);
        }
        use crate::icons;
        use paint::{icon_button, IconLook};
        icon_button(&mut self.attach, t, "field", || {
            (icons::PLUS, IconLook::Plain)
        });
        icon_button(&mut self.stop, t, "field", || {
            (icons::STOP, IconLook::Round)
        });
        let (message, files) = (self.message.clone(), self.has_attachments.clone());
        icon_button(&mut self.send, t, "field", move || {
            let ready = files.get() || !message.value().trim().is_empty();
            let look = if ready {
                IconLook::Accent
            } else {
                IconLook::Round
            };
            (icons::SEND, look)
        });
        icon_button(&mut self.chat_menu, t, "bg", || {
            (icons::MENU, IconLook::Plain)
        });
        icon_button(&mut self.emoji_btn, t, "bg", || {
            (icons::EMOJI, IconLook::Plain)
        });
        let edit = self.edit_mode.clone();
        icon_button(&mut self.expand, t, "bg", move || {
            if edit.get() {
                (icons::COLLAPSE, IconLook::On)
            } else {
                (icons::EXPAND, IconLook::Plain)
            }
        });
        {
            let theme = t.clone();
            let drag = self.drag_state.clone();
            self.compose_drag.set_frame(FrameType::NoBox);
            self.compose_drag.draw(move |f| {
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                let bg = theme.color("bg");
                let (hovered, dragging) = drag.get();
                draw::draw_rect_fill(x, y, w, h, bg);
                if dragging {
                    draw::set_draw_color(Color::color_average(bg, theme.color("accent"), 0.55));
                    draw::draw_line(x + 4, y + h / 2, x + w - 4, y + h / 2);
                }
                let (pill_w, pill_col) = if dragging {
                    (64, theme.color("accent"))
                } else if hovered {
                    (48, theme.color("dim"))
                } else {
                    (32, Color::color_average(bg, theme.color("outline"), 0.55))
                };
                let pw = pill_w.min((w - 16).max(8));
                draw::draw_rect_fill(x + (w - pw) / 2, y + h / 2 - 1, pw, 2, pill_col);
            });
        }
        {
            let theme = t.clone();
            let msg = self.message.clone();
            let edit = self.edit_mode.clone();
            let mut above = [
                self.thumbs.frame.as_base_widget(),
                self.message.as_base_widget(),
                self.attach.as_base_widget(),
                self.compare_toggle.as_base_widget(),
                self.stop.as_base_widget(),
                self.send.as_base_widget(),
            ];
            self.compose_box.set_frame(FrameType::NoBox);
            self.compose_box.draw(move |f| {
                // The box covers what lies on it. These come later in the window, so they are
                // drawn again in the same pass.
                for w in &mut above {
                    w.redraw();
                }
                let (x, y, w, h) = (f.x(), f.y(), f.w(), f.h());
                let focused = msg.has_focus() || edit.get();
                let line = theme.color("outline");
                let line = if focused {
                    crate::theme::mix(theme.color("ring"), line, 0.5)
                } else {
                    line
                };
                paint::surface(x, y, w, h, theme.color("field"), line, CARD_RADIUS);
            });
        }
        paint::restyle_input(&mut self.cwd, t);
        self.cwd.set_frame(FrameType::FlatBox);
        paint::button_field(&mut self.cwd_box, &self.folder, &self.cwd, t);
        icon_button(&mut self.folder, t, "field", || {
            (icons::FOLDER, IconLook::Plain)
        });
        paint::restyle_input(&mut self.filter, t);
        self.filter.set_frame(FrameType::FlatBox);
        paint::search_box(&mut self.filter_box, &self.filter, t);
        paint::placeholder(&mut self.filter, t, "Filter chats");
        paint::flat_button(&mut self.model_btn, t);
        self.message.set_frame(FrameType::FlatBox);
        self.message.set_text_font(Font::Times);
        self.message.set_text_size(t.chat_size);
        self.message.set_color(t.color("field"));
        self.message.set_cursor_color(t.color("cursor"));
        self.message.set_text_color(t.color("field_fg"));
        paint::placeholder(
            &mut self.message,
            t,
            "Message the agent, / for commands, @ for files",
        );
        for frame in [&mut self.status, &mut self.memory] {
            frame.set_label_color(t.color("dim"));
            frame.set_label_size(t.size - 2);
        }
        paint::menu_bar(&mut self.menu, t, &MENUS);
        for choice in [&mut self.backend, &mut self.mode, &mut self.agent] {
            paint::flat_choice(choice, t);
        }
    }

    pub fn update_backends(&mut self, current: &str, cfg: &serde_json::Value) {
        self.backend.clear();
        self.backend_values.clear();
        for (id, label) in backend_choices_for(current, cfg) {
            self.backend.add_choice(&label);
            self.backend_values.push(id);
        }
        self.set_backend_value(current);
    }

    pub fn set_backend_value(&mut self, val: &str) {
        let idx = self
            .backend_values
            .iter()
            .position(|v| v == val)
            .unwrap_or(0);
        self.backend.set_value(idx as i32);
    }

    pub fn backend_value(&self) -> Option<&str> {
        self.backend_values
            .get(self.backend.value() as usize)
            .map(String::as_str)
    }

    /// The model of the chat, or an empty string for the default one.
    pub fn model_value(&self) -> &str {
        &self.model
    }

    pub fn set_model_value(&mut self, val: &str) {
        self.model = crate::model_picker::normalize_model_value(val);
    }

    pub fn update_efforts(&mut self, s: &crate::session::Session) {
        self.efforts = effort_choices_for(s, &s.model);
        let current = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_effort["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.effort)
        } else {
            &s.effort
        };
        self.set_effort_value(current);
    }

    pub fn set_effort_value(&mut self, val: &str) {
        let known = self.efforts.iter().find(|e| e.0 == val);
        self.effort = known
            .or(self.efforts.first())
            .map(|e| e.0.clone())
            .unwrap_or_default();
    }

    pub fn effort_value(&self) -> Option<&str> {
        (!self.efforts.is_empty()).then_some(&self.effort)
    }

    /// What the button for the model says: the model and, unless it is the default, the effort.
    fn model_label(&self) -> (String, String) {
        let model = if self.model.is_empty() {
            "Default model"
        } else {
            &self.model
        };
        let effort = self.efforts.iter().find(|e| e.0 == self.effort);
        let effort = effort.filter(|e| !e.0.is_empty());
        (
            model.replace('\t', " "),
            effort.map_or(String::new(), |e| crate::model_menu::effort_name(&e.1)),
        )
    }

    pub fn update_modes(&mut self, s: &crate::session::Session) {
        let choices = mode_choices_for(s);
        self.mode.clear();
        self.mode_values.clear();
        for (value, label) in choices {
            let label = label
                .replace(['|', '\t'], " ")
                .replace('\\', "\\\\")
                .replace('/', "\\/")
                .replace('&', "&&");
            self.mode.add_choice(&label);
            self.mode_values.push(value);
        }
        let current = if matches!(s.backend.as_str(), "acp" | "antigravity") {
            s.acp_modes["current"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&s.mode)
        } else {
            &s.mode
        };
        self.mode.set_value(
            self.mode_values
                .iter()
                .position(|v| v == current)
                .unwrap_or(0) as i32,
        );
    }

    pub fn set_mode_value(&mut self, val: &str) {
        let idx = self.mode_values.iter().position(|v| v == val).unwrap_or(0);
        self.mode.set_value(idx as i32);
    }

    pub fn mode_value(&self) -> Option<&str> {
        self.mode_values
            .get(self.mode.value() as usize)
            .map(String::as_str)
    }

    pub fn load(&mut self, tab: &Tab, cfg: &serde_json::Value) {
        let s = &tab.session;
        self.last_schema_slug = s.schema.clone();
        self.update_backends(&s.backend, cfg);
        self.cwd.set_value(&s.cwd);
        self.set_model_value(&s.model);
        self.update_efforts(s);
        self.agent.clear();
        self.agent.add_choice("Default agent");
        self.agent_values = vec![String::new()];
        let reg = crate::plugins::PluginRegistry::discover(&s.cwd, cfg);
        for a in reg.all_agents(&s.cwd) {
            self.agent
                .add_choice(&crate::util::escape_menu_label(&a.qualified_name));
            self.agent_values.push(a.qualified_name);
        }
        self.set_agent_value(&s.agent);
        self.update_modes(s);
        self.message.set_value(&s.draft);
        self.lock_options(s.live.is_some());
    }

    /// Selects an agent, adding one that no plugin offers here any more.
    pub fn set_agent_value(&mut self, val: &str) {
        let at = self.agent_values.iter().position(|v| v == val);
        let idx = at.unwrap_or_else(|| {
            self.agent.add_choice(&crate::util::escape_menu_label(val));
            self.agent_values.push(val.to_owned());
            self.agent_values.len() - 1
        });
        self.agent.set_value(idx as i32);
    }

    /// The selected agent, or an empty string for the default one.
    pub fn agent_value(&self) -> String {
        self.agent_values
            .get(self.agent.value().max(0) as usize)
            .cloned()
            .unwrap_or_default()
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
        let backend = self.backend_value().unwrap_or("").to_string();
        let model = self.model.clone();
        let effort = self.effort_value().unwrap_or("").to_string();
        let mode = self.mode_value().unwrap_or("").to_string();
        let agent = self.agent_value();
        let schema_slug = self.last_schema_slug.clone();
        self.inspector.sync_controls_only(
            &backend,
            &model,
            &effort,
            &mode,
            &agent,
            &schema_slug,
            locked,
        );
    }

    pub fn in_edit_mode(&self) -> bool {
        self.edit_mode.get()
    }

    pub fn set_edit_mode(&mut self, on: bool) {
        let was_on = self.edit_mode.replace(on);
        if was_on && !on {
            self.compose_manual_h = None;
        }
        if on {
            self.expand.set_tooltip("Exit text edit mode");
        } else {
            self.expand.set_tooltip("Text edit mode");
        }
        self.show_send_key();
        self.compose_box.redraw();
        self.message.redraw();
        self.expand.redraw();
    }

    /// Chooses between Enter and Ctrl+Enter for sending a message.
    pub fn set_ctrl_enter(&mut self, on: bool) {
        self.ctrl_enter.set(on);
        self.show_send_key();
    }

    fn show_send_key(&mut self) {
        let (message, send) = if self.edit_mode.get() {
            (
                "Text edit mode — Enter adds a line, Ctrl+Enter sends",
                "Send or queue (Ctrl+Enter)",
            )
        } else if self.ctrl_enter.get() {
            (
                "Ctrl+Enter sends, Enter adds a line",
                "Send or queue (Ctrl+Enter)",
            )
        } else {
            (
                "Enter sends, Shift+Enter adds a line",
                "Send or queue (Enter)",
            )
        };
        self.message.set_tooltip(message);
        self.send.set_tooltip(send);
    }

    pub fn toggle_edit_mode(&mut self) {
        let next = !self.edit_mode.get();
        self.compose_manual_h = None;
        self.set_edit_mode(next);
        self.message.take_focus().ok();
    }

    pub fn reset_compose_height(&mut self) {
        self.compose_manual_h = None;
        if self.edit_mode.get() {
            self.set_edit_mode(false);
        }
    }

    fn auto_compose_height(&self, text_w: i32, t: &Theme) -> i32 {
        let line_h = compose_line_height(t);
        let draft = self.message.value();
        let inner_w = (text_w - 8).max(40) as f64;
        draw::set_font(Font::Times, t.chat_size);
        let lines = count_wrapped_lines(&draft, inner_w, draw::width)
            .clamp(1, MAX_AUTO_COMPOSE_ROWS) as i32;
        line_h * lines + 8
    }

    /// Height of the text in the message box.
    fn target_compose_height(
        &self,
        compose_bottom: i32,
        log_top: i32,
        text_w: i32,
        t: &Theme,
    ) -> i32 {
        let line_h = compose_line_height(t);
        let min_h = line_h + 8;
        let max_auto_h = line_h * MAX_AUTO_COMPOSE_ROWS as i32 + 8;
        let avail = (compose_bottom - log_top).max(min_h + 40);
        let max_h = (avail - 90).max(max_auto_h.min(avail - 40)).max(min_h);
        if let Some(mh) = self.compose_manual_h {
            return mh.clamp(min_h, max_h);
        }
        if self.edit_mode.get() {
            let preferred = (avail * 55 / 100).max(max_auto_h + line_h * 3);
            return preferred.clamp(min_h, max_h);
        }
        self.auto_compose_height(text_w, t).clamp(min_h, max_h)
    }

    pub fn resize_compose(&mut self, mouse_y: i32, done: bool, t: &Theme) -> bool {
        let (compose_bottom, log_top, text_w) = self.compose_bounds;
        if compose_bottom <= 0 {
            return false;
        }
        let min_h = compose_line_height(t) + 8;
        let avail = (compose_bottom - log_top).max(min_h + 40);
        let max_h = (avail - 90).max(min_h);
        let desired = (compose_bottom - mouse_y - COMPOSE_DRAG_H / 2 - self.compose_above)
            .clamp(min_h, max_h);
        let auto_h = self.auto_compose_height(text_w, t);
        if done && !self.edit_mode.get() && desired <= auto_h + 6 {
            self.compose_manual_h = None;
        } else {
            self.compose_manual_h = Some(desired);
        }
        let next_h = self.target_compose_height(compose_bottom, log_top, text_w, t);
        next_h != self.compose_last_h
    }

    /// Whether the message box needs another height for its text. Call it after every change of
    /// the text: the send button lights up when there is something to send.
    pub fn compose_height_changed(&mut self, t: &Theme) -> bool {
        self.send.redraw();
        let (compose_bottom, log_top, text_w) = self.compose_bounds;
        if compose_bottom <= 0 {
            return true;
        }
        self.target_compose_height(compose_bottom, log_top, text_w, t) != self.compose_last_h
    }

    pub fn status(&mut self, tab: &Tab, mem: &str, cfg: &serde_json::Value) {
        let s = &tab.session;
        let warn = if s.live.is_none() {
            crate::connections::quick_warning(&s.backend, cfg)
        } else {
            None
        };
        let state = if tab.replay.is_some() {
            "Loading history"
        } else if s.running {
            "Running"
        } else if warn.is_some() {
            "Not connected"
        } else {
            "Ready"
        };
        let queue = if s.queue.is_empty() {
            String::new()
        } else {
            format!("   {} queued", s.queue.len())
        };
        let bg = s.running_bg();
        let bg_text = if bg == 0 {
            String::new()
        } else {
            format!("   {bg} bg")
        };
        let context = s
            .context_use()
            .and_then(|c| c.percent())
            .map(|p| format!("   context {p}%"))
            .unwrap_or_default();
        let warn_text = warn
            .as_deref()
            .map(|w| format!("   ⚠ {w}"))
            .unwrap_or_default();
        let files = s
            .attachments
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let attn_text = if self.attention_perms > 0 {
            format!("   ⚑ {} perm (Ctrl+J)", self.attention_perms)
        } else if self.attention_unread > 0 {
            format!("   ● {} unread (Ctrl+J)", self.attention_unread)
        } else {
            String::new()
        };
        if self.attention_perms > 0 || self.attention_unread > 0 {
            self.status
                .set_tooltip("Click or press Ctrl+J to jump to tab needing attention");
        } else {
            self.status.set_tooltip("");
        }
        self.memory.set_label(&format!("{mem}   "));
        self.status.set_label(&format!(
            "   {}   ·   {state}{queue}{bg_text}{context}{attn_text}{warn_text}   {}",
            s.backend,
            files.replace('@', "@@")
        ));
        let subagents_running = s
            .orchestrator
            .as_ref()
            .is_some_and(|o| o.session_active_count() > 0);
        if s.running || subagents_running {
            self.stop.activate()
        } else {
            self.stop.deactivate()
        }
        let has_pending_perms = !s.pending_main_perms.is_empty()
            || s.orchestrator
                .as_ref()
                .is_some_and(|o| !o.pending_permissions().is_empty());
        if has_pending_perms && !self.inspector_open {
            self.toggle_inspector.set_label("◨•");
            self.toggle_inspector
                .set_tooltip("Toggle right inspector (Ctrl+Shift+B) — pending permission request");
        } else {
            self.toggle_inspector.set_label("◨");
            self.toggle_inspector
                .set_tooltip("Toggle right inspector (Ctrl+Shift+B)");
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
        let icon_w = (t.size + 19).max(28);
        let edge = crate::navigation::MARGIN;
        let menu_w = paint::menu_bar_width(&MENUS, t);
        self.toggle.resize(edge, 4, icon_w, row);
        // The bar has a margin of its own: 3 pixels before its first title, 1 above and below.
        let menu_x = edge + icon_w + 1;
        self.menu.resize(menu_x, 3, menu_w, row + 2);
        let cwd_x = menu_x + menu_w;
        let cwd_w = (w - cwd_x - icon_w - edge - 4).max(80);
        self.cwd_box.resize(cwd_x, 4, cwd_w, row);
        self.folder.resize(cwd_x + 2, 6, icon_w - 2, row - 4);
        self.cwd
            .resize(cwd_x + icon_w + 7, 6, cwd_w - icon_w - 10, row - 4);
        self.toggle_inspector
            .resize(w - icon_w - edge, 4, icon_w, row);
        let status_h = t.size + 7;
        let show_insp = self.inspector_open && (w - x) >= 640;
        let iw = if show_insp {
            self.inspector_width
                .clamp(MIN_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH)
                .min(w - x - 420)
                .max(MIN_INSPECTOR_WIDTH)
        } else {
            0
        };
        let main_right = w - iw;
        self.nav.layout(
            tabs,
            active,
            peer,
            (x, top, main_right, h - top - status_h),
            t,
        );
        if iw > 0 {
            self.inspector
                .layout(main_right, top, iw, h - top - status_h);
        } else {
            self.inspector.layout(0, 0, 0, 0);
        }
        if side {
            let right = crate::navigation::sidebar_right(x, paint::scrollbar_size(t));
            let (fw, fh) = (right - edge, bar - 4);
            self.filter_box.resize(edge, top + 2, fw, fh);
            self.filter_box.show();
            let icon = 26;
            self.filter
                .resize(edge + icon, top + 4, fw - icon - 3, fh - 4);
            self.filter.show();
        } else {
            self.filter_box.hide();
            self.filter.hide();
        }
        let left = x + 9;
        let space = (main_right - left - 9).max(80);
        let (comp_left, comp_w) = composer_span(left, space, w, self.composer_max_width_pct);
        let comp_right = comp_left + comp_w;
        let options = h - status_h - row - 6;
        let mut y = top + bar + 7;
        let title_h = t.size + 5;
        if peer.is_some() {
            y += title_h + 3;
        } else {
            for title in &mut self.pane_titles {
                title.hide();
            }
        }
        let attachments = &tabs[active].session.attachments;
        let has_atts = !attachments.is_empty();
        self.has_attachments.set(has_atts);
        self.compose_above = if has_atts {
            CARD_PAD + crate::thumbs::TILE_H + 6
        } else {
            CARD_PAD - 2
        };
        let card_bottom = options - 6;
        let compose_bottom = card_bottom - tools_height(t);
        let text_w = (comp_w - 2 * CARD_PAD).max(60);
        let log_top_for_bounds = y + self.compose_above + COMPOSE_DRAG_H;
        self.compose_bounds = (compose_bottom, log_top_for_bounds, text_w);
        let compose_h = self.target_compose_height(compose_bottom, log_top_for_bounds, text_w, t);
        self.compose_last_h = compose_h;
        let compose = compose_bottom - compose_h;
        let card_top = compose - self.compose_above;
        let drag_y = card_top - COMPOSE_DRAG_H;
        self.thumbs.update(attachments);
        let strip = &mut self.thumbs.frame;
        if has_atts {
            strip.resize(
                comp_left + CARD_PAD,
                card_top + CARD_PAD,
                text_w,
                crate::thumbs::TILE_H,
            );
            strip.show();
        } else {
            strip.hide();
        }
        let log_bottom = drag_y;
        let active_id = tabs[active].id;
        let right_active = peer.is_some() && self.right == Some(active_id);
        for tab in tabs.iter_mut() {
            let Some(log) = &mut tab.log else { continue };
            let current = tab.id == active_id;
            if !current && peer != Some(tab.id) {
                log.view.group.hide();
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
            let new_h = (log_bottom - y).max(40);
            if log.cwd != tab.session.cwd {
                log.cwd = tab.session.cwd.clone();
            }
            log.view.resize(pos, y, width, new_h);
            log.view.group.show();
        }
        self.compose_drag
            .resize(comp_left, drag_y, comp_w, COMPOSE_DRAG_H);
        self.compose_box
            .resize(comp_left, card_top, comp_w, card_bottom - card_top);
        self.message
            .resize(comp_left + CARD_PAD, compose, text_w, compose_h);

        // In the box: what goes into the message on the left, what happens to it on the right.
        let tab = &tabs[active];
        let gap = 4;
        let tool = tool_size(t);
        let tools = card_bottom - CARD_PAD + 2 - tool;
        self.attach
            .resize(comp_left + CARD_PAD - 2, tools, tool, tool);
        let mut end = comp_right - CARD_PAD + 2 - tool;
        self.send.resize(end, tools, tool, tool);
        if tab.session.running {
            end -= tool + gap + 2;
            self.stop.resize(end, tools, tool, tool);
            self.stop.show();
        } else {
            self.stop.hide();
        }
        if tab.session.compare_group.is_some() {
            let cmp_lbl = if tab.session.broadcast {
                "⇄ All"
            } else {
                "⇄ This"
            };
            let cmp_w = paint::button_width(cmp_lbl, t, false, 60);
            end -= cmp_w + gap + 2;
            self.compare_toggle
                .resize(end, tools + (tool - row) / 2, cmp_w, row);
            self.compare_toggle.set_label(cmp_lbl);
            self.compare_toggle.show();
        } else {
            self.compare_toggle.hide();
        }

        // Below it: the settings of the chat, and the tools for writing.
        self.expand
            .resize(comp_right - icon_w, options, icon_w, row);
        self.emoji_btn
            .resize(comp_right - 2 * icon_w - 2, options, icon_w, row);
        self.chat_menu.resize(comp_left, options, icon_w, row);
        let left = comp_left + icon_w + 2;
        let room = comp_right - 2 * icon_w - 2 - gap - left;
        let (model, effort) = self.model_label();
        self.model_btn.set_label(&format!("{model}\t{effort}"));
        let of =
            |c: &Choice| paint::flat_width(&c.choice().unwrap_or_default(), "", t).min(t.size * 16);
        let mut widths = [
            of(&self.backend),
            paint::flat_width(&model, &effort, t).min(t.size * 26),
            of(&self.mode),
            of(&self.agent),
        ];
        let sum = |w: &[i32]| w.iter().sum::<i32>() + 2 * w.len() as i32;
        let show_agent = tab.session.backend == "claude" && sum(&widths) <= room;
        if !show_agent {
            widths[3] = 0;
        }
        let over = sum(&widths[..3]) - room;
        if over > 0 {
            // The model has the longest name, so it gives way first.
            let cut = over.min((widths[1] - 90).max(0));
            widths[1] -= cut;
            let rest = (over - cut + 2) / 3;
            for w in &mut widths[..3] {
                *w = (*w - rest).max(40);
            }
        }
        let mut pos = left;
        for (w, width) in [
            self.backend.as_base_widget(),
            self.model_btn.as_base_widget(),
            self.mode.as_base_widget(),
            self.agent.as_base_widget(),
        ]
        .iter_mut()
        .zip(widths)
        {
            w.resize(pos, options, width, row);
            pos += width + 2;
        }
        if show_agent {
            self.agent.show();
        } else {
            self.agent.hide();
        }
        let mem_width = 17 * t.size;
        self.status.resize(0, h - status_h, w - mem_width, status_h);
        self.memory
            .resize(w - mem_width, h - status_h, mem_width, status_h);
        self.window.redraw();
    }
}

/// Computes `(composer_left, composer_width)` centered within `[left .. left + space]`,
/// capped to `max_pct` of the total `window_w` (with a sensible minimum so controls fit).
pub(crate) fn composer_span(left: i32, space: i32, window_w: i32, max_pct: i32) -> (i32, i32) {
    let pct = crate::theme::clamp_composer_max_width_pct(max_pct);
    if pct >= 100 {
        return (left, space);
    }
    let max_w = ((window_w * pct) / 100).max(420);
    let comp_w = space.min(max_w);
    let comp_left = left + (space - comp_w) / 2;
    (comp_left, comp_w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composer_span_caps_and_centers_when_wide() {
        // Wide window with sidebars closed: 60% of 1600 = 960, centered in [9..1591] (space 1582)
        assert_eq!(
            composer_span(9, 1582, 1600, 60),
            (9 + (1582 - 960) / 2, 960)
        );
        // Sidebars open so available space (700) is smaller than 60% of 1600 (960)
        assert_eq!(composer_span(260, 700, 1600, 60), (260, 700));
        // 100% disables the cap
        assert_eq!(composer_span(9, 1582, 1600, 100), (9, 1582));
        // Minimum readable floor prevents collapsing too narrowly
        assert_eq!(composer_span(9, 600, 800, 35), (9 + (600 - 420) / 2, 420));
    }

    fn mono(s: &str) -> f64 {
        s.chars().count() as f64 * 10.0
    }

    #[test]
    fn wrapped_lines_count_hard_and_soft_breaks() {
        assert_eq!(count_wrapped_lines("", 100.0, mono), 1);
        assert_eq!(count_wrapped_lines("hello", 100.0, mono), 1);
        assert_eq!(count_wrapped_lines("hello\n", 100.0, mono), 2);
        assert_eq!(count_wrapped_lines("a\nb\nc\nd\ne\nf", 100.0, mono), 6);
        // "hello world again" -> "hello" (50) + " " (10) + "world" (50) = 110 > 100 -> wraps!
        assert_eq!(count_wrapped_lines("hello world again", 100.0, mono), 3);
        // Single long word breaks across lines
        assert_eq!(
            count_wrapped_lines("abcdefghijklmnopqrstuvwxy", 100.0, mono),
            3
        );
    }
}
