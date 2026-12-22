# Handoff: feather-code

Read this first, then `README.md` (user-facing) and `CLAUDE.md` (rules for coding agents). The retired Tauri
front end is described in `docs/design/history/tauri-handoff.md`; ignore it for current work.

## What it is

feather-code is a dense, low-memory native desktop front end (FLTK-rs) for coding-agent CLIs: Claude Code,
OpenAI Codex, Antigravity (`agy`), Gemini CLI and ACP agents. It wraps the real CLIs rather than re-implementing
them. Tight rows, keyboard first, themes in feather-fm's `.theme` format.

## Crates

| Crate | Path | Notes |
|---|---|---|
| `feather-code` (desktop app) | `/` | GPL-3.0-only. Single crate, no Cargo workspace. |
| `mcp-share` | `mcp/mcp-share/` | MIT. Standalone crate with its own empty `[workspace]`. Shares one MCP server across sessions. |
| `pdf-mcp` | `mcp/pdf-mcp/` | MIT. Standalone crate with its own empty `[workspace]`. Native Rust port of the Node PDF MCP server. |

## Module map

- `src/` (flat files): widgets and dialogs, git, history, trust, hooks, storage and other shared code.
- `src/backends/`: one driver per agent CLI (`claude`, `codex`, `gemini`, `acp`) and shared process code (`mod.rs`).
- `src/inspector/`: the right-hand inspector (git status, diffs and revert, subagents, drafts).
- `src/orchestrator/`: multi-agent orchestration (spawning, waiting, permissions, worktrees, MCP server).
- `src/desktop/`: the window's state and what each action does (`commands.rs` handles `Action`), tabs, sending,
  menus, palette, rewind and saved chats. `src/main.rs` only starts the app.
- `src/session/`: one chat tab's agent: starting, sending and queueing, events, usage and caps, archive.
- `src/plugins/`: plugin discovery, manifests, components, installs and imports. `src/trust.rs` decides what a
  project may load.
- `mcp/`: the two companion crates and `mcp/README.md` (architecture and limits of sharing).
- `assets/`: app icon and generated theme catalogues (`themes*.js`).
- `tools/`: theme generators (`gen-themes.py`, `gen-gpui-themes.py`).
- `packaging/`: desktop entry for installation (see README).
- `docs/design/`: specs and plans. `docs/design/history/` holds retired material.
- `.feather-code/plugins/teamwork/`: a bundled project plugin (compiled in).

## Build and test

```bash
cargo build --release --locked                                # app
cargo test --locked                                           # app tests
cargo clippy --all-targets --locked -- -D warnings
cargo fmt --check

cargo test --release --manifest-path mcp/mcp-share/Cargo.toml  # needs python3
cargo test --manifest-path mcp/pdf-mcp/Cargo.toml              # needs curl (loopback only)
```

- The app needs CMake >= 3.28 to build FLTK from source (`fltk-sys` checks `cfltk/CMakeLists.txt`). Without
  it, use `--features fltk/fltk-bundled` or the container route in the README.
- CI (`.github/workflows/ci.yml`) runs the same commands on each crate.

## Design rules

- Low memory is the point. Avoid new dependencies, and timers or threads that run forever.
- Dialogs use `crate::modal::channel`, never `app::channel` (a test enforces this).
- Project content (plugins, schemas, project agents) runs only after the user trusts its exact content hash
  (`src/trust.rs`).
- Files are written with `sys::write_atomic`; secrets with `write_atomic_private`.
- Git runs through `git_ops::git_cmd`, and file paths are passed literally.
- Subagent worktrees are removed only when git proves them clean; otherwise they are kept and listed.
- Rewind never loses files: the current state is saved first and can be undone with "Undo last rewind".
- Tests use temporary folders for config, data and the Trash; they never touch the real home.

## Known gaps

- `mcp-share` has not been tested end to end inside a real `claude` session (see `mcp/README.md`). Sharing one
  server makes its state (Blender scene, ComfyUI workflow, log level) global to all sessions.
- `pdf-mcp` does not port the Node HTTP transport, and its form probe is a re-implementation, not pdf.js.
- Codex's context use is read from its session file and has not been checked against a real Codex. An ACP agent's
  Compact command is known only once the agent runs; until then the button continues in a new chat.
- The app's live behaviour is only partly exercised (see the Status section of `README.md`). Run it by hand
  before a release.
- `src/orchestrator_ui.rs`, `src/orch_mcp.rs`, `src/history.rs` and `src/checkpoint.rs` are still over 1,700 lines.
