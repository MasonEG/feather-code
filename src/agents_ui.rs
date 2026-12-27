//! The agent manager: view, create, edit and delete agent definitions (`agent_files.rs`).

use crate::agent_catalog::{available_models_for_backend, STANDARD_EFFORTS};
use crate::agent_files::{self, AgentFile, Form as Fields, Place, Status};
use crate::agents::{self, AgentDef};
use crate::form_layout::{Cell, Form, Width};
use crate::modal::{self, EmitTo};
use crate::paint;
use crate::plugins::PluginRegistry;
use crate::theme::Theme;
use crate::util::{escape_menu_label, shorten_home};
use fltk::{
    app,
    browser::HoldBrowser,
    button::{Button, CheckButton},
    enums::{Align, CallbackTrigger, Event, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::{Input, MultilineInput},
    menu::Choice,
    prelude::*,
    text::{TextBuffer, TextEditor, WrapMode},
};
use serde_json::Value;
use std::{
    cell::{Cell as Shared, RefCell},
    path::Path,
    rc::Rc,
};

/// The modes an agent definition can ask for, with what they do.
const MODES: &[(&str, &str)] = &[
    ("", "Default"),
    ("default", "Ask (default)"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan only"),
    ("auto", "Auto"),
    ("dontAsk", "Do not ask"),
    ("bypassPermissions", "Bypass permissions"),
];

const TEMPLATE: &str = "You are a specialist for …\n\nWhen you are started:\n\n1. …\n2. …\n";

pub struct Outcome {
    /// Files were written or deleted.
    pub changed: bool,
    /// The agent to use, if that button was pressed.
    pub chosen: Option<String>,
    /// The agents that are in use now.
    pub agents: Vec<AgentDef>,
}

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

fn name_of(def: &AgentDef) -> &str {
    if def.qualified_name.is_empty() {
        &def.name
    } else {
        &def.qualified_name
    }
}

fn row_text(f: &AgentFile) -> String {
    let note = match f.status {
        Status::InUse => "",
        Status::Overridden(_) => ", overridden",
        Status::Untrusted => ", untrusted",
    };
    esc(&format!("{}  [{}{note}]", f.def.name, f.place.tag()))
}

fn matches(f: &AgentFile, query: &str) -> bool {
    let all = format!(
        "{} {} {}",
        name_of(&f.def),
        f.def.description,
        f.place.label()
    )
    .to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| all.contains(word))
}

/// What is open in the editor.
struct Open {
    /// `None` for an agent that has no file yet.
    file: Option<AgentFile>,
    place: Place,
    /// The text that the form or the text view started from.
    text: String,
    /// The text without the user's changes.
    saved: String,
}

struct Ui {
    /// The text editors take no input.
    read_only: Rc<Shared<bool>>,
    form: Rc<RefCell<Form<()>>>,
    scroll: Scroll,
    editor: TextEditor,
    raw: TextBuffer,
    as_text: bool,
    list: HoldBrowser,
    rows: Vec<usize>,
    path: Frame,
    heading: Frame,
    name: Input,
    place: Choice,
    description: MultilineInput,
    model: crate::model_picker::ModelField,
    effort: Choice,
    efforts: Vec<String>,
    mode: Choice,
    modes: Vec<String>,
    tools: Input,
    blocked: Input,
    turns: Input,
    worktree: CheckButton,
    note: Frame,
    prompt: TextBuffer,
    status: Frame,
    toggle: Button,
    duplicate: Button,
    delete: Button,
    reveal: Button,
    save: Button,
    choose: Option<Button>,
}

fn fill(choice: &mut Choice, options: &[(&str, &str)], now: &str) -> Vec<String> {
    choice.clear();
    let mut values = Vec::new();
    for (value, label) in options {
        choice.add_choice(&escape_menu_label(label));
        values.push((*value).to_string());
    }
    let at = values.iter().position(|v| v == now).unwrap_or_else(|| {
        // Something else in the file: keep it.
        choice.add_choice(&escape_menu_label(now));
        values.push(now.to_string());
        values.len() - 1
    });
    choice.set_value(at as i32);
    values
}

fn set_active<W: WidgetExt>(w: &mut W, on: bool) {
    if on {
        w.activate();
    } else {
        w.deactivate();
    }
    w.redraw();
}

impl Ui {
    fn fields(&self) -> Fields {
        let pick = |c: &Choice, values: &[String]| {
            usize::try_from(c.value())
                .ok()
                .and_then(|i| values.get(i).cloned())
                .unwrap_or_default()
        };
        Fields {
            name: self.name.value().trim().into(),
            description: self.description.value().trim().into(),
            model: self.model.normalized_value().trim().into(),
            effort: pick(&self.effort, &self.efforts),
            permission_mode: pick(&self.mode, &self.modes),
            tools: agents::parse_list(&self.tools.value()).join(", "),
            blocked: agents::parse_list(&self.blocked.value()).join(", "),
            max_turns: self.turns.value().trim().into(),
            worktree: self.worktree.value(),
            prompt: self.prompt.text().trim_end().into(),
        }
    }

    /// The file as it would be saved now.
    fn text(&self, open: &Open) -> String {
        if self.as_text {
            self.raw.text()
        } else {
            self.fields().write_into(&open.text)
        }
    }

    /// Whether there are changes to lose.
    fn dirty(&self, open: &Open) -> bool {
        !open.place.is_plugin() && self.text(open) != open.saved
    }

    /// Shows `open` in the form or as text.
    fn show(&mut self, open: &Open, places: &[Place], theme: &Theme) {
        let writable = !open.place.is_plugin();
        let f = Fields::read(&open.text);
        self.raw.set_text(&open.text);
        self.name.set_value(&f.name);
        self.description.set_value(&f.description);
        let _ = self.description.set_position(0);
        self.model.set_value(&f.model);
        let mut efforts = vec![("", "Default")];
        efforts.extend(STANDARD_EFFORTS.iter().map(|e| (*e, *e)));
        self.efforts = fill(&mut self.effort, &efforts, &f.effort);
        self.modes = fill(&mut self.mode, MODES, &f.permission_mode);
        self.tools.set_value(&f.tools);
        self.blocked.set_value(&f.blocked);
        self.turns.set_value(&f.max_turns);
        self.worktree.set_value(f.worktree);
        self.prompt.set_text(&f.prompt);

        self.place.clear();
        let shown: Vec<&Place> = if open.file.is_some() {
            vec![&open.place]
        } else {
            places.iter().collect()
        };
        for p in &shown {
            self.place.add_choice(&escape_menu_label(&p.label()));
        }
        let at = shown.iter().position(|p| **p == open.place).unwrap_or(0);
        self.place.set_value(at as i32);
        set_active(&mut self.place, open.file.is_none());

        let title = match &open.file {
            Some(file) => format!("Agent: {}", name_of(&file.def)),
            None => "New agent".into(),
        };
        self.heading.set_label(&esc(&title));
        let path = match &open.file {
            Some(file) => shorten_home(file.path()),
            None => "Not saved yet".into(),
        };
        self.path.set_label(&esc(&path));
        self.path.set_tooltip(&esc(&path));

        let mut notes = Vec::new();
        match open.file.as_ref().map(|f| &f.status) {
            Some(Status::Overridden(by)) => notes.push(format!(
                "Not used: an agent of the same name counts more ({by})."
            )),
            Some(Status::Untrusted) => {
                notes.push("Not used until you trust this project.".to_string())
            }
            _ => {}
        }
        if !writable {
            notes.push("Belongs to a plugin. Duplicate it to change it.".to_string());
        }
        let others = agent_files::other_fields(&open.text);
        if !others.is_empty() {
            notes.push(format!(
                "Also set in the file, and kept: {}.",
                others.join(", ")
            ));
        }
        self.note.set_label(&esc(&notes.join(" ")));
        self.form.borrow_mut().set_visible((), !notes.is_empty());
        self.read_only.set(!writable);
        for mut w in [
            self.name.as_base_widget(),
            self.description.as_base_widget(),
            self.effort.as_base_widget(),
            self.mode.as_base_widget(),
            self.tools.as_base_widget(),
            self.blocked.as_base_widget(),
            self.turns.as_base_widget(),
            self.worktree.as_base_widget(),
        ] {
            set_active(&mut w, writable);
        }
        self.model.set_editable(writable);
        set_active(&mut self.save, writable);
        set_active(&mut self.duplicate, open.file.is_some());
        set_active(&mut self.delete, writable && open.file.is_some());
        let on_disk = open.file.as_ref().is_some_and(|f| f.path().exists());
        set_active(&mut self.reveal, on_disk);
        if let Some(b) = &mut self.choose {
            let usable = open.file.as_ref().is_none_or(|f| f.status == Status::InUse);
            set_active(b, usable);
        }
        self.arrange(theme);
    }

    fn arrange(&mut self, theme: &Theme) {
        self.toggle.set_label(if self.as_text {
            "Edit as form"
        } else {
            "Edit as text"
        });
        if self.as_text {
            self.scroll.hide();
            self.editor.show();
        } else {
            self.editor.hide();
            self.scroll.show();
            self.form.borrow_mut().place();
        }
        self.toggle.set_label_size(theme.size);
        if let Some(mut w) = self.toggle.window() {
            w.redraw();
        }
    }

    fn fill_list(&mut self, files: &[AgentFile], query: &str, open: &Open) {
        self.list.clear();
        self.rows.clear();
        for (i, f) in files.iter().enumerate() {
            if !matches(f, query) {
                continue;
            }
            self.list.add(&row_text(f));
            self.rows.push(i);
            if open.file.as_ref().is_some_and(|o| o.path() == f.path()) {
                self.list.select(self.rows.len() as i32);
            }
        }
        self.list.redraw();
    }

    fn say(&mut self, text: &str) {
        self.status.set_label(&esc(text));
        self.status.redraw();
    }
}

fn new_agent(places: &[Place], files: &[AgentFile]) -> Open {
    let text = Fields {
        name: agent_files::free_name("new-agent", files),
        prompt: TEMPLATE.into(),
        ..Default::default()
    }
    .write_into("");
    Open {
        file: None,
        place: places[0].clone(),
        saved: text.clone(),
        text,
    }
}

fn open_file(file: &AgentFile) -> Open {
    Open {
        file: Some(file.clone()),
        place: file.place.clone(),
        text: file.text.clone(),
        saved: file.text.clone(),
    }
}

/// Writes what is in the editor. Returns where, or `None` if the user kept the file on disk.
fn store(
    ui: &Ui,
    open: &Open,
    files: &[AgentFile],
    cwd: &str,
    config_dir: &Path,
) -> Result<Option<std::path::PathBuf>, String> {
    let text = ui.text(open);
    let fields = Fields::read(&text);
    fields.check()?;
    let own = open.file.as_ref().map(|f| f.path());
    if let Some(other) = files
        .iter()
        .find(|f| f.def.name == fields.name && f.place == open.place && Some(f.path()) != own)
    {
        return Err(format!(
            "There is already an agent named {} in {}.",
            fields.name,
            shorten_home(other.path())
        ));
    }
    let path = match &open.file {
        Some(file) => {
            let now = std::fs::read_to_string(file.path()).ok();
            if now.as_deref().is_some_and(|t| t != file.text && t != text) {
                let ask =
                    "The file was changed outside this window since you opened it. Replace it \
                           with your version?";
                if !crate::prompt::confirm(ask, "Cancel", "Replace") {
                    return Ok(None);
                }
            }
            file.path().to_path_buf()
        }
        None => agent_files::new_path(&open.place, config_dir, &fields.name)?,
    };
    agent_files::save(&open.place, cwd, &path, &text)?;
    Ok(Some(path))
}

/// Whether the project's agents count once the user's edits are taken over. The first agent in a project without content
/// makes it trusted, see `trust::absorb_own_edits`. Ask before the first edit.
pub fn project_counts(cfg: &Value, cwd: &str) -> bool {
    crate::trust::is_project_trusted(cfg, cwd) || crate::trust::empty_hash(cwd).is_some()
}

/// Opens the manager with `current` selected. `trusted` is from [`project_counts`]. `use_label` names a button that returns an agent to the caller.
pub fn dialog(
    cfg: &Value,
    cwd: &str,
    config_dir: &Path,
    trusted: bool,
    current: &str,
    use_label: Option<&str>,
) -> Outcome {
    #[derive(Clone, Copy)]
    enum Msg {
        Filter,
        Select,
        New,
        Duplicate,
        Delete,
        Place,
        Toggle,
        Reveal,
        Save,
        Close,
        Use,
    }
    let theme = Theme::from_config(cfg);
    let registry = PluginRegistry::discover(cwd, cfg);
    let read = || agent_files::list(cwd, config_dir, &registry, trusted);
    let places = agent_files::places(cwd);
    let mut files = read();

    let row_h = paint::row_height(&theme);
    let size = paint::control_size(&theme);
    let (screen_w, screen_h) = paint::screen_size();
    let win_w = (screen_w * 7 / 8).min(theme.size * 80);
    let win_h = (screen_h * 7 / 8).min(theme.size * 60);
    let left_w = {
        let buttons: i32 = ["New", "Duplicate", "Delete"]
            .iter()
            .map(|l| paint::button_width(l, &theme, false, 62) + 8)
            .sum();
        let rows = files.iter().map(|f| paint::label_width(&row_text(f), size));
        (buttons - 8).max((rows.max().unwrap_or(0) + 24).min(theme.size * 20))
    };
    let right_x = 18 + left_w + 14;
    let right_w = win_w - right_x - 18;
    let footer_y = win_h - 18 - row_h;
    let body_h = footer_y - 14 - 18;

    let mut win = paint::dialog(win_w, win_h, "Agents", &theme);
    win.make_resizable(true);
    let (tx, rx) = modal::channel::<Msg>();
    let button = |x: i32, y: i32, w: i32, label: &str, primary: bool, msg: Msg| {
        let mut b = Button::new(x, y, w, row_h, None);
        b.set_label(label);
        paint::button(&mut b, &theme, primary);
        b.emit_to(&tx, msg);
        b
    };

    let read_only = Rc::new(Shared::new(false));
    let body = Group::new(18, 18, win_w - 36, body_h, None);
    let left = Group::new(18, 18, left_w, body_h, None);
    let mut filter = Input::new(18, 18, left_w, row_h, None);
    paint::input(&mut filter, &theme);
    paint::placeholder(&mut filter, &theme, "Filter agents");
    filter.set_trigger(CallbackTrigger::Changed);
    filter.emit_to(&tx, Msg::Filter);
    let list_y = 18 + row_h + 8;
    let mut list = HoldBrowser::new(18, list_y, left_w, body_h - 2 * (row_h + 8), None);
    paint::list_or(&mut list, &theme, "No agents yet");
    list.emit_to(&tx, Msg::Select);
    let mut x = 18;
    let mut left_button = |label: &str, msg: Msg| {
        let w = paint::button_width(label, &theme, false, 62);
        let b = button(x, 18 + body_h - row_h, w, label, false, msg);
        x += w + 8;
        b
    };
    let mut new_btn = left_button("New", Msg::New);
    new_btn.set_tooltip("Create an agent");
    let mut duplicate = left_button("Duplicate", Msg::Duplicate);
    duplicate
        .set_tooltip("Start a new agent from this one, for example to change one from a plugin");
    let mut delete = left_button("Delete", Msg::Delete);
    delete.set_tooltip("Move the agent's file to the Trash");
    left.end();
    left.resizable(&list);

    let right = Group::new(right_x, 18, right_w, body_h, None);
    let head = Group::new(right_x, 18, right_w, row_h, None);
    let toggle_w = paint::button_width("Edit as form", &theme, false, 78).max(paint::button_width(
        "Edit as text",
        &theme,
        false,
        78,
    ));
    let mut path = Frame::new(right_x, 18, right_w - toggle_w - 8, row_h, None);
    paint::hint(&mut path, &theme);
    path.set_align(Align::Left | Align::Inside | Align::Clip);
    let mut toggle = button(
        right_x + right_w - toggle_w,
        18,
        toggle_w,
        "Edit as text",
        false,
        Msg::Toggle,
    );
    toggle.set_tooltip("Switch between the fields and the Markdown file itself");
    head.end();
    head.resizable(&path);

    let pane_y = 18 + row_h + 8;
    let pane_h = body_h - row_h - 8;
    let panes = Group::new(right_x, pane_y, right_w, pane_h, None);
    let mut editor = TextEditor::new(right_x, pane_y, right_w, pane_h, None);
    let mut raw = TextBuffer::default();
    raw.can_undo(true);
    editor.set_buffer(raw.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, &theme, true);
    let md = Rc::new(RefCell::new("agent.md".to_string()));
    crate::inspector::highlight_view(&mut editor, md, &theme);
    guard(&mut editor, &read_only);
    editor.hide();

    let mut scroll = Scroll::new(right_x, pane_y, right_w, pane_h, None);
    scroll.set_type(ScrollType::Vertical);
    paint::scroll(&mut scroll, &theme, true);
    let caption_w = ["Description", "Permission mode", "Allowed tools"]
        .iter()
        .map(|l| paint::label_width(l, size))
        .max()
        .unwrap_or(150)
        + 8;
    let frame = |text: &str, style: fn(&mut Frame, &Theme)| {
        let mut f = Frame::new(0, 0, 100, row_h, None);
        f.set_label(&esc(text));
        style(&mut f, &theme);
        f
    };
    let caption = |text: &str| frame(text, paint::caption);
    let side = |text: &str| Cell::new(&caption(text), Width::Fixed(paint::label_width(text, size)));
    let input = |tip: &str| {
        let mut i = Input::new(0, 0, 100, row_h, None);
        paint::input(&mut i, &theme);
        i.set_tooltip(tip);
        i
    };
    let choice = |tip: &str| {
        let mut c = Choice::new(0, 0, 100, row_h, None);
        paint::choice(&mut c, &theme);
        c.set_tooltip(tip);
        c
    };
    let wide = |min: i32| Width::Fill(min);

    let mut form: Form<()> = Form::new(&scroll, caption_w, &theme);
    form.section(false);
    let heading = frame("", paint::heading);
    form.heading(vec![Cell::new(&heading, wide(100))]);
    let note = frame("", paint::hint);
    form.hint(&note, false).key(());
    let name = input(
        "What agents and schemas call it. Lowercase words joined by hyphens work everywhere.",
    );
    form.field(&caption("Name"), vec![Cell::new(&name, wide(200))]);
    let mut place = choice("The folder for the file. Claude Code itself reads the shared ones.");
    place.emit_to(&tx, Msg::Place);
    form.field(&caption("Kept in"), vec![Cell::new(&place, wide(200))]);
    let mut description = MultilineInput::new(0, 0, 100, 3 * row_h, None);
    paint::input(&mut description, &theme);
    description.set_wrap(true);
    description.set_tab_nav(true);
    description.set_tooltip("When to use this agent. Other agents choose by this text.");
    form.field(
        &caption("Description"),
        vec![Cell::new(&description, wide(200))],
    )
    .tall(row_h * 5 / 2);
    let mut model = crate::model_picker::ModelField::new(0, 0, 200, row_h, None);
    model.apply_dialog_theme(&theme);
    let mut models = available_models_for_backend(cfg, "claude");
    models.insert(0, "inherit".into());
    model.set_models(models);
    model.set_tooltip(
        "Blank or inherit: the model of whoever starts it.\nA schema role on another connection ignores a model that is not offered there.",
    );
    let effort = choice("Used when a schema role runs as this agent");
    form.field(
        &caption("Model"),
        vec![
            Cell::model(&model, 170),
            side("Effort"),
            Cell::new(&effort, Width::Fixed((theme.size * 8).max(120))),
        ],
    );
    let mode =
        choice("What it may do without asking. It never gets more than the chat that starts it.");
    let turns = input("Stops after this many turns. Empty: no limit.");
    form.field(
        &caption("Permission mode"),
        vec![
            Cell::new(&mode, wide(150)),
            side("Max turns"),
            Cell::new(&turns, Width::Fixed((theme.size * 5).max(80))),
        ],
    );
    let tools =
        input("Comma-separated, such as Read, Grep, Bash or mcp__server. Empty allows all tools.");
    form.field(
        &caption("Allowed tools"),
        vec![Cell::new(&tools, wide(200))],
    );
    let blocked = input("Comma-separated tools it never gets");
    form.field(
        &caption("Blocked tools"),
        vec![Cell::new(&blocked, wide(200))],
    );
    let mut worktree = CheckButton::new(0, 0, 100, row_h, "Work in a git worktree of its own");
    paint::check(&mut worktree, &theme);
    form.line(0, vec![Cell::new(&worktree, wide(200))]);
    form.section(true);
    form.heading(vec![Cell::new(
        &frame("Instructions", paint::heading),
        wide(100),
    )]);
    let mut prompt = TextBuffer::default();
    prompt.can_undo(true);
    let mut prompt_editor = TextEditor::new(0, 0, 100, 8 * row_h, None);
    prompt_editor.set_buffer(prompt.clone());
    prompt_editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut prompt_editor, &theme, true);
    let md = Rc::new(RefCell::new("agent.md".to_string()));
    crate::inspector::highlight_view(&mut prompt_editor, md, &theme);
    guard(&mut prompt_editor, &read_only);
    form.line(0, vec![Cell::new(&prompt_editor, wide(200))])
        .takes_rest(8 * row_h);
    scroll.end();
    panes.end();
    panes.resizable(&scroll);
    right.end();
    right.resizable(&panes);
    body.end();
    body.resizable(&right);
    let form_min_w = form.min_width();
    let form = Rc::new(RefCell::new(form));
    {
        let form = form.clone();
        scroll.resize_callback(move |_, _, _, _, _| {
            if let Ok(mut form) = form.try_borrow_mut() {
                form.place();
            }
        });
    }

    let footer = Group::new(18, footer_y, win_w - 36, row_h, None);
    let mut right_edge = win_w - 18;
    let mut foot_button = |label: &str, primary: bool, msg: Msg| {
        let w = paint::button_width(label, &theme, primary, 92);
        let b = button(right_edge - w, footer_y, w, label, primary, msg);
        right_edge -= w + 8;
        b
    };
    let mut save = foot_button("Save", true, Msg::Save);
    save.set_tooltip("Ctrl+S");
    let _close = foot_button("Close", false, Msg::Close);
    let choose = use_label.map(|l| foot_button(l, false, Msg::Use));
    let reveal = foot_button("Reveal", false, Msg::Reveal);
    let mut status = Frame::new(18, footer_y, right_edge - 18, row_h, None);
    paint::hint(&mut status, &theme);
    footer.end();
    footer.resizable(&status);
    win.end();
    win.resizable(&body);
    let min_w = (right_x + form_min_w + 18).max(win_w - right_edge + 200);
    win.size_range(min_w.min(win_w), (row_h * 14).min(win_h), 0, 0);
    win.emit_to(&tx, Msg::Close);
    {
        let tx = tx.clone();
        win.handle(move |_, ev| {
            if ev != Event::KeyDown {
                return false;
            }
            let key = app::event_key();
            if key == Key::Escape {
                tx.send(Msg::Close);
            } else if app::is_event_ctrl()
                && (key == Key::from_char('s') || key == Key::from_char('S'))
            {
                tx.send(Msg::Save);
            } else {
                return false;
            }
            true
        });
    }

    let mut ui = Ui {
        read_only,
        form,
        scroll,
        editor: editor.clone(),
        raw,
        as_text: false,
        list,
        rows: Vec::new(),
        path,
        heading,
        name,
        place,
        description,
        model,
        effort,
        efforts: Vec::new(),
        mode,
        modes: Vec::new(),
        tools,
        blocked,
        turns,
        worktree,
        note,
        prompt,
        status,
        toggle,
        duplicate,
        delete,
        reveal,
        save,
        choose,
    };
    let mut open = files
        .iter()
        .find(|f| name_of(&f.def) == current && f.status == Status::InUse)
        .or(files.first())
        .map_or_else(|| new_agent(&places, &files), open_file);
    ui.show(&open, &places, &theme);
    ui.fill_list(&files, "", &open);
    if files.is_empty() {
        ui.say("No agents yet. Fill this in to make the first.");
    }

    let mut changed = false;
    let mut chosen = None;
    win.show();
    while win.shown() {
        app::wait();
        while let Some(msg) = rx.recv() {
            // Leaving an agent with changes: save them, drop them, or stay.
            let leaves = match msg {
                Msg::Select | Msg::New | Msg::Duplicate | Msg::Close => true,
                Msg::Use => !open.place.is_plugin(),
                _ => false,
            };
            let mut save_now = matches!(msg, Msg::Save);
            if leaves && ui.dirty(&open) {
                let ask = format!("Save the changes to {}?", ui.fields_name(&open));
                match crate::prompt::choose(&ask, "Keep editing", "Save", "Discard") {
                    Some(1) => save_now = true,
                    Some(_) => {
                        open.text = open.saved.clone();
                        ui.show(&open, &places, &theme);
                    }
                    None => {
                        ui.fill_list(&files, &filter.value(), &open);
                        continue;
                    }
                }
            } else if matches!(msg, Msg::Use) && open.file.is_none() {
                save_now = true;
            }
            // The row that was clicked, before saving sorts the list again.
            let clicked = usize::try_from(ui.list.value() - 1)
                .ok()
                .and_then(|r| ui.rows.get(r))
                .map(|i| files[*i].path().to_path_buf());
            if save_now {
                if open.place.is_plugin() {
                    continue;
                }
                match store(&ui, &open, &files, cwd, config_dir) {
                    Ok(Some(path)) => {
                        changed = true;
                        files = read();
                        if let Some(f) = files.iter().find(|f| same_file(f.path(), &path)) {
                            open = open_file(f);
                        }
                        ui.show(&open, &places, &theme);
                        ui.fill_list(&files, &filter.value(), &open);
                        ui.say("Saved. Running chats use it after a restart.");
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        crate::prompt::alert(&e);
                        ui.fill_list(&files, &filter.value(), &open);
                        continue;
                    }
                }
            }
            match msg {
                Msg::Filter => ui.fill_list(&files, &filter.value(), &open),
                Msg::Select => {
                    let Some(f) = clicked.and_then(|p| files.iter().find(|f| f.path() == p)) else {
                        continue;
                    };
                    open = open_file(f);
                    ui.show(&open, &places, &theme);
                    ui.fill_list(&files, &filter.value(), &open);
                    ui.scroll.scroll_to(0, 0);
                    ui.say("");
                }
                Msg::New => {
                    open = new_agent(&places, &files);
                    ui.show(&open, &places, &theme);
                    ui.fill_list(&files, &filter.value(), &open);
                    ui.say("");
                    ui.focus_name();
                }
                Msg::Duplicate => {
                    let Some(file) = &open.file else { continue };
                    let mut fields = Fields::read(&file.text);
                    fields.name =
                        agent_files::free_name(&format!("{}-copy", file.def.name), &files);
                    let text = fields.write_into(&file.text);
                    let place = if file.place.is_plugin() || !places.contains(&file.place) {
                        places[0].clone()
                    } else {
                        file.place.clone()
                    };
                    open = Open {
                        file: None,
                        place,
                        saved: text.clone(),
                        text,
                    };
                    ui.show(&open, &places, &theme);
                    ui.fill_list(&files, &filter.value(), &open);
                    ui.say("A copy. It gets its file when you save it.");
                    ui.focus_name();
                }
                Msg::Delete => {
                    let Some(file) = open.file.clone().filter(|f| !f.place.is_plugin()) else {
                        continue;
                    };
                    let ask = format!(
                        "Move {} to the Trash?\n\nChats and schemas that use {} will no longer find it.",
                        shorten_home(file.path()),
                        file.def.name
                    );
                    if !crate::prompt::confirm(&ask, "Cancel", "Move to Trash") {
                        continue;
                    }
                    if let Err(e) = agent_files::delete(&file.place, cwd, file.path()) {
                        crate::prompt::alert(&e);
                        continue;
                    }
                    changed = true;
                    files = read();
                    open = files
                        .first()
                        .map_or_else(|| new_agent(&places, &files), open_file);
                    ui.show(&open, &places, &theme);
                    ui.fill_list(&files, &filter.value(), &open);
                    ui.say(&format!("Moved {} to the Trash.", file.def.name));
                }
                Msg::Place => {
                    let at = ui.place.value().max(0) as usize;
                    if let (None, Some(p)) = (&open.file, places.get(at)) {
                        open.place = p.clone();
                    }
                }
                Msg::Toggle => {
                    open.text = ui.text(&open);
                    ui.as_text = !ui.as_text;
                    ui.show(&open, &places, &theme);
                }
                Msg::Reveal => {
                    if let Some(f) = &open.file {
                        if let Err(e) = crate::sys::reveal(f.path()) {
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::Save => {}
                Msg::Close => win.hide(),
                Msg::Use => {
                    let Some(f) = open.file.as_ref().filter(|f| f.status == Status::InUse) else {
                        continue;
                    };
                    chosen = Some(name_of(&f.def).to_string());
                    win.hide();
                }
            }
        }
    }
    editor.set_buffer(None);
    prompt_editor.set_buffer(None);
    app::delete_widget(win);
    Outcome {
        changed,
        chosen,
        agents: files
            .into_iter()
            .filter(|f| f.status == Status::InUse)
            .map(|f| f.def)
            .collect(),
    }
}

/// Has `editor` ignore what would change its text while `read_only` is set. Moving and copying still work.
fn guard(editor: &mut TextEditor, read_only: &Rc<Shared<bool>>) {
    let read_only = read_only.clone();
    editor.handle(move |_, ev| {
        if !read_only.get() {
            return false;
        }
        match ev {
            Event::Paste => true,
            Event::KeyDown => {
                let key = app::event_key();
                let command = app::is_event_ctrl() || app::is_event_command();
                let copies = ['a', 'c'].iter().any(|c| key == Key::from_char(*c));
                let moves = [
                    Key::Left,
                    Key::Right,
                    Key::Up,
                    Key::Down,
                    Key::Home,
                    Key::End,
                    Key::PageUp,
                    Key::PageDown,
                ]
                .contains(&key);
                // Not taken: these go on to the window, too.
                let window = key == Key::Escape;
                !(moves || window || (command && copies))
            }
            _ => false,
        }
    });
}

/// The project's folders are resolved, so the same file may be written in two ways.
fn same_file(a: &Path, b: &Path) -> bool {
    use crate::platform::RealPath;
    a == b || matches!((a.real_path(), b.real_path()), (Ok(a), Ok(b)) if a == b)
}

impl Ui {
    fn fields_name(&self, open: &Open) -> String {
        let name = Fields::read(&self.text(open)).name;
        if name.is_empty() {
            "this agent".into()
        } else {
            name
        }
    }

    fn focus_name(&mut self) {
        if !self.as_text {
            let _ = self.name.take_focus();
            let _ = self.name.set_mark(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_say_what_is_not_used_and_the_filter_looks_at_every_word() {
        let mut f = AgentFile {
            def: AgentDef {
                name: "code@reviewer".into(),
                description: "Finds bugs in Rust".into(),
                ..Default::default()
            },
            place: Place::User,
            text: String::new(),
            status: Status::InUse,
        };
        assert_eq!(row_text(&f), "code@@reviewer  [User]");
        f.status = Status::Overridden("Project".into());
        assert_eq!(row_text(&f), "code@@reviewer  [User, overridden]");
        assert!(matches(&f, "") && matches(&f, "RUST review"));
        assert!(!matches(&f, "rust python"));
    }

    #[test]
    fn a_new_agent_has_a_free_name_and_no_changes() {
        let places = [Place::User];
        let open = new_agent(&places, &[]);
        assert_eq!(open.text, open.saved);
        let fields = Fields::read(&open.text);
        assert_eq!(fields.name, "new-agent");
        assert!(fields.check().is_err(), "it still needs a description");
    }
}
