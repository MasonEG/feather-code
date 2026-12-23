> **Historical.** This is the handoff for the retired Tauri app (`app/`). It is kept for reference and no longer describes the code. For the current project, see `AGENTS.md` and `README.md` at the repository root.

# Handoff: feather-code feature work

This file lets another coding agent continue the work. Read it first, then `README.md`.

## The project

feather-code is a dense, low-memory desktop front end for coding-agent CLIs: Claude Code (`claude -p` stream-json),
OpenAI Codex (`codex exec --json`) and ACP agents such as OpenClaw. It wraps the real CLI rather than
re-implementing it. Its style is tight rows, no icons, keyboard first, and themes in feather-fm's `.theme` format.

There are two front ends. Both use the same Rust agent back ends.

| Front end | Where | Notes |
|---|---|---|
| Tauri 2 (WebKitGTK) | `app/src-tauri/` (Rust) + `app/ui/` (plain JS, no framework) | The original app. All the work below was built here. |
| Native FLTK-rs | `app/native/` | A newer low-memory front end, ~9 MiB PSS against ~127 MiB for Tauri. It reuses `app/src-tauri/src/backends/*` through `#[path]` modules. It already has its own chat menus, drag and drop, split view, Markdown and image previews. |

### Build and check

```bash
. tools/devenv.sh            # points pkg-config at a GTK/WebKit sysroot if the -dev packages are missing
cargo check --manifest-path app/src-tauri/Cargo.toml
cargo check --manifest-path app/native/Cargo.toml
node --input-type=module --check < app/ui/app.js
```

As of this handoff, all three pass. The native crate shows 9 dead-code warnings from shared modules it does not
use; those are expected.

## What the user asked for

1. Standard right-click menus and drag for the sidebar chats, the sidebar folder groups ("organizers") and the tabs.
2. Dragging images and files in, image thumbnails, and clicking a thumbnail to open it in an image viewer.
3. Multi-agent support, if it was not already there.
4. Any other features relevant to the above.

## What is done (Tauri front end)

The work was planned by four design agents and one critic, then built in phases. The full plan and specs are in
`docs/design/`:

- `plan.md`: the merged, conflict-free plan. **Authoritative** where it differs from the specs.
- `spec-menus-drag.md`, `spec-attachments.md`, `spec-multiagent.md`, `spec-gaps.md`: detailed per-area specs.
- `phase-reports.md`: what each implementation phase built, what it skipped and why, exact command and event names.

**Phase 0, foundation.**
- Shared helpers: `copy`, `toast`, `askText`, `confirmBox`.
- One context-menu component, `ctxMenu(items, at, {onClose})`. The menubar menus use it too.
- `placeTab`, plus a `setState` rewrite with unread dots.
- Rust: `stat_paths`, `find_transcript` and `attention`. The `open_external` fix and process helpers are in `sys.rs`.

**Phase 1a, menus and drag.**
- Tab menu: rename, duplicate, fork, split/move, restart, copy id/path, reveal, close others/to the right.
- Sidebar session menus: open, open in other pane, fork, rename, pin, copy, reveal transcript, move to Trash.
- Folder heading menus.
- Pointer-event drag, not HTML5 drag-and-drop (see the design decisions below). You can reorder tabs, move a tab to
  the other pane, drop a tab on a pane to split, drag a sidebar session onto a pane, and reorder folders and pins.
- Shift+F10 or the Menu key opens a menu from the keyboard.

**Phase 1b, Rust back end.**
- `send_message` now takes attachments. Claude gets base64 image blocks, Codex gets `--image` and ACP gets
  image/resource_link blocks.
- Images from transcripts are cached in `~/.cache/feather-code/img`.
- Subagent and background-task events.
- New commands: `read_image`, `save_image`, `pick_files`, `task_action`, `list_agents`, `load_subagents`,
  `reveal_path` and `trash_session`.
- `agents.rs` scans the agent definitions.

**Phase 2, attachments.**
- Native file drop through `onDragDropEvent`, clipboard image paste, and Attach (Ctrl+Shift+A).
- Chips with thumbnails above the message box.
- Thumbnails in sent messages, in replayed history and in tool results.
- An image viewer with fit, wheel zoom, pan, 100%, prev/next, Esc and "open in system viewer".

