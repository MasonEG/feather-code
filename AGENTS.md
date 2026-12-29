# feather-code: notes for coding agents

This file is the authoritative engineering reference for coding agents working in this repository. `README.md` is the user guide. The retired Tauri front end is described in `docs/design/history/tauri-handoff.md`; ignore it for current work.

## What it is

feather-code is a dense, low-memory native desktop front end (FLTK-rs) for coding-agent CLIs — Claude Code, OpenAI Codex, Antigravity (`agy`) and ACP agents — as well as multiple named OpenAI-compatible HTTP API endpoints. Tight rows, keyboard-first navigation, themes in feather-fm's `.theme` format.

## Crates

| Crate | Path | Notes |
|---|---|---|
| `feather-code` (desktop app) | `/` | GPL-3.0-only. Single crate, no Cargo workspace. |
| `mcp-share` | `mcp/mcp-share/` | MIT. Standalone crate with its own empty `[workspace]`. Shares one MCP server across sessions. |
| `pdf-mcp` | `mcp/pdf-mcp/` | MIT. Standalone crate with its own empty `[workspace]`. Optional folder plugin. Build it separately. |

## Module map

- `src/` (flat files): core UI (`ui.rs`, `navigation.rs`, `paint.rs` (the shared widget kit), `palette.rs`, `model_picker.rs`, `model_menu.rs` (model and effort, from the message box), `emoji.rs`, `theme.rs`, `transcript.rs` (a chat's messages), `doc.rs` (a message as text, styles and parts), `chat_layout.rs` (places the parts; no display needed), `chat_view.rs` (the chat widget: drawing, selection, scrolling), `icons.rs` (SVG line icons), `file_icons.rs`, `markdown.rs` (Markdown for plain text views such as the subagent feed), `highlight.rs`, `thumbs.rs`, `preview.rs`, `empty_state.rs` (what a view shows while it has no contents), `welcome.rs` (the steps shown in an empty chat), `suggest.rs` (the list that completes `/commands` and `@files` in the message box; `desktop/suggest.rs` keeps it in step), `message_box.rs` (the field a message is typed in), `links.rs` (finds the commands and paths in a message)), dialogs (`form_layout.rs` (places the rows of a long, resizable form), `file_dialog.rs` (the desktop's file dialog), `connections.rs`, `plugins_ui.rs`, `teams_ui.rs` (the team editor), `agents_ui.rs` (the agent manager), `interview_ui.rs`, `prompt.rs`, `modal.rs`), and shared services (`git_ops.rs`, `git_push.rs`, `history.rs`, `checkpoint.rs`, `trust.rs`, `hooks.rs`, `mcp.rs` (configuration), `mcp_client.rs` (API stdio tools), `agents.rs`, `agent_files.rs` (agent definitions as files to edit), `plugin_bridge.rs`, `orch_mcp.rs`, `store.rs`, `sys.rs`, `worktrees.rs`).
- `src/backends/`: one driver per agent (`claude`, `codex`, `acp`, and `api.rs` for OpenAI-compatible HTTPS/SSE endpoints via `curl`, with `api_compact.rs` for the context window, token counts and the parts of compaction) plus shared process/event types (`mod.rs`).
- `src/inspector/`: the right-hand inspector (`Status` with a `Session` card that is the same for every agent and a card for what depends on the connection, figures drawn by `gauges.rs`, and system prompt/context dialogs, `Subagents` (`subagents_tab.rs`), `Changes` with git status/diffs/staging/commit/push/revert).
- `src/orchestrator/`: multi-agent orchestration (spawning, waiting, permissions, worktrees, Unix-socket RPC server). `messaging.rs` routes messages between agents (parent, siblings, own subagents). `finishing.rs` runs the end of a turn: unread messages, the agent's check command and follow-up turns. `run_log.rs` writes the per-session run records. `activity.rs` tells agents what their workers are doing and which approvals they wait for. `chat.rs` holds the group chats.
- `src/teams.rs`: teams as Markdown files (reading, writing, finding them) and `Team::plan`, which joins one with the agent definitions into the `TeamPlan` (`src/team_plan.rs`) that a session runs with. `TeamPlan::spawnable` decides whom an agent may start. What an agent is and runs on belongs in its definition (`src/agents.rs`), not in the team.
- `src/agent_catalog.rs`: which connections, models and efforts an agent of a team may run on (`AgentSource`), and picking one for a spawn.
- `src/permission_modes.rs`: translating permission modes between backends and capping them.
- `src/tool_policy.rs`: per-worker tool allow and block lists, and their translation between backend tool names. Used by the orchestrator and the backends.
- `src/desktop/`: window state and action dispatch (`commands.rs` handles `Action`), tabs, sending, menus, sidebar, palette, inspector sync/actions, rewind and saved chats. `src/main.rs` only starts the app (and routes `--orch-mcp` / `--orch-ctl`).
- `src/session/`: one chat tab's agent: starting, sending and queueing, live system prompts, events, usage and budget caps, checkpoints and local archive.
- `src/plugins/`: plugin discovery, manifests, components, installs and imports. `src/trust.rs` decides what a project may load.
- `mcp/`: the sharing helper and optional PDF plugin and `mcp/README.md` (architecture and limits of sharing).
- `assets/`: app icon and generated theme catalogues (`themes*.js`).
- `tools/`: theme generators (`gen-themes.py`, `gen-gpui-themes.py`).
- `packaging/`: desktop entry, and the scripts that make release packages (`linux/`, `macos/`, `windows/`).
- `src/platform/`: everything that differs between Linux, macOS and Windows. `portal.rs` is a small D-Bus client for the Linux file dialog.
- `docs/design/`: specs and plans. `docs/design/history/` holds retired material.
- `.feather-code/plugins/teamwork/`: a bundled project plugin (compiled in).

