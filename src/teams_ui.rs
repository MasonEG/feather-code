//! The team editor: which agents a team has, who starts whom and how they work together (`teams.rs`).

use crate::agent_catalog;
use crate::agents::{self, AgentDef};
use crate::agents_ui::{self, fill, guard, pick, same_file, set_active};
use crate::form_layout::{Cell, Form, Width};
use crate::modal::{self, EmitTo};
use crate::paint;
use crate::plugins::PluginRegistry;
use crate::teams::{self, Chat, Place, Row, Status, Team, TeamFile};
use crate::theme::Theme;
use crate::util::{escape_menu_label, shorten_home};
use fltk::{
    app,
    browser::HoldBrowser,
    button::Button,
    enums::{Event, FrameType, Key},
    frame::Frame,
    group::{Group, Scroll, ScrollType},
    input::Input,
    menu::{Choice, MenuButton},
    misc::Spinner,
    prelude::*,
    text::{TextBuffer, TextEditor, WrapMode},
};
use serde_json::Value;
use std::{
    cell::{Cell as Shared, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};

const CHATS: &[(&str, &str)] = &[
    ("", "Off"),
    ("siblings", "Between agents with the same starter"),
    ("all", "Everyone, the main chat included"),
];
const NEW_AGENT: &str = "New agent…";

pub struct Outcome {
    /// Files of teams or agents were written or deleted.
    pub changed: bool,
    /// The team to use, if that button was pressed.
    pub chosen: Option<String>,
}

fn esc(s: &str) -> String {
    s.replace('@', "@@")
}

fn file_row(f: &TeamFile, status: &Status) -> String {
    let place = match &f.place {
        Place::Plugin(id) => id.clone(),
        p => p.label(),
    };
    let note = match status {
        _ if f.team.is_err() => ", unreadable",
        Status::InUse => "",
        Status::Overridden(_) => ", overridden",
        Status::Untrusted => ", untrusted",
    };
    esc(&format!("{}  [{place}{note}]", f.name()))
}

/// A line of the tree: the agent and how many, and what is worth knowing about it.
fn tree_row(
    row: &Row,
    team: &Team,
    agents: &[AgentDef],
    plugin: Option<&str>,
    cfg: &Value,
) -> (String, String) {
    let count = team.member(&row.name).map_or(1, |m| m.count);
    let mut name = format!("{}└ {}", "      ".repeat(row.depth - 1), row.name);
    if count > 1 {
        name.push_str(&format!(" ×{count}"));
    }
    let about = match agents::find(agents, &row.name, plugin) {
        _ if row.above => "see above".into(),
        None => "Not found: create it, or remove it here".into(),
        Some(def) if !def.extends.is_empty() => {
            format!("Builds on {}, which was not found", def.extends)
        }
        Some(def) => {
            let mut parts = vec![agent_catalog::summary(def, cfg)];
            if def.isolation.eq_ignore_ascii_case("worktree") {
                parts.push("worktree".into());
            }
            if !def.check.is_empty() {
                parts.push("checked".into());
            }
            parts.join(" · ")
        }
    };
    (name, about)
}

/// What is open in the editor.
struct Open {
    /// `None` for a team that has no file yet.
    file: Option<(TeamFile, Status)>,
    place: Place,
    /// The text without the user's changes.
    saved: String,
    team: Team,
}

impl Open {
    fn of(file: &(TeamFile, Status)) -> Self {
        Self {
            file: Some(file.clone()),
            place: file.0.place.clone(),
            saved: file.0.text.clone(),
            team: file.0.team.clone().unwrap_or_default(),
        }
    }

    fn new(place: Place, team: Team) -> Self {
        Self {
            file: None,
            place,
            saved: team.write_into(""),
            team,
        }
    }

    fn plugin(&self) -> Option<&str> {
        match &self.place {
            Place::Plugin(id) => Some(id),
            _ => None,
        }
    }

    fn writable(&self) -> bool {
        self.plugin().is_none() && self.file.as_ref().is_none_or(|(f, _)| f.team.is_ok())
    }

    fn path(&self) -> Option<&Path> {
        self.file.as_ref().map(|(f, _)| f.path.as_path())
    }
}

/// The rows of the form that come and go.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Note,
}

