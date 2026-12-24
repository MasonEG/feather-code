<div align="center">

<img src="assets/icon.png" alt="feather-code icon" width="84" />

# feather-code

**A dense, ultra-low-memory native Linux desktop front end for coding-agent CLIs and OpenAI-compatible APIs.**

[![Status: Alpha](https://img.shields.io/badge/Status-Alpha%20Development-f59e0b)](#status)
[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![UI](https://img.shields.io/badge/UI-FLTK--rs%20(Wayland%20%2F%20X11)-2b6cb0)](https://github.com/fltk-rs/fltk-rs)
[![Memory](https://img.shields.io/badge/Idle%20Memory-~8.6%20MiB%20PSS-22c55e)](#memory-footprint--mcp-savings)
[![License: GPL-3.0](https://img.shields.io/badge/License-GPL--3.0--only-blue.svg)](LICENSE)

[Highlights](#highlights) · [Screenshots](#screenshots) · [Supported Agents](#supported-agents) · [Build & Run](#build--run) · [Shortcuts](#keyboard-shortcuts) · [Themes](#themes) · [MCP Savings](#memory-footprint--mcp-savings) · [Status](#status)

<br />

<img src="docs/screenshots/codex-dark.png" alt="feather-code in Codex Dark theme showing streaming Markdown, foldable tool rows, sidebar session history, and low memory usage" width="100%" />

*Codex Dark — multi-tab workspace, streaming Markdown with inline `Copy code`, collapsible thinking & tool rows, and live memory telemetry.*

</div>

> [!WARNING]
> **Alpha Development:** `feather-code` is under active early development. Features, configuration schemas, and keyboard shortcuts may change, and you may run into rough edges or bugs. Bug reports and pull requests are welcome.

---

## Why feather-code?

`feather-code` brings the design philosophy of [feather-fm](https://github.com/MasonEG/feather-fm) to AI coding agents: **tight rows, keyboard-first navigation, instant startup, and ~9 MiB of memory** instead of a 150–400 MiB browser shell.

It is a **wrapper, not a re-implementation**. Every feature of the CLI underneath — tools, skills, hooks, `CLAUDE.md`, MCP servers, compaction, and your existing subscription sign-in — continues to work untouched because the real CLI does the work.

## Highlights

- **Native FLTK-rs Desktop App (~8.6 MiB PSS)** — Pure Rust + native Wayland/X11 rendering with zero WebView, Electron, or JS runtime overhead.
- **CLI & OpenAI-Compatible API Backends, One Workspace** — Run **Claude Code**, **OpenAI Codex**, **Antigravity (`agy`)**, **Gemini CLI**, **OpenClaw / ACP agents**, and as many named **OpenAI-compatible endpoints** as you like (OpenRouter, Hugging Face Inference Providers, OpenAI, Ollama, LM Studio, vLLM, etc.) side-by-side in tabs, with full native multi-agent orchestration support on both CLI and API backends.
- **Live Connection Manager (`Agent → Connections…`)** — Auto-detect installed CLIs, add/remove multiple OpenAI-compatible endpoints (with quick-fill presets, per-endpoint default system prompts, and `0600` key storage in `secrets.json` or env var fallbacks), run live connection & model discovery tests, and surface clear warnings.
- **Searchable Model Selector & System Prompt Editor** — Bounded, scrollable, live-searchable model pickers across the composer bar, right inspector, Connections Manager, and Schema Editor (built for 100–500+ model lists), plus a **System Prompt** viewer/editor (`Agent → System prompt…`) with a live read-only effective prompt preview, live API updates, and trust-gated workspace rule injection (`AGENTS.md`, `CLAUDE.md`, `.feather-code/rules/*.md`).
- **Collapsible Right Inspector & Centered Composer** — Minimizable Status sections (Pending Permissions, Session Config, Live Session, Usage & Budget, Plugins & MCP, Turn Checkpoints, Active Context & Rules with a full View/Edit modal), plus a centered composer with configurable max width (default **60%** of window width, adjustable in Settings) and sidebar folder organizers showing the folder name, dimmed full path, and hover tooltip.
- **Streaming Markdown, Color Emoji & Foldable Transcripts** — Assistant replies render Markdown and `:shortcode:` emojis as tokens arrive with full color emoji rendering, a searchable emoji picker (`Ctrl+Shift+E`), clickable **Copy code** headers, collapsible thinking/tool/subagent rows (auto-expanding on errors), and bounded tool payloads (first 6 KiB + last 2 KiB) so memory stays flat.
- **Split View, Drag & Drop, and Image Gallery** — Split panes (`Ctrl+\`), drag tabs/chats/folders to reorder or pin, drop files or paste clipboard images (`Ctrl+V`) with inline thumbnails, and inspect images in a native zoom/pan preview gallery.
- **Syntax Highlighting in Theme Colours** — Code blocks, JSON, tool calls and their output, diffs, subagent logs and group chats, permission requests and context files, with no extra dependency.
- **60 Built-In Themes + Custom `.theme` Files** — Live-preview theme picker (`Ctrl+Shift+K`) over Codex Dark/Light, Claude Dark, all 19 [feather-fm](https://github.com/MasonEG/feather-fm) themes and 38 from [gpui-kit](https://github.com/longbridge/gpui-kit). Also loads `.theme` files from `~/.config/feather-code/themes` and `~/.config/feather-fm/themes`.
- **MCP Memory Multiplexer (`mcp-share`) & Native `pdf-mcp`** — Share heavy local MCP servers across sessions or swap in native Rust replacements to reclaim hundreds of megabytes of RAM.

---

## Screenshots

### Split View (Codex Light)

Compare two agents or repositories side-by-side in one window (`Ctrl+\` or drag a chat onto the right edge of a transcript; `Ctrl+Shift+M` swaps sides).

<img src="docs/screenshots/split-view-light.png" alt="feather-code split view in Codex Light theme showing two sessions side by side" width="100%" />

### Claude Dark

Warm charcoal and clay accents with collapsible tool calls, inline code copy, and sidebar history grouped by project.

<img src="docs/screenshots/claude-dark.png" alt="feather-code in Claude Dark theme" width="100%" />

### Theme Gallery

Sample themes — **Fjord**, **Synthwave**, **Bloomberg**, and **Salmon Press**.

<img src="docs/screenshots/themes-gallery.png" alt="Theme gallery showing Fjord, Synthwave, Bloomberg, and Salmon Press themes" width="100%" />

---

## Supported Agents

| Back end | How it is driven | Permission prompts | Notes |
|---|---|---|---|
| **Claude Code** | `claude -p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio` | Yes | Supports subagent lanes, background tasks, MCP config overrides, and saved session replay from `~/.claude/projects` |
| **OpenAI Codex** | `codex exec --json` (`resume <thread>` after turn 1) | Sandbox mode | Choose `Read only`, `Workspace write`, or `Full access` from the composer bar |
| **Antigravity (`agy`)** | `agy acp` (Agent Client Protocol over stdio) | Yes | Auto-loads available models, reasoning effort (`thought_level`), and approval modes (`default`, `accept-edits`, `auto`, `plan`) |
| **Gemini CLI** | `gemini --output-format stream-json` (`--resume <id>` after turn 1) | Approval mode | Uses `--approval-mode` (`auto_edit`, `default`, `yolo`, `plan`) |
| **OpenClaw / Custom ACP** | `openclaw acp` or any JSON-RPC 2.0 ACP agent command | Yes | Configure any ACP-compliant CLI in **Agent → Connections…** |
| **OpenAI-compatible endpoints** | HTTPS/HTTP SSE (`/chat/completions` & `/models`) via `curl` | Yes | Add multiple named endpoints in **Agent → Connections…** (presets for OpenRouter, Hugging Face, OpenAI, Ollama, LM Studio, or custom `/v1` URLs); API keys stored `0600` in `secrets.json` or read from configurable env vars; supports streaming reasoning/text, image attachments, built-in coding tools (`Ask first`, `Accept edits`, `Auto`, `Plan`, `Chat only`), and native multi-agent orchestration tools |

For a worker on a named API connection, leave the model blank to use the connection’s default. Enable **Inherit parent** to follow the parent’s current backend, model and effort. Set **System prompt** separately to use the agent default, inherit the immediate parent’s prompt, supply custom instructions, or append them to the parent’s prompt. Clear **Inherit orchestrator instructions** to prevent that worker from spawning more workers.

If a provider rejects tools, feather-code shows the error. Choose **Chat only** to continue without coding or orchestration tools.

---

## Install

Packages for each release are on the [releases page](https://github.com/MasonEG/feather-code/releases), with a `SHA256SUMS` file. All Linux packages are x86_64 and need glibc 2.35 or newer.

| System | How |
|---|---|
| Debian 12, Ubuntu 22.04 or newer | `sudo apt install ./feather-code_*_amd64.deb` |
| Fedora | `sudo dnf install ./feather-code-*.x86_64.rpm` |
| Any Linux | `chmod +x feather-code-*.AppImage`, then run it |
| Flatpak | `flatpak install --user ./feather-code-*.flatpak` |
| macOS 11 or newer (experimental) | Open the `.dmg` for Apple silicon (`arm64`) or Intel (`x86_64`) and drag the app to Applications |
| Windows 10 or newer (experimental) | Run the `-setup.exe`, or unpack the `.zip` |

- **Flatpak is not sandboxed.** The app has to start your agents, git and shell, so the Flatpak runs it on the host. It is only a way to install it.
- **macOS and Windows builds are not tested by hand.** GitHub builds them and checks that the window opens (not for the Apple silicon build, which is never started); nothing more. They are not signed, so macOS wants you to allow the app under **System Settings → Privacy & Security**, and Windows shows a SmartScreen warning.
- **Windows** needs [Git for Windows](https://git-scm.com/download/win), whose shell also runs plugin hooks and the API agents' commands. Stopping an agent ends it at once. Desktop notifications, pasting images, memory figures and the MCP companions are missing.
- **macOS** lacks pasting images, memory figures and `pdf-mcp`, and processes that leave their agent's process group are not found when it stops.

## Build & Run

### Prerequisites (Linux)

You need **Rust**, a **C++ compiler**, and the **FLTK Wayland/X11** development libraries (plus **CMake ≥ 3.28** if building FLTK from source).

On Ubuntu / Debian:

```bash
sudo apt install build-essential cmake pkg-config \
  libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev \
  libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev \
  libwayland-dev wayland-protocols libxkbcommon-dev libdbus-1-dev libdecor-0-dev
```

On Fedora:

```bash
sudo dnf install gcc-c++ cmake pkgconf-pkg-config \
  libX11-devel libXext-devel libXft-devel libXinerama-devel libXcursor-devel \
  libXrender-devel libXfixes-devel pango-devel mesa-libGL-devel \
  wayland-devel wayland-protocols-devel libxkbcommon-devel dbus-devel libdecor-devel
```

> **Color emoji note:** `wayland-protocols` (`wayland-protocols-devel` on Fedora) is required for `fltk-sys` to enable its native Wayland backend. If it was missing during an earlier build, CMake silently falls back to X11/XWayland, which cannot render COLRv1-only color emoji fonts (such as Fedora's `Noto-COLRv1.ttf`). After installing it, run `cargo clean -p fltk-sys && cargo build --release --locked`.

### Build & launch

```bash
cargo build --release --locked
./target/release/feather-code
```

If you want to skip compiling FLTK from source with CMake, you can build against prebuilt FLTK static libraries:

```bash
cargo build --release --locked --features fltk/fltk-bundled
./target/release/feather-code
```

### Building without CMake

fltk-sys builds FLTK from source with CMake (3.28 or newer). If your system CMake is missing or older, either use the `fltk/fltk-bundled` feature above, or build in a container. The Ubuntu 24.04 package provides CMake 3.28.3:

```bash
podman run --rm -v "$PWD":/src:Z -w /src docker.io/library/ubuntu:24.04 bash -c '
  apt-get update && apt-get install -y build-essential cmake pkg-config curl ca-certificates \
    libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev libxrender-dev \
    libxfixes-dev libpango1.0-dev libgl1-mesa-dev libwayland-dev wayland-protocols \
    libxkbcommon-dev libdbus-1-dev libdecor-0-dev &&
  curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal &&
  . "$HOME/.cargo/env" && cargo build --release --locked'
```

Docker works the same way (`docker run`). The binary lands in `target/release/` of your checkout. The container's `target/` is owned by your user, so you can rebuild on the host.

### Optional MCP companion binaries

```bash
cargo build --release --manifest-path mcp/mcp-share/Cargo.toml   # multiplex local MCP servers across sessions
cargo build --release --manifest-path mcp/pdf-mcp/Cargo.toml     # native Rust PDF MCP server (~3 MB vs ~190 MB Node)
```

### Install (optional)

Put the binary, the launcher entry and the icon in `~/.local` (make sure `~/.local/bin` is on your `PATH`):

```bash
install -Dm755 target/release/feather-code ~/.local/bin/feather-code
install -Dm644 packaging/feather-code.desktop ~/.local/share/applications/feather-code.desktop
install -Dm644 assets/icon.png ~/.local/share/icons/hicolor/512x512/apps/feather-code.png
```

Run `update-desktop-database ~/.local/share/applications` if your desktop does not pick up the entry at once.

### Configuration & state

- **Settings:** `~/.config/feather-code/config.json` (including `composer_max_width_pct`, `api_endpoints`, and `inspector_folds`)
- **API keys:** `~/.config/feather-code/secrets.json` (written `0600` from the first byte; never stored in `config.json`)
- **Session state:** `~/.config/feather-code/native-state.json` (unsent queued messages reopen as drafts)
- **Connections:** **Agent → Connections…** to configure CLI paths, manage OpenAI-compatible endpoints and their default system prompts, test connections live, and auto-load models
- **System prompt:** **Agent → System prompt…** (or Inspector **Session Config → Prompt**) to view the effective prompt and edit per-session or endpoint-default instructions
- **Appearance & defaults:** **Agent → Settings and themes** (`Ctrl+,`) to configure themes, UI scale, fonts, default folder, and composer max width (`35%–100%`, default `60%`)
- **MCP servers:** **Agent → MCP servers…** to enable/disable, share via `mcp-share`, or use native Rust replacements
- **Run records:** `~/.config/feather-code/orchestrator-runs/` holds one private JSON-lines file per session that starts workers. The newest 200 are kept. Turn them off with `"orch_run_records": false` in `config.json`

---

## Projects, Rewind and Worktrees

### Plugins and project trust

Plugins, schemas and agents can come with a project folder: `.feather-code/plugins`, `.feather-code/schemas`, `.feather-code/agents` and `.claude/agents`. They can run commands and instruct the agent, so nothing from a project is used until you trust it.

When a project brings content that is new or has changed, **Trust this project?** lists it. **Trust project** accepts that exact content. **Don't trust** leaves it out, and the session works without it. Any later change to the content asks again, and a project hook is checked once more right before it runs. The commands of a trusted plugin can run other files of the project, which are not checked. A plugin that keeps logs or state must write them to the folder in `FEATHER_PLUGIN_DATA`: writing into its own folder counts as a change. You can decide later in **Agent → Plugins…**, where untrusted items show **Trust…**. Plugin installs and updates are staged and shown before they take effect.

### Rewind

Before each turn the working folder is saved. Rewind restores the files and the transcript to before a chosen turn, from the palette (`Rewind: …`) or the inspector's **Rewind to Before Turn** button.

- Files that did not exist at that checkpoint go to the Trash. Nothing is deleted outright.
- Files come back byte for byte, line endings included. Files behind Git LFS, git-annex, git-crypt or transcrypt are restored through git's own filters instead.
- The present state is saved first, in git (a private ref) or as a folder copy. **Undo last rewind (files)** in the palette restores it.
- Rewind needs the agent to have exited, and no other chat working in that folder. Unsent text survives.
- Branches, commits and the stash are never touched. The home folder and very large folders are not saved, and rewind says so.

### Context and long chats

The inspector's Status tab and the status bar show how full the agent's context is, for agents that report it: Claude, ACP agents that send usage, and Codex. Gemini CLI does not.

- **Compact** (inspector, **Agent** menu, palette) sends the agent's own compact command: `/compact` for Claude, and for ACP agents the one they list. Your unsent text stays in the message box.
- **Continue in a new chat** opens a second chat with the same settings. Your first message there goes out with the first request and the newest messages of the old one, shortened to about 12,000 characters. The old chat stays as it is. Agents that cannot compact from here use this instead.

### Kept worktrees

A subagent runs in its own git worktree. When the tab closes, the worktree is removed only if git proves it holds nothing you have not kept. Files that git ignores count too, except build output such as `target` or `node_modules`. Otherwise it stays on disk, is announced when the app closes, and is listed under **Kept worktrees…** in the palette. From there you can open it in your file manager or discard it.

### Workers

Workers are subagents that a chat starts. Each one can be limited, checked and followed.

- **Messages.** A worker can message its parent, its siblings (workers started by the same parent) and its own subagents, with `send_message` and `read_messages`. Scripts and Gemini use `--orch-ctl send` and `inbox`. A busy worker gets a message when it reads its messages or when its turn ends. An idle one starts a new turn for it. Messages to the main chat end its `wait_subagents`, show as a note, and go along with your next prompt. Agents can start at most 10 turns of one worker before its parent has to give it work again.
- **Trust.** Messages are marked as coming from an agent, not from you. A worker with fewer permissions can still influence one with more, so keep that in mind. The schema switch **Workers can message each other and their parent** is on by default.
- **Contacts.** Each worker slot has **Contacts**. The default, **Parent, siblings and own subagents**, is the same as above. **Every agent in the session** also lets the worker message any agent, and `list_subagents` lists everyone under `contacts`. An agent that was messaged can always answer. Wider contacts let a worker with few permissions influence one with more. Needs **Workers can message each other and their parent**.
- **Group chats.** Two schema switches, both off by default, add shared chats. **Group chat for workers of the same parent** (`#siblings`) and **Group chat for all agents** (`#global`, which includes the main chat, only within one tab). Agents post with `send_message` to those names and read with `read_messages`. Posts wake nobody: agents see them when they read their messages or with their next turn. An @mention (`@sub-3`, `@main`) notifies that agent and starts a turn if it is idle, within the same limit of 10 turns. Reads give at most the newest 20 unseen posts. The main chat gets only mentions, along with your next prompt. Every agent reads every post, so chats cost more tokens as the number of agents grows. Needs **Workers can message each other and their parent**.
- **Tools.** Each worker slot has **Allowed tools** and **Blocked tools**. They are enforced for Claude and API workers. Other agents refuse to start with limits set. A worker never gets a tool that the worker which started it lacks. An allowlist also limits MCP servers (`mcp__server`). The orchestrator's own tools always stay available. Allowing Bash allows everything a shell can do.
- **Checks.** Each slot can have a **Check command** and **retries** (default 2, max 5). The check runs in the worker's folder with your own rights, outside the agent's sandbox, for up to 10 minutes. If it fails, its output goes back to the worker. When the retries run out, the worker fails.
- **Run records.** Each session that starts workers keeps a record of prompts, tool calls, permission answers, messages, checks, results and cost. Open it with **Show run record** in the Subagents tab. It stays on this computer. It is not tamper-proof: an agent with shell access could change it.
- **Subagents tab.** It shows each worker's cost (where the backend reports it), its check result and its unread messages. You can read the group chats there and post in them with **Group chat**. Posts are in the run record.

### Multiple app instances

The first copy holds a lock on `~/.config/feather-code/instance.lock` and keeps the open tabs. A second copy still opens, and warns that its tabs will not be remembered after you quit. Its settings are still saved.

## Keyboard Shortcuts

Most actions are also in the menu bar.

| Key | Action |
|---|---|
| `Enter` / `Shift+Enter` | Send message / insert newline (**Settings → Send messages with** can make `Enter` insert a newline, so that only `Ctrl+Enter` sends) |
| `Ctrl+Enter` | Send, or queue while an agent is running |
| `Ctrl+Shift+Enter` | Send to every tab in the compare group, or to both split panes |
| `Esc` | Interrupt running agent |
| `Ctrl+K` or `Ctrl+Shift+P` | Command palette (`/` in an empty composer also opens it) |
| `↑` / `↓` (first / last line of composer) | Cycle through previously sent messages |
| `Ctrl+Space` | Complete the `@file` reference at the cursor |
| `Ctrl+Shift+E` | Insert emoji (also completes a `:shortcode` prefix at the cursor) |
| `Ctrl+T` / `Ctrl+W` | New tab / close tab |
| `Ctrl+Shift+T` | Reopen last closed tab |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `Ctrl+1`…`Ctrl+9` | Switch to tab N |
| `Ctrl+J` | Jump to a tab that needs you (permission or unread output) |
| `Ctrl+\` / `Ctrl+Shift+M` | Toggle split view / move the tab to the other pane |
| `Ctrl+B` / `Ctrl+Shift+B` / `Ctrl+F` | Toggle sidebar / toggle inspector / filter saved sessions |
| `Ctrl+Shift+F`, `F3` / `Shift+F3` | Find in transcript, next / previous match |
| `Ctrl+Shift+A` / `Ctrl+V` | Attach files / paste clipboard image (`wl-paste` or `xclip`) |
| `Backspace` (empty composer) | Remove last attachment |
| `Ctrl+S` | Export transcript as Markdown to Downloads |
| `Ctrl+Shift+L` | Toggle light / dark appearance |
| `Ctrl+Shift+K` | Choose theme (searchable, live preview) |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Increase / decrease / reset text size |
| `Ctrl+,` | Open Settings and themes |
| `Shift+F10` / Menu key | Context menu for active tab or selected sidebar row |
| `Ctrl+Q` | Quit |
| Image preview gallery | `←` `→` switch, scroll zoom, drag pan, `0` fit, `1` 100%, `c` copy path, `o` open externally, `Esc` close |

## Themes

`feather-code` includes **60 built-in themes**:

- `Codex Dark`, `Codex Light` and `Claude Dark`.
- All 19 themes from [feather-fm](https://github.com/MasonEG/feather-fm), including `Blender Dark/Light`, `Bloomberg`, `Fjord`, `Phosphor`, `Salmon Press`, `Synthwave` and `Tailwind`.
- 38 themes converted from [gpui-kit](https://github.com/longbridge/gpui-kit) (Apache-2.0), including `Default Dark` (black and white with One Dark accents), `Ayu`, `Catppuccin`, `Everforest`, `Flexoki`, `Gruvbox`, `Solarized` and `Tokyo Night`.

Press `Ctrl+Shift+K` (**View → Choose theme…**) to search them with a live preview. `Enter` keeps the highlighted theme and `Esc` restores the previous one.

- Custom themes live in `~/.config/feather-code/themes/NAME.theme` (and `~/.config/feather-fm/themes` is read automatically so themes work in both apps).
- Theme format documentation: [feather-fm `docs/theming.md`](https://github.com/MasonEG/feather-fm/blob/main/docs/theming.md). `feather-code` uses a theme's colours only: `radius`, `caps`, `mono`, `lines` and `font` are ignored, so every theme has the same controls.
- Syntax colours come from the theme's palette and are adjusted until they are readable. Set your own in a `.theme` file with `syn_keyword`, `syn_string`, `syn_comment` and so on.
- Run `python3 tools/gen-themes.py` to regenerate `assets/themes.js` from `feather-fm` sources.
- Run `python3 tools/gen-gpui-themes.py [path-to-gpui-kit]` to regenerate `assets/themes-gpui.js` (defaults to `../gpui-kit`).

---

## Memory Footprint & MCP Savings

### Native FLTK-rs vs. retired WebView shell

Measured on Linux (release build, one empty tab, Codex Dark theme, no agent running, display server excluded):

| Front end | Idle PSS |
|---|---|
| **feather-code (native FLTK-rs)** | **~8.6 MiB** |
| Retired Tauri / WebKitGTK shell | ~127.4 MiB |

### Sharing local MCP servers (`mcp/`)

Claude Code spawns a private copy of every local MCP server for every open session. **Agent → MCP servers…** lets you fix that per server via `--mcp-config`:

| MCP server | 4 sessions (stock) | 4 sessions (with `feather-code` MCP fixes) |
|---|---|---|
| PDF server | 4 × 190 MB ≈ **760 MB** | **native `pdf-mcp`**: 4 × ~3 MB · or **shared** Node: ~200 MB |
| `mcp-for-blender` (Python) | ~256 MB | **shared**: ~76 MB |
| `comfy-mcp` (Python) | ~280 MB | **shared**: ~83 MB |

- **Shared** runs a single server behind `mcp-share` (~0.6 MB Rust multiplexer, ~2.4 MB per-session proxy).
- **Native** swaps in a Rust rewrite (`pdf-mcp`).
- Remote (URL) servers cost no local RAM. See [`mcp/README.md`](mcp/README.md) for architecture details and caveats.

---

## Status

`feather-code` is in **alpha development**. What has been exercised so far:

- **Native FLTK-rs app:** Unit tests (`cargo test --locked`) cover Markdown & `:shortcode:` emoji rendering, emoji grapheme clustering, searchable model pickers, composer width layout, sidebar folder labels, transcript folding/clipping, session state/system prompt inheritance, navigation/drag-and-drop, command palette filtering, and connection probes.
- **OpenAI-compatible API endpoints:** Unit tests cover SSE streaming, coding tools and approval modes, native multi-agent orchestration RPCs over `FEATHER_ORCH_SOCK`, multi-endpoint configuration, and trust-gated workspace rule loading with symlink containment.
- **Claude Code:** Tested end-to-end (streaming, tool rows, permission round trips, subagent replay, and results).
- **Antigravity (`agy`):** Live ACP `initialize` + `session/new` handshake, model discovery, reasoning effort (`thought_level`), and approval mode switching verified against `agy acp`.
- **Codex:** Fresh prompts and CLI thread resume tested end-to-end.
- **Gemini CLI:** Headless `stream-json` event mapping and `@` attachment formatting covered by unit tests.
- **MCP tools:** `mcp-share` integration-tested across concurrent Claude sessions with idle shutdown; `pdf-mcp` validated against the Node PDF server across 920+ scripted/fuzzed calls (HTTP mode not ported).

---

## License

Licensed under **GPL-3.0-only** (see [LICENSE](LICENSE); themes originate from `feather-fm`). `mcp/pdf-mcp` embeds MIT-licensed assets — see its notice.