## Build and test

```bash
cargo build --release --locked
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check

cargo test --release --manifest-path mcp/mcp-share/Cargo.toml   # needs python3
cargo test --manifest-path mcp/pdf-mcp/Cargo.toml               # needs curl (loopback only)
```

- FLTK is built from source with CMake 3.28 or newer (`fltk-sys` checks `cfltk/CMakeLists.txt`). If CMake is missing, use `--features fltk/fltk-bundled` or the container route in `README.md`.
- Native Wayland (required for COLRv1 color emoji rendering on modern distros like Fedora) requires `wayland-protocols-devel` (Fedora) or `wayland-protocols` (Debian/Ubuntu) at `fltk-sys` build time; otherwise CMake silently falls back to X11. After installing it, rebuild with `cargo clean -p fltk-sys && cargo build --release --locked`.
- `mcp/mcp-share` and `mcp/pdf-mcp` are separate crates with their own `Cargo.lock`. Run clippy and fmt with `--manifest-path` too. Do not add a root Cargo workspace.
- CI (`.github/workflows/ci.yml`) runs the same checks on each crate, and type-checks the app for macOS and Windows. To do that locally: `rustup target add x86_64-pc-windows-msvc aarch64-apple-darwin`, then `DOCS_RS=1 cargo check --locked --target <target>` (`DOCS_RS` skips building FLTK).

## Releasing

1. Set the version in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and rename `## [Unreleased]` in `CHANGELOG.md` to `## [X.Y.Z] - YYYY-MM-DD` (its text becomes the release notes; a missing section fails the release).
2. Commit, then `git tag vX.Y.Z && git push origin main vX.Y.Z`. The tag must match `Cargo.toml`.

`.github/workflows/release.yml` builds the deb, rpm, AppImage, Flatpak, two dmg files, and the Windows zip and installer, and publishes them only if every one succeeds. A version with a suffix (`0.2.0-rc1`) becomes a prerelease. Started by hand (**Actions → Release → Run workflow**) it builds everything as artifacts and publishes nothing. Linux packages are built on Ubuntu 22.04 for its old glibc; downloaded packaging tools are pinned by checksum in `packaging/linux/build.sh`. Both macOS builds run on an Intel machine, so the arm64 one is never started. If a job fails because no machine was free, `gh run rerun --failed RUN_ID` tries again and then publishes.

## Rules that the code and tests enforce