struct Ui {
    cfg: Value,
    theme: Theme,
    form: Rc<RefCell<Form<Part>>>,
    read_only: Rc<Shared<bool>>,
    list: HoldBrowser,
    heading: Frame,
    note: Frame,
    name: Input,
    place: Choice,
    description: Input,
    tree: HoldBrowser,
    rows: Vec<Row>,
    about: Frame,
    add: MenuButton,
    count: Spinner,
    edit: Button,
    remove: Button,
    budget: Input,
    chat: Choice,
    chats: Vec<String>,
    instructions: TextBuffer,
    status: Frame,
    duplicate: Button,
    delete: Button,
    reveal: Button,
    save: Button,
    choose: Button,
}

impl Ui {
    /// Takes over what the fields say. The tree changes the team itself.
    fn read(&self, open: &mut Open) -> Result<(), String> {
        let text = self.budget.value();
        let budget = text.trim().trim_start_matches('$').trim();
        let budget = match budget.parse::<f64>() {
            _ if budget.is_empty() => None,
            Ok(v) if v.is_finite() && v > 0.0 => Some(v),
            _ => return Err("The budget must be an amount above 0, or empty.".into()),
        };
        let team = &mut open.team;
        team.budget = budget;
        team.name = self.name.value().trim().into();
        team.description = self.description.value().trim().into();
        team.chat = match pick(&self.chat, &self.chats).as_str() {
            "all" => Chat::All,
            "siblings" => Chat::Siblings,
            _ => Chat::Off,
        };
        team.instructions = self.instructions.text().trim_end().into();
        Ok(())
    }

    /// Whether there are changes to lose.
    fn dirty(&self, open: &mut Open) -> bool {
        open.writable()
            && (self.read(open).is_err() || open.team.write_into(&open.saved) != open.saved)
    }

    fn show(&mut self, open: &Open, places: &[Place], agents: &[AgentDef]) {
        let team = &open.team;
        self.name.set_value(&team.name);
        self.description.set_value(&team.description);
        let _ = self.description.set_position(0);
        let budget = team.budget.map(|b| b.to_string()).unwrap_or_default();
        self.budget.set_value(&budget);
        let chat = match team.chat {
            Chat::Off => "",
            Chat::Siblings => "siblings",
            Chat::All => "all",
        };
        self.chats = fill(&mut self.chat, CHATS, chat);
        self.instructions.set_text(&team.instructions);

        let shown: Vec<&Place> = if open.file.is_some() {
            vec![&open.place]
        } else {
            places.iter().collect()
        };
        self.place.clear();
        for p in &shown {
            self.place.add_choice(&escape_menu_label(&p.label()));
        }
        let at = shown.iter().position(|p| **p == open.place).unwrap_or(0);
        self.place.set_value(at as i32);
        set_active(&mut self.place, open.file.is_none() && places.len() > 1);

        let (title, path) = match &open.file {
            Some((f, _)) => (format!("Team: {}", f.name()), shorten_home(&f.path)),
            None => ("New team".into(), "Not saved yet".into()),
        };
        self.heading.set_label(&esc(&title));
        self.heading.set_tooltip(&esc(&path));
        let note = match &open.file {
            Some((f, _)) if f.team.is_err() => {
                let why = f.team.as_ref().err().map_or("", String::as_str);
                format!("This file cannot be used: {why}. Correct it in a text editor.")
            }
            Some((_, Status::Overridden(by))) => {
                format!("Not used: a team with the same file name counts more ({by}).")
            }
            Some((_, Status::Untrusted)) => "Not used until you trust this project.".into(),
            _ if open.plugin().is_some() => {
                "Belongs to a plugin. Duplicate it to change it.".into()
            }
            _ => String::new(),
        };
        self.note.set_label(&esc(&note));
        self.form
            .borrow_mut()
            .set_visible(Part::Note, !note.is_empty());

        let writable = open.writable();
        self.read_only.set(!writable);
        for mut w in [
            self.name.as_base_widget(),
            self.description.as_base_widget(),
            self.budget.as_base_widget(),
            self.chat.as_base_widget(),
            self.add.as_base_widget(),
            self.save.as_base_widget(),
        ] {
            set_active(&mut w, writable);
        }
        set_active(&mut self.duplicate, !team.members.is_empty());
        set_active(
            &mut self.delete,
            open.plugin().is_none() && open.file.is_some(),
        );
        set_active(&mut self.reveal, open.path().is_some_and(Path::exists));
        let usable = open
            .file
            .as_ref()
            .is_none_or(|(f, s)| f.team.is_ok() && !matches!(s, Status::Overridden(_)));
        set_active(&mut self.choose, usable);
        self.show_tree(open, agents, None);
        self.form.borrow_mut().place();
        if let Some(mut w) = self.heading.window() {
            w.redraw();
        }
    }

