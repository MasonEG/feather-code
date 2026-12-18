# feather-code

A dense, low-memory desktop front end for coding-agent CLIs: **Claude Code**, **OpenAI Codex**, and **OpenClaw**
(or any other agent that speaks the Agent Client Protocol). Same ideas as [feather-fm](https://github.com/MasonEG/feather-fm):
tight rows, no icons, keyboard first, and its 19 themes in the same `.theme` format.

It is a wrapper, not a re-implementation: every feature of the CLI underneath (tools, skills, hooks, MCP, CLAUDE.md,
compaction, your subscription sign-in) keeps working, because the real CLI does the work.

## What's in it

- **Tabs and split view.** Each tab is one agent session. A tab starts no process until you send its first message,
  so open tabs cost nothing.
- **Saved sessions.** The sidebar lists Claude Code's own transcripts (`~/.claude/projects`), grouped by folder and
  filtered as you type. Opening one replays it, and your next message resumes it with `--resume`.
- **Permission prompts inline.** Allow, Always allow or Deny each tool call, or press `y` / `a` / `n`.
- **Streaming Markdown**, plans, cost, context size and rate-limit use. Each turn's thinking and tool calls fold into
  one "work" line that says what is running, or what ran (`Read ×3  Bash  1 failed`); click it for the steps and
  their output.
- **Its own title bar** by default, drag to move, double-click to maximize; Settings → Title bar puts the system's back.
- **Command palette** (`Ctrl+K`), which also lists the session's slash commands.
- **Memory in the status bar**: the app, the agents, and shared MCP servers, as proportional memory (PSS).
- **Shared MCP servers** (Claude Code): see [`mcp/`](mcp/README.md).

| Back end | How it is driven | Permission prompts |
|---|---|---|
| Claude Code | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` | yes |
| Codex | `codex exec --json`, one process per turn, `codex exec … resume <thread>` after the first | no: Codex `exec` never asks; choose its sandbox instead |
| OpenClaw / ACP | `openclaw acp` (JSON-RPC Agent Client Protocol over stdio), or any ACP agent command | yes |

## Shortcuts

| Key | Does |
|---|---|
| `Enter` / `Shift+Enter` | send / new line |
| `Esc` | interrupt the agent |
| `y` `a` `n` | answer a permission prompt (message box empty) |
| `Ctrl+K` or `Ctrl+Shift+P` | command palette; `/` in an empty message box lists slash commands |
| `Ctrl+T` / `Ctrl+W` | new / close tab |
| `Ctrl+Tab`, `Ctrl+1`…`9` | switch tabs |
| `Ctrl+\` / `Ctrl+Shift+M` | split view / move tab to the other pane |
| `Ctrl+O` | open a saved session |
| `Ctrl+B` / `Ctrl+F` | sidebar / filter sessions |
| `Ctrl+Shift+Y` / `Ctrl+Shift+L` | theme (arrows preview, Esc restores) / light-dark |
| `Ctrl+=` / `Ctrl+-` | text size |
| `Ctrl+,` | settings (program paths, defaults, MCP servers) |
| `Tab` in the folder field | complete the path |

## Themes

Built in: all of feather-fm's (`tools/gen-themes.py` regenerates `app/ui/themes.js` from feather-fm's source).
Your own: `~/.config/feather-code/themes/NAME.theme`; feather-fm's `~/.config/feather-fm/themes` is read too, so a theme
written for one works in both. Format: [feather-fm docs/theming.md](https://github.com/MasonEG/feather-fm/blob/main/docs/theming.md).

## Memory

Measured on Pop!_OS 24.04 (COSMIC, Wayland), release build, idle window:

| | proportional (PSS) | resident (RSS) |
|---|---|---|
| feather-code (UI process) | 77 MB | 176 MB |
| WebKit web process | 88 MB | 180 MB |
| WebKit network process | 17 MB | 47 MB |
| **total** | **~180 MB** | ~400 MB |

The webview is most of it, and is as small as WebKitGTK gets: feather-code turns off WebKit's GPU compositing by
default (it saved ~65 MB RSS here; set `WEBKIT_DISABLE_COMPOSITING_MODE=0` to have it back). Each Claude Code CLI
process adds about 150–250 MB RSS whatever front end drives it, and each local MCP server it starts adds its own,
which is what `mcp/` is for.

### MCP servers

Claude Code starts a private copy of every local MCP server for every session. On this machine, with a dozen
desktop sessions open, that was 12 copies of the Node PDF server at ~190 MB RSS each. Settings → MCP offers two fixes per
server, both applied through the `--mcp-config` file feather-code writes for its Claude sessions:

| | 4 sessions, stock | 4 sessions, fixed |
|---|---|---|
| PDF server | 4 × 190 MB ≈ 760 MB | **native** `pdf-mcp`: 4 × ~3 MB · or **shared** Node copy: ~200 MB |
| mcp-for-blender (Python) | ~256 MB | shared: ~76 MB |
| comfy-mcp (Python) | ~280 MB | shared: ~83 MB |

**Shared** runs one copy behind `mcp-share` (a 0.6 MB Rust multiplexer, about 2.4 MB per session for its proxy).
**Native** swaps in a Rust rewrite where one exists, so far only `pdf-mcp`. Remote (URL) servers cost no memory on your machine.
Details and caveats (one shared server means shared state and merged roots): [`mcp/README.md`](mcp/README.md).

## Build

Needs Rust and the WebKitGTK 4.1 / GTK 3 development files (`libwebkit2gtk-4.1-dev` and friends on Debian/Ubuntu).

```bash
cargo build --release --manifest-path app/src-tauri/Cargo.toml
cargo build --release --manifest-path mcp/mcp-share/Cargo.toml   # optional: shared MCP servers
cargo build --release --manifest-path mcp/pdf-mcp/Cargo.toml     # optional: native PDF server
```

Without root, unpack the `-dev` packages into `~/.cache/feather-code-build/sysroot` (`apt-get download`, then
`dpkg-deb -x`, and point each `.pc` file's `prefix=` there) and `. tools/devenv.sh` first.

The binary is `app/src-tauri/target/release/feather-code`. Packages (`.deb`, AppImage) come from the Tauri CLI:
`cargo install tauri-cli && cargo tauri build` in `app/`.

`feather-code --probe claude|codex|acp "prompt" [folder]` drives one back end without a window and prints the events
the UI would get, allowing every permission request: handy for checking an adapter against a new CLI release.

## Status

- MCP: two real Claude Code sessions run together, each calling the shared Node PDF server and native `pdf-mcp`. Both
  got answers; there was one Node process between them, and it exited after its idle timeout. `mcp-share` has
  integration tests (`cargo test --release` in `mcp/mcp-share`). `pdf-mcp` matched the Node server on 920+
  scripted, fuzzed and form-field calls, and 142 of 150 corrupt files; HTTP mode is not ported.

- Claude Code: tested end to end against CLI 2.1.347 (streaming, tools, a permission round trip, results).
- ACP: tested against a protocol-faithful fake agent. Real OpenClaw was not reachable: its gateway rejected the bridge
  with `Device pairing read publication was replaced` (every `openclaw` gateway command fails the same way here).
- Codex: tested against a stand-in that emits the documented `exec --json` events; no real Codex install was
  available. The `resume` argument order in particular wants checking against real Codex.

Licence: GPL-3.0-only (the themes come from feather-fm). `mcp/pdf-mcp` embeds MIT-licensed files, see its notice.
