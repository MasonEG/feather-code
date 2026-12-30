//! The menu of the button at the left end of the toolbar.
//!
//! It holds what belongs to the chat as a whole, the window and the app. What the message box, the tabs and the
//! sidebar already offer is not repeated here; the command palette lists everything.
use crate::{ui, Action, Desktop};
use fltk::{
    app,
    enums::Shortcut,
    menu::{MenuButton, MenuFlag},
    prelude::*,
};

/// What the names of the entries depend on, and which of them can be used.
#[derive(Clone, Copy, Default)]
struct State {
    can_reopen: bool,
    can_compact: bool,
    live: bool,
    sidebar: bool,
    inspector: bool,
    split: bool,
    dark: bool,
}

struct Entry {
    /// The submenu and the name, as FLTK takes them: "View/Zoom in".
    path: &'static str,
    action: Action,
    enabled: bool,
}

const VIEW: &str = "View";
/// The entries with a line below them.
const LAST_OF_GROUP: [&str; 8] = [
    "Reopen closed tab",
    "This chat/Save transcript",
    "This chat/Restart agent",
    "View/Compare in parallel…",
    "View/Choose theme…",
    VIEW,
    "MCP servers…",
    "Settings…",
];

fn entries(s: State) -> Vec<Entry> {
    let pick = |on: bool, yes, no| if on { yes } else { no };
    let entry = |path, action| Entry {
        path,
        action,
        enabled: true,
    };
    let only_if = |enabled, path, action| Entry {
        path,
        action,
        enabled,
    };
    vec![
        entry("New tab", Action::New),
        only_if(s.can_reopen, "Reopen closed tab", Action::Reopen),
        entry("This chat/Rename…", Action::Rename),
        entry("This chat/Find…", Action::Find),
        entry("This chat/Copy transcript", Action::Copy),
        entry("This chat/Save transcript", Action::Save),
        only_if(s.can_compact, "This chat/Compact context", Action::Compact),
        entry(
            "This chat/Continue in a new chat",
            Action::ContinueInNewChat,
        ),
        only_if(s.live, "This chat/Restart agent", Action::Restart),
        entry("This chat/Context viewer…", Action::OpenSystemPrompt),
        entry("This chat/Budget…", Action::OpenBudget),
        entry(
            pick(s.sidebar, "View/Hide sidebar", "View/Show sidebar"),
            Action::Sidebar,
        ),
        entry(
            pick(s.inspector, "View/Hide inspector", "View/Show inspector"),
            Action::ToggleInspector,
        ),
        entry(
            pick(s.split, "View/Unsplit", "View/Split view"),
            Action::Split,
        ),
        entry("View/Compare in parallel…", Action::Compare),
        entry(
            pick(s.dark, "View/Use light mode", "View/Use dark mode"),
            Action::ToggleTheme,
        ),
        entry("View/Choose theme…", Action::PickTheme),
        entry("View/Zoom in", Action::ZoomIn),
        entry("View/Zoom out", Action::ZoomOut),
        entry("View/Reset zoom", Action::ZoomReset),
        entry("Connections…", Action::Connections),
        entry("Agents…", Action::Agents),
        entry("Teams…", Action::OpenTeams),
        entry("Plugins…", Action::Plugins),
        entry("MCP servers…", Action::McpSettings),
        entry("All commands…", Action::Palette),
        entry("Settings…", Action::Settings),
        entry("Quit", Action::Quit),
    ]
}

impl Desktop {
    pub(super) fn main_menu(&mut self) {
        let s = &self.tabs[self.active].session;
        let state = State {
            can_reopen: !self.closed.is_empty(),
            can_compact: s.compact_command().is_some(),
            live: s.live.is_some(),
            sidebar: self.ui.filter.visible(),
            inspector: self.ui.inspector.root.visible(),
            split: self.peer.is_some(),
            dark: self.theme.dark,
        };
        // FLTK opens the menu of a button that has a frame and lies in a window right below that button.
        let b = &self.ui.menu_btn;
        self.ui.window.begin();
        let mut menu = MenuButton::new(b.x(), b.y(), b.w(), b.h(), None);
        self.ui.window.end();
        menu.super_draw(false);
        crate::paint::menu(&mut menu, &self.theme);
        for e in entries(state) {
            // FLTK makes submenus as needed, but one with a line has to be made first.
            if e.path.starts_with("View/") && menu.find_index(VIEW) < 0 {
                let flag = MenuFlag::Submenu | MenuFlag::MenuDivider;
                menu.add(VIEW, Shortcut::None, flag, |_| {});
            }
            let mut flag = MenuFlag::Normal;
            if !e.enabled {
                flag |= MenuFlag::Inactive;
            }
            if LAST_OF_GROUP.contains(&e.path) {
                flag |= MenuFlag::MenuDivider;
            }
            let key = ui::shortcut_of(&e.action).unwrap_or(Shortcut::None);
            menu.add_emit(e.path, key, flag, self.tx, e.action);
        }
        menu.popup();
        app::delete_widget(menu);
        self.ui.menu_btn.redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_names_match_the_entries() {
        for on in [false, true] {
            let all = entries(State {
                can_reopen: on,
                can_compact: on,
                live: on,
                sidebar: on,
                inspector: on,
                split: on,
                dark: on,
            });
            let mut paths: Vec<_> = all.iter().map(|e| e.path).collect();
            for line in LAST_OF_GROUP {
                assert!(line == VIEW || paths.contains(&line), "{line}");
            }
            for path in &paths {
                if let Some((menu, name)) = path.split_once('/') {
                    assert!(["This chat", VIEW].contains(&menu), "{path}");
                    assert!(!name.contains('/'), "{path}");
                }
            }
            let count = paths.len();
            paths.sort_unstable();
            paths.dedup();
            assert_eq!(paths.len(), count);
            assert_eq!(all.iter().any(|e| !e.enabled), !on);
        }
    }
}