    /// Draws the team and selects the agent `at` with whoever starts it, or the main chat.
    fn show_tree(&mut self, open: &Open, agents: &[AgentDef], at: Option<(Option<&str>, &str)>) {
        let dim = if self.theme.dark { "dim" } else { "faint" };
        let dim = self.theme.color(dim).bits();
        self.rows = open.team.tree();
        let lines: Vec<(String, String)> = self
            .rows
            .iter()
            .map(|r| tree_row(r, &open.team, agents, open.plugin(), &self.cfg))
            .collect();
        let size = paint::control_size(&self.theme);
        let widest = lines
            .iter()
            .map(|(name, _)| paint::label_width(name, size))
            .max()
            .unwrap_or(0);
        self.tree
            .set_column_widths(&[widest.max(paint::label_width("Main chat", size)) + 24]);
        self.tree.clear();
        self.tree.add("Main chat");
        for (name, about) in &lines {
            self.tree.add(&format!("{}\t@C{dim}@.{about}", esc(name)));
        }
        let line = at.and_then(|(parent, name)| {
            self.rows
                .iter()
                .position(|r| r.name == name && r.parent.as_deref() == parent)
        });
        self.tree.select(line.map_or(1, |l| l as i32 + 2));
        self.show_row(open, agents);
    }

    /// The agent of the selected line, `None` for the main chat.
    fn selected(&self) -> Option<Row> {
        let at = usize::try_from(self.tree.value() - 2).ok()?;
        self.rows.get(at).cloned()
    }

    fn show_row(&mut self, open: &Open, agents: &[AgentDef]) {
        let row = self.selected();
        let writable = open.writable();
        let def = row
            .as_ref()
            .and_then(|r| agents::find(agents, &r.name, open.plugin()));
        let who = row.as_ref().map_or("the main chat", |r| &r.name);
        let mut about = match (&row, def) {
            (None, _) if open.team.members.is_empty() => {
                "Add the agents that the main chat may start. Those can start agents of their own."
                    .into()
            }
            (None, _) => "The main chat leads the team.".into(),
            (Some(r), None) => format!("There is no agent called {} here.", r.name),
            (Some(r), Some(def)) => format!("{}: {}", r.name, def.description.trim()),
        };
        if writable && !(row.is_none() && open.team.members.is_empty()) {
            about.push_str(&format!("\nAdd agent: {who} may start it."));
        }
        self.about.set_label(&esc(&about));

        let count = row
            .as_ref()
            .and_then(|r| open.team.member(&r.name))
            .map_or(1, |m| m.count);
        self.count.set_value(count as f64);
        set_active(&mut self.count, writable && row.is_some());
        set_active(&mut self.edit, row.is_some());
        set_active(&mut self.remove, writable && row.is_some());

        self.add.clear();
        paint::menu_entry(&mut self.add, NEW_AGENT, true);
        for name in addable(open, row.as_ref(), agents) {
            paint::menu_entry(&mut self.add, &esc_menu(&name), false);
        }
        self.form.borrow_mut().place();
    }

    fn fill_list(&mut self, files: &[(TeamFile, Status)], open: &Open) {
        self.list.clear();
        for (f, status) in files {
            self.list.add(&file_row(f, status));
            if open.path().is_some_and(|p| p == f.path) && open.place == f.place {
                self.list.select(self.list.size());
            }
        }
        self.list.redraw();
    }

    fn say(&mut self, text: &str) {
        self.status.set_label(&esc(text));
        self.status.redraw();
    }

    fn focus_name(&mut self) {
        let _ = self.name.take_focus();
        let _ = self.name.set_mark(0);
    }
}

/// `menu_entry` takes care of slashes, not of what else a menu gives a meaning.
fn esc_menu(name: &str) -> String {
    name.replace('&', "&&").replace('@', "@@")
}

/// Names of the agents that the selected one, or the main chat, does not start yet.
fn addable(open: &Open, row: Option<&Row>, agents: &[AgentDef]) -> Vec<String> {
    let team = &open.team;
    let starts = match row {
        None => &team.main,
        Some(r) => match team.member(&r.name) {
            Some(m) => &m.starts,
            None => return Vec::new(),
        },
    };
    let started: Vec<&str> = starts
        .iter()
        .filter_map(|n| agents::find(agents, n, open.plugin()))
        .map(AgentDef::key)
        .collect();
    agents
        .iter()
        .map(AgentDef::key)
        .filter(|key| !started.contains(key))
        .map(|key| name_in(team, key, agents, open.plugin()))
        .collect()
}