**Phase 3, multi-agent.**
- Subagent (Task/Agent) calls appear as collapsible nested lanes.
- Background tasks show as sidebar sub-items with a stop action.
- The status bar shows an all-tabs overview.
- Ctrl+J jumps to the tab that needs you.
- Urgent notifications for background permission prompts.
- An agent picker for new Claude tabs.

**Phase 4-5, extras.**
- A message queue while the agent is running, and prompt history.
- Reopen closed tab (Ctrl+Shift+T) and session restore.
- Copy buttons on code and messages.
- Tab strip overflow.
- Find in session (Ctrl+Shift+F, F3).
- Markdown export.
- README updated.

**Later work by the user (already committed):** the native FLTK front end (`0225ee3`, `aad3810`, `6983943`) and a
reasoning-effort picker for Claude, Codex and ACP in both front ends (in this commit).

## Not done: start here

1. **The final review stopped partway.** The workflow ran out before the UI-logic and integration reviewers
   finished. The fixer never ran. Re-run a review of `app/ui/app.js` with these two focuses:
   - **UI logic:** state desync between `tabs` / `panes` / `bySid`; drag cancel and re-render during a drag;
     queue flush; overlay focus; COMMANDS and MENUS title mismatches.
   - **Integration:** every `invoke('x', {…})` must exist in `generate_handler!` in `main.rs`, and its args must
     match after Tauri's camelCase conversion. Every event kind the back end emits must have a handler.
2. **Fix these Rust findings.** The review found them but no one has checked them yet; details are at the end of
   `docs/design/phase-reports.md`.
   - Medium: ACP and Codex send any `image/*` inline, including SVG and BMP. Use the png/jpeg/gif/webp allow-list
     that `claude.rs::content_blocks` uses.
   - Medium: `read_image`, `load_subagents`, `send_message`, `trash_session`, `load_history` and `save_image` are
     synchronous Tauri commands, so they block the GTK main thread. Make them `async` and use `spawn_blocking`.
   - Low: when a queued ACP prompt fails at session-ready, the code emits an error but never `idle`, so the tab
     spins forever.
   - Low: the `write_atomic` temp name (`path.<pid>.tmp`) collides between threads. Add a counter.
   - Low: the image-cache prune goes by mtime, but cache hits never touch the file, so images still in use can be
     pruned.
3. **Test in the real app.** Phases were only checked with `cargo check`, `node --check`, a browser run against a
   stubbed `__TAURI__` and two Claude CLI probes. Run `cargo run --manifest-path app/src-tauri/Cargo.toml` and try
   each of these by hand:
   - drag a file in from the file manager;
   - paste a screenshot;
   - run a Task subagent;
   - drag tabs between panes;
   - move a session to Trash.
4. **Codex `--image` is unverified.** Codex was not installed when this was built.
5. **Optional: bring the features to the native FLTK app.** Check which features it lacks compared with Tauri;
   `README.md` lists both feature sets.

## Design decisions to keep

- **Internal drags use pointer events, never HTML5 drag-and-drop.** On WebKitGTK, wry's native file-drop handler
  swallows HTML5 drags with uri-list data. OS file drops come only through `getCurrentWebview().onDragDropEvent`.
  `dragDropEnabled` stays true.
- **Drop coordinates on Linux are already logical pixels.** Do not divide them by `devicePixelRatio`.
- **Drop marks and drag ghosts live outside the re-rendered containers.** `renderTabs()` and `renderSide()` rebuild
  their DOM on every state event, so `#dropmark` and the ghost sit outside them, and drags store ids, never
  elements.
- **No base64 over IPC for display.** Images are delivered as binary `Response` and shown through `blob:` URLs.
  Thumbnails are lazy canvas JPEGs of at most 160 px, and their URLs are revoked when the tab closes.
- **At most 2 panes.** All placement goes through `placeTab`.
- **Trash uses `gio trash` only, and never deletes outright.** Paths are validated in Rust to stay inside
  `~/.claude/projects`.
- **Low memory is the point of the app.** Avoid new dependencies and timers that run forever.