- Dialogs use `crate::modal::channel` (or local `Rc<RefCell<...>>` with `app::wait()`), never `fltk::app::channel`. A test in `src/modal.rs` fails on `app::channel` outside `Action`, because the global queue drops agent events while a dialog is open.
- Style every widget with the kit in `src/paint.rs` (`button`, `input`, `choice`, `list`, `scroll`, `text_view`, `dialog`, ...) and size it from the theme's font (`row_height`, `button_width`). Limit it with `paint::screen_size`, not `app::screen_size`, which is wrong on some Wayland desktops. A list that can be empty says why with `paint::list_or`, a whole view with `empty_state`. Choose files with `crate::file_dialog`. Ask and alert with `crate::prompt`; a test in `src/modal.rs` rejects FLTK's own alerts. A theme supplies colours only: never branch on its name or give it its own shapes.
- FLTK-rs runs a widget's own handling before a `handle` closure, also when the closure returns true. A field whose closure takes keys needs `super_handle_first(false)`, or it types them as well.
- Views that show styled text take their table from `transcript::style_table_on`, since `src/highlight.rs` and `src/markdown.rs` share one set of style characters. Styles have one byte per byte of text.
- Write files through `sys::write_atomic`. Write private data (for example per-session MCP configs in `src/mcp.rs`, `secrets.json`, and temporary `curl -K` config files in `src/backends/api.rs`) through `sys::write_atomic_private`, which creates the file `0600` from the first byte. Never pass secrets on command lines or store API keys in `config.json`.
- Outside `src/platform/`, use no `std::os::unix`, `extern "C"` process calls or `Path::canonicalize` in shipped code: use `crate::platform` (`command`, `shell`, `RealPath`, `signal_group`, ...). Never open a file with the system handler on macOS or Windows, since that can run it; use `sys::reveal`.
- Run git only through `git_ops::git_cmd`. Pass paths literally, never as patterns.
- Tests never touch the real home. `config_dir()` in `src/main.rs` points at a temp folder under `cfg(test)`, and `sys::trash` moves into a temp folder in test builds. Use `crate::util::temp_dir(...)` for any new test state.
- Project content (`.feather-code/plugins`, `.feather-code/teams`, `.feather-code/rules`, project agents, `.claude/agents`) reaches a session only through the trust gate in `src/trust.rs`, with `trust::is_inside` symlink containment. Do not read or load it around that gate.
- Subagent worktrees are removed automatically only when git proves them clean; otherwise they are kept and listed under **Kept worktrees…**.
- Rewind never loses files: the current state is saved first and can be undone with **Undo last rewind (files)**.
- A backend's `send` is never called from its event callback. Follow-up turns (from messages or checks) start on their own thread, as `finishing.rs` does.

## Conventions

- Memory is the product: no new dependencies or long-lived timers/threads without a clear reason.
- MSRV is Rust 1.91 (`rust-version` in `Cargo.toml`): `File::try_lock` needs 1.89, `str::floor_char_boundary` 1.91.
- User-facing docs go in `README.md`; release notes go in `CHANGELOG.md`; design history goes in `docs/design/` (Tauri-era files are marked historical).
- Never put personal paths (home folders, usernames) in code, tests, docs or commit messages.

## Known gaps

- The macOS and Windows builds are only started by CI, never used by hand. `strays.rs`, memory figures and clipboard images need Linux.
- `mcp-share` has not been tested end to end inside a real `claude` session (see `mcp/README.md`). Sharing one server makes its state (Blender scene, ComfyUI workflow, log level) global to all sessions.
- `pdf-mcp` does not port the Node HTTP transport, and its form probe is a re-implementation, not `pdf.js`.
- Codex's context use is read from its session file and has not been checked against a real Codex. An ACP agent's Compact command is known only once the agent runs; until then the button continues in a new chat.
- Live UI behaviour is only partly exercised by automated tests (see the Status section of `README.md`). Run the app by hand before a release.
- `src/backends/api.rs`, `src/orch_mcp.rs`, `src/history.rs` and `src/checkpoint.rs` are large modules (>1,700 lines) and good candidates for future splitting.