/// What the team calls the agent `key`: an agent of a plugin may be in it under its short name.
fn name_in(team: &Team, key: &str, agents: &[AgentDef], plugin: Option<&str>) -> String {
    team.members
        .iter()
        .map(|m| &m.name)
        .find(|n| agents::find(agents, n, plugin).is_some_and(|a| a.key() == key))
        .map_or_else(|| key.to_string(), String::clone)
}

/// A team that starts like this one but belongs to the user.
fn copy_of(open: &Open, agents: &[AgentDef]) -> Team {
    let mut team = open.team.clone();
    if open.plugin().is_some() {
        // A plugin's team means the plugin's own agents, whatever else has the same name.
        let names: Vec<String> = team.members.iter().map(|m| m.name.clone()).collect();
        for name in names {
            if let Some(def) = agents::find(agents, &name, open.plugin()) {
                team.rename(&name, def.key());
            }
        }
    }
    team.name.push_str(" copy");
    team
}

/// Follows agents that were renamed: the file is the same, but not the name in it.
fn follow_renames(open: &mut Open, before: &[AgentDef], after: &[AgentDef]) {
    // A plugin's agents keep their names.
    if !open.writable() {
        return;
    }
    let team = &mut open.team;
    let names: Vec<String> = team.members.iter().map(|m| m.name.clone()).collect();
    for name in names {
        let Some(old) = agents::find(before, &name, None) else {
            continue;
        };
        let now = after.iter().find(|a| a.path == old.path);
        if let Some(now) = now.filter(|a| a.key() != old.key() && team.member(a.key()).is_none()) {
            team.rename(&name, now.key());
        }
    }
}

/// Writes the team. Returns where, or `None` if the user kept the file on disk.
fn store(open: &Open, cwd: &str, config_dir: &Path) -> Result<Option<PathBuf>, String> {
    if open.team.name.is_empty() {
        return Err("Give the team a name.".into());
    }
    if open.team.members.is_empty() {
        return Err("Add at least one agent to the team.".into());
    }
    open.team.check()?;
    let text = open.team.write_into(&open.saved);
    let path = match &open.file {
        Some((f, _)) => {
            let now = std::fs::read_to_string(&f.path).ok();
            if now.is_some_and(|t| t != f.text && t != text) {
                let ask = "The file was changed outside this window since you opened it. Replace \
                           it with your version?";
                if !crate::prompt::confirm(ask, "Cancel", "Replace") {
                    return Ok(None);
                }
            }
            f.path.clone()
        }
        None => teams::new_path(&open.place, cwd, config_dir, &open.team.name)?,
    };
    crate::trust::write_file(open.place == Place::Project, cwd, &path, &text)?;
    Ok(Some(path))
}

/// Opens the editor with the team called `current` selected.
pub fn dialog(cfg: &Value, cwd: &str, config_dir: &Path, current: &str) -> Outcome {
    #[derive(Clone, Copy)]
    enum Msg {
        Select,
        New,
        Duplicate,
        Delete,
        Place,
        Row,
        Add,
        Count,
        Edit,
        Remove,
        Reveal,
        Save,
        Close,
        Use,
    }
    let theme = Theme::from_config(cfg);
    let trusted = agents_ui::project_counts(cfg, cwd);
    let mut registry = PluginRegistry::discover(cwd, cfg);
    // As in the agent manager: what the user is about to save in a project without content will count.
    registry.project_trusted = trusted;
    let read = || teams::list(&registry, cwd, config_dir);
    let mut agents = agents_ui::agents_in_use(cfg, cwd, config_dir, trusted);
    let mut files = read();
    let places: Vec<Place> = [Place::User, Place::Project]
        .into_iter()
        .filter(|p| p.dir(cwd, config_dir).is_some())
        .collect();
    let new_team = |files: &[(TeamFile, Status)]| {
        let taken = |n: &str| files.iter().any(|(f, _)| f.name().eq_ignore_ascii_case(n));
        let name = std::iter::once("New team".to_string())
            .chain((2..).map(|n| format!("New team {n}")))
            .find(|n| !taken(n))
            .unwrap_or_default();
        Open::new(
            Place::User,
            Team {
                name,
                ..Default::default()
            },
        )
    };

    let row_h = paint::row_height(&theme);
    let size = paint::control_size(&theme);
    let (screen_w, screen_h) = paint::screen_size();
    let win_w = (screen_w * 7 / 8).min(theme.size * 84);
    let win_h = (screen_h * 7 / 8).min(theme.size * 56);
    let left_w = {
        let buttons: i32 = ["New", "Duplicate", "Delete"]
            .iter()
            .map(|l| paint::button_width(l, &theme, false, 62) + 8)
            .sum();
        let rows = files
            .iter()
            .map(|(f, s)| paint::label_width(&file_row(f, s), size));
        (buttons - 8).max((rows.max().unwrap_or(0) + 24).min(theme.size * 20))
    };
    let right_x = 18 + left_w + 14;
    let right_w = win_w - right_x - 18;
    let footer_y = win_h - 18 - row_h;
    let body_h = footer_y - 14 - 18;

    let mut win = paint::dialog(win_w, win_h, "Teams", &theme);
    win.make_resizable(true);
    let (tx, rx) = modal::channel::<Msg>();
    let button = |x: i32, y: i32, w: i32, label: &str, primary: bool, msg: Msg| {
        let mut b = Button::new(x, y, w, row_h, None);
        b.set_label(label);
        paint::button(&mut b, &theme, primary);
        b.emit_to(&tx, msg);
        b
    };

    let body = Group::new(18, 18, win_w - 36, body_h, None);
    let left = Group::new(18, 18, left_w, body_h, None);
    let mut list = HoldBrowser::new(18, 18, left_w, body_h - row_h - 8, None);
    paint::list_or(&mut list, &theme, "No teams yet");
    list.emit_to(&tx, Msg::Select);
    let mut x = 18;
    let mut left_button = |label: &str, tip: &str, msg: Msg| {
        let w = paint::button_width(label, &theme, false, 62);
        let mut b = button(x, 18 + body_h - row_h, w, label, false, msg);
        b.set_tooltip(tip);
        x += w + 8;
        b
    };
    left_button("New", "Create a team", Msg::New);
    let duplicate = left_button(
        "Duplicate",
        "Start a new team from this one, for example to change one from a plugin",
        Msg::Duplicate,
    );
    let delete = left_button(
        "Delete",
        "Move the team's file to the Trash. Its agents stay.",
        Msg::Delete,
    );
    left.end();
    left.resizable(&list);

    let mut scroll = Scroll::new(right_x, 18, right_w, body_h, None);
    scroll.set_type(ScrollType::Vertical);
    paint::scroll(&mut scroll, &theme, true);
    let caption_w = ["Description", "Budget ($)", "Group chat"]
        .iter()
        .map(|l| paint::label_width(l, size))
        .max()
        .unwrap_or(100)
        + 8;
    let frame = |text: &str, style: fn(&mut Frame, &Theme)| {
        let mut f = Frame::new(0, 0, 100, row_h, None);
        f.set_label(&esc(text));
        style(&mut f, &theme);
        f
    };
    let caption = |text: &str| frame(text, paint::caption);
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
    let form_button = |label: &str, tip: &str, msg: Msg| {
        let mut b = button(0, 0, 100, label, false, msg);
        b.set_tooltip(tip);
        let cell = Cell::new(
            &b,
            Width::Fixed(paint::button_width(label, &theme, false, 78)),
        );
        (b, cell)
    };
    let wide = |min: i32| Width::Fill(min);

    let mut form: Form<Part> = Form::new(&scroll, caption_w, &theme);
    form.section(false);
    let heading = frame("", paint::heading);
    form.heading(vec![Cell::new(&heading, wide(100))]);
    let note = frame("", paint::hint);
    form.hint(&note, false).key(Part::Note);
    let name = input("Shown where a chat's team is chosen");
    form.field(&caption("Name"), vec![Cell::new(&name, wide(200))]);
    let mut place = choice("The folder for the file");
    place.emit_to(&tx, Msg::Place);
    form.field(&caption("Kept in"), vec![Cell::new(&place, wide(200))]);
    let description = input("What the team is for");
    form.field(
        &caption("Description"),
        vec![Cell::new(&description, wide(200))],
    );
    form.heading(vec![Cell::new(&frame("Agents", paint::heading), wide(100))]);
    let mut tree = HoldBrowser::new(0, 0, 100, 8 * row_h, None);
    paint::list(&mut tree, &theme);
    tree.set_column_char('\t');
    tree.emit_to(&tx, Msg::Row);
    form.line(0, vec![Cell::new(&tree, wide(200))])
        .takes_rest(6 * row_h);
    let mut add_button = Button::new(0, 0, 100, row_h, "Add agent");
    paint::button(&mut add_button, &theme, false);
    let mut add = MenuButton::new(0, 0, 0, 0, None);
    // Not in the scroll, which would measure it as well.
    win.add(&add);
    add.set_frame(FrameType::NoBox);
    add.super_draw(false);
    add.clear_visible_focus();
    paint::menu(&mut add, &theme);
    add_button.set_tooltip("Let the selected agent, or the main chat, start another one");
    {
        let (mut add, tx) = (add.clone(), tx.clone());
        add_button.set_callback(move |b| {
            if add.active() {
                // FLTK opens the menu of a button right below it.
                add.resize(b.x(), b.y(), b.w(), b.h());
                // The entries have callbacks of their own, so the menu's is not called.
                if add.popup().is_some() {
                    tx.send(Msg::Add);
                }
                add.resize(0, 0, 0, 0);
            }
        });
    }
    let mut count = Spinner::new(0, 0, 100, row_h, None);
    count.set_range(1.0, teams::MAX_COUNT as f64);
    count.set_step(1.0);
    paint::spinner(&mut count, &theme);
    count.set_tooltip("How many of this agent may run at the same time");
    count.emit_to(&tx, Msg::Count);
    let (edit, edit_cell) = form_button(
        "Edit agent…",
        "Its instructions, model, tools and check. They apply wherever the agent is used.",
        Msg::Edit,
    );
    let (remove, remove_cell) = form_button(
        "Remove",
        "Take it out of the team. The agent itself stays.",
        Msg::Remove,
    );
    form.line(
        0,
        vec![
            Cell::new(
                &add_button,
                Width::Fixed(paint::button_width("Add agent", &theme, false, 78)),
            ),
            edit_cell,
            remove_cell,
            Cell::new(
                &caption("At once"),
                Width::Fixed(paint::label_width("At once", size)),
            ),
            Cell::new(&count, Width::Fixed((theme.size * 5).max(80))),
            Cell::new(&frame("", paint::hint), wide(0)),
        ],
    );
    let about = frame("", paint::hint);
    form.hint(&about, false);

    form.section(true);
    form.heading(vec![Cell::new(&frame("Rules", paint::heading), wide(100))]);
    let budget = input(
        "Stops the chat and its agents once they have cost this much. Empty: no limit of the team.\nOnly Claude and OpenRouter say what they cost.",
    );
    form.field(&caption("Budget ($)"), vec![Cell::new(&budget, wide(100))]);
    let chat = choice(
        "Agents can always message whoever started them and those started by the same one.\nA group chat adds a place for posts that several read, which costs tokens.",
    );
    form.field(&caption("Group chat"), vec![Cell::new(&chat, wide(160))]);
    form.heading(vec![Cell::new(
        &frame("Instructions", paint::heading),
        wide(100),
    )]);
    form.hint(
        &frame(
            "For the main chat and the agents that start others: how to split the work, whom to start when, what to check.",
            paint::hint,
        ),
        false,
    );
    let read_only = Rc::new(Shared::new(false));
    let mut instructions = TextBuffer::default();
    instructions.can_undo(true);
    let mut editor = TextEditor::new(0, 0, 100, 8 * row_h, None);
    editor.set_buffer(instructions.clone());
    editor.wrap_mode(WrapMode::AtBounds, 0);
    paint::text_view(&mut editor, &theme, true);
    let md = Rc::new(RefCell::new("team.md".to_string()));
    crate::inspector::highlight_view(&mut editor, md, &theme);
    guard(&mut editor, &read_only);
    form.line(0, vec![Cell::new(&editor, wide(200))])
        .takes_rest(8 * row_h);
    scroll.end();
    body.end();
    body.resizable(&scroll);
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
    foot_button("Close", false, Msg::Close);
    let choose = foot_button("Use in this chat", false, Msg::Use);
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
        cfg: cfg.clone(),
        theme: theme.clone(),
        form,
        read_only,
        list,
        heading,
        note,
        name,
        place,
        description,
        tree,
        rows: Vec::new(),
        about,
        add,
        count,
        edit,
        remove,
        budget,
        chat,
        chats: Vec::new(),
        instructions,
        status,
        duplicate,
        delete,
        reveal,
        save,
        choose,
    };
    let mut open = files
        .iter()
        .find(|(f, s)| f.slug == current && *s != Status::Untrusted)
        .or(files.iter().find(|(f, _)| f.slug == current))
        .or(files.first())
        .map_or_else(|| new_team(&files), Open::of);
    ui.show(&open, &places, &agents);
    ui.fill_list(&files, &open);

    let mut changed = false;
    let mut chosen = None;
    win.show();
    while win.shown() {
        app::wait();
        while let Some(msg) = rx.recv() {
            // Leaving a team with changes: save them, drop them, or stay.
            let leaves = matches!(
                msg,
                Msg::Select | Msg::New | Msg::Duplicate | Msg::Close | Msg::Use
            );
            let clicked = usize::try_from(ui.list.value() - 1)
                .ok()
                .and_then(|i| files.get(i))
                .map(|(f, _)| f.path.clone());
            let mut save_now = matches!(msg, Msg::Save);
            if leaves && ui.dirty(&mut open) {
                let ask = format!("Save the changes to {}?", ui.name.value().trim());
                match crate::prompt::choose(&ask, "Keep editing", "Save", "Discard") {
                    Some(1) => save_now = true,
                    Some(_) => {
                        open.team = Team::parse(&open.saved, "").unwrap_or_default();
                        ui.show(&open, &places, &agents);
                    }
                    None => {
                        ui.fill_list(&files, &open);
                        continue;
                    }
                }
            } else if matches!(msg, Msg::Use) && open.file.is_none() {
                save_now = true;
            }
            if save_now {
                if !open.writable() {
                    continue;
                }
                let stored = ui
                    .read(&mut open)
                    .and_then(|()| store(&open, cwd, config_dir));
                match stored {
                    Ok(Some(path)) => {
                        changed = true;
                        files = read();
                        if let Some(f) = files.iter().find(|(f, _)| same_file(&f.path, &path)) {
                            open = Open::of(f);
                        }
                        ui.show(&open, &places, &agents);
                        ui.fill_list(&files, &open);
                        ui.say("Saved. Chats use it for the next agents they start.");
                    }
                    Ok(None) => continue,
                    Err(e) => {
                        crate::prompt::alert(&e);
                        ui.fill_list(&files, &open);
                        continue;
                    }
                }
            }
            let row = ui.selected();
            match msg {
                Msg::Save => {}
                Msg::Select => {
                    let file = clicked.and_then(|p| files.iter().find(|(f, _)| f.path == p));
                    if let Some(f) = file {
                        open = Open::of(f);
                        ui.show(&open, &places, &agents);
                        ui.say("");
                    }
                    ui.fill_list(&files, &open);
                }
                Msg::New => {
                    open = new_team(&files);
                    ui.show(&open, &places, &agents);
                    ui.fill_list(&files, &open);
                    ui.say("It gets its file when you save it.");
                    ui.focus_name();
                }
                Msg::Duplicate => {
                    let place = match &open.place {
                        Place::Project => Place::Project,
                        _ => Place::User,
                    };
                    open = Open::new(place, copy_of(&open, &agents));
                    ui.show(&open, &places, &agents);
                    ui.fill_list(&files, &open);
                    ui.say("A copy. It gets its file when you save it.");
                    ui.focus_name();
                }
                Msg::Delete => {
                    let Some((file, _)) = open.file.clone().filter(|_| open.plugin().is_none())
                    else {
                        continue;
                    };
                    let ask = format!(
                        "Move {} to the Trash?\n\nChats that use this team will have none. Its agents stay.",
                        shorten_home(&file.path)
                    );
                    if !crate::prompt::confirm(&ask, "Cancel", "Move to Trash") {
                        continue;
                    }
                    let project = file.place == Place::Project;
                    if let Err(e) = crate::trust::trash_file(project, cwd, &file.path) {
                        crate::prompt::alert(&e);
                        continue;
                    }
                    changed = true;
                    files = read();
                    open = files.first().map_or_else(|| new_team(&files), Open::of);
                    ui.show(&open, &places, &agents);
                    ui.fill_list(&files, &open);
                    ui.say(&format!("Moved {} to the Trash.", file.name()));
                }
                Msg::Place => {
                    let at = ui.place.value().max(0) as usize;
                    if let (None, Some(p)) = (&open.file, places.get(at)) {
                        open.place = p.clone();
                    }
                }
                Msg::Row => {
                    // A click below the last line selects nothing.
                    if ui.tree.value() < 1 {
                        ui.tree.select(1);
                    }
                    ui.show_row(&open, &agents);
                }
                Msg::Add => {
                    let at = usize::try_from(ui.add.value()).ok();
                    let picked = at
                        .and_then(|i| i.checked_sub(1))
                        .and_then(|i| addable(&open, row.as_ref(), &agents).get(i).cloned());
                    let name = match (at, picked) {
                        (_, Some(name)) => name,
                        (Some(0), None) => {
                            let out = agents_ui::dialog(
                                cfg,
                                cwd,
                                config_dir,
                                trusted,
                                None,
                                Some("Add to the team"),
                            );
                            changed |= out.changed;
                            follow_renames(&mut open, &agents, &out.agents);
                            agents = out.agents;
                            match out.chosen {
                                Some(key) => name_in(&open.team, &key, &agents, open.plugin()),
                                None => {
                                    ui.show_tree(&open, &agents, None);
                                    continue;
                                }
                            }
                        }
                        _ => continue,
                    };
                    let parent = row.as_ref().map(|r| r.name.clone());
                    if let Err(e) = open.team.add(parent.as_deref(), &name) {
                        crate::prompt::alert(&e);
                    }
                    ui.show_tree(&open, &agents, Some((parent.as_deref(), &name)));
                }
                Msg::Count => {
                    let Some(row) = row else { continue };
                    let n = (ui.count.value() as usize).clamp(1, teams::MAX_COUNT);
                    if let Some(m) = open.team.members.iter_mut().find(|m| m.name == row.name) {
                        m.count = n;
                    }
                    let at = (row.parent.as_deref(), row.name.as_str());
                    ui.show_tree(&open, &agents, Some(at));
                }
                Msg::Edit => {
                    let Some(row) = row else { continue };
                    let known = agents::find(&agents, &row.name, open.plugin());
                    let key = known.map(|a| a.key().to_string());
                    let out =
                        agents_ui::dialog(cfg, cwd, config_dir, trusted, key.as_deref(), None);
                    changed |= out.changed;
                    follow_renames(&mut open, &agents, &out.agents);
                    agents = out.agents;
                    ui.show_tree(
                        &open,
                        &agents,
                        Some((row.parent.as_deref(), row.name.as_str())),
                    );
                }
                Msg::Remove => {
                    let Some(row) = row else { continue };
                    open.team.remove(row.parent.as_deref(), &row.name);
                    ui.show_tree(&open, &agents, None);
                }
                Msg::Reveal => {
                    if let Some(p) = open.path() {
                        if let Err(e) = crate::sys::reveal(p) {
                            crate::prompt::alert(&e);
                        }
                    }
                }
                Msg::Close => win.hide(),
                Msg::Use => {
                    if let Some((f, _)) = &open.file {
                        chosen = Some(f.slug.clone());
                        win.hide();
                    }
                }
            }
        }
    }
    editor.set_buffer(None);
    app::delete_widget(win);
    Outcome { changed, chosen }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent(key: &str, path: &str) -> AgentDef {
        let name = key.split_once(':').map_or(key, |(_, n)| n);
        AgentDef {
            name: name.into(),
            qualified_name: key.into(),
            path: path.into(),
            source: "user".into(),
            ..Default::default()
        }
    }

    fn open(list: &str, place: Place) -> Open {
        let text = format!("---\nagents:\n{list}---\n");
        let team = Team::parse(&text, "t").unwrap();
        Open::new(place, team)
    }

    #[test]
    fn rows_show_what_an_agent_runs_on_and_what_is_missing() {
        let mut coder = agent("coder", "a.md");
        coder.connection = "codex".into();
        coder.isolation = "worktree".into();
        let o = open("  - lead -> coder\n  - coder x3\n", Place::User);
        let rows: Vec<(String, String)> = o
            .team
            .tree()
            .iter()
            .map(|r| tree_row(r, &o.team, std::slice::from_ref(&coder), None, &json!({})))
            .collect();
        assert_eq!(rows[0].0, "└ lead");
        assert!(rows[0].1.starts_with("Not found"));
        assert_eq!(rows[1].0, "      └ coder ×3");
        assert_eq!(rows[1].1, "Codex · any model · worktree");
    }

    #[test]
    fn a_copy_of_a_plugins_team_keeps_the_plugins_agents() {
        let all = [agent("kit:coder", "k.md"), agent("coder", "a.md")];
        let o = open("  - coder -> helper\n", Place::Plugin("kit".into()));
        assert_eq!(addable(&o, None, &all), ["coder"]);
        let copy = copy_of(&o, &all);
        assert_eq!(copy.main, ["kit:coder"]);
        assert!(copy.member("helper").is_some());
    }

    #[test]
    fn a_renamed_agent_stays_in_the_team() {
        let mut o = open("  - lead -> coder\n", Place::User);
        let before = [agent("lead", "l.md"), agent("coder", "c.md")];
        let after = [agent("lead", "l.md"), agent("builder", "c.md")];
        follow_renames(&mut o, &before, &after);
        assert_eq!(o.team.member("lead").unwrap().starts, ["builder"]);
        assert!(o.team.member("coder").is_none());
    }
}
