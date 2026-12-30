# Changelog

All notable changes to feather-code are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Added

- API connections allow 64 tool rounds per turn by default. Set a different limit in Connections or use 0 for unlimited. Send `/continue` to resume from the last results or a partial answer.

- Codex chats stream replies by default through `codex app-server`. Custom CLI arguments and team workers still use `codex exec`.
- API connections can use local MCP tools with per-server opt-in. The inspector shows discovery status and tool counts. Agent definitions can select MCP servers in the editor.
- Chats on API connections keep within the context window of the model. The window is read from the server (llama.cpp and others) or set under **Connections…**, with the share at which a chat compacts by itself. Old tool output is dropped first, then older messages are summarized in a way that reuses the prompt cache of a local server. `/compact` and the **Compact** button work there too, and a request that the server refuses as too long is compacted and sent again.
- Codex receives remote HTTP MCP settings and forwards credentials through environment variables.
- Typing `/` or `@` in the message box shows a list above it that follows what you type: commands with what they do, or files and folders of the working folder. `↑`/`↓` choose, `Enter`, `Tab` or a click insert, `Esc` closes it and `Ctrl+Space` opens it again. It replaces the file window and the command palette that opened before. The commands an agent offers are remembered for chats that have not started it yet.
- A round **↓** button appears above the message box when you scroll up in a chat. A click goes back to the end, and the view follows new text again. Subagent logs have it too.
- A message can have any number of `/commands` and `@files`, anywhere in it. In the message box each one looks like a link, with the icon of the file or folder, and `Backspace` or `Delete` removes it as a whole. Plugin commands and skills work anywhere in a message: one at the start takes the rest as its arguments, and otherwise their instructions go along with your message. Built-in commands of an agent still run only at the start.
- An empty chat shows a short welcome screen: connect an agent, choose a project folder, write a message. It ticks off what is done. After your first message, empty chats only point out what is missing.
- The Changes tab offers **Initialize Git** in a folder without a repository, and says so plainly when the folder is missing, Git is not installed or there are no changes, in place of buttons that cannot do anything.
- If no agent is connected, sending a message offers to open **Connections…** and keeps your text.
- The Subagents tab, the sidebar, and the lists for models, plugins, agents and teams say why they are empty.
- **Agents…** (menu, message box menu and command palette) views, creates, edits, duplicates and deletes agent definitions of the user and the project, as a form or as Markdown text. It keeps fields it does not know, shows which definition is overridden or untrusted, and shows those of plugins to read or copy.
- **Teams…** (menu and command palette) puts agent definitions together to a team: which agents, how many of each may run at once, who may start whom, instructions for those that start others, and a budget. A team is a short Markdown file in `~/.config/feather-code/teams`, in `.feather-code/teams` of a project or in a plugin. **Edit agent…** opens the definition of an agent of the team. New chats have the team **None**.
- Agent definitions can say what an agent runs on in a team: `connection` with a `model` runs on exactly that, `connection` alone leaves the model to the agent that starts it, and `connection: any` leaves both. The starter picks with the new `connection`, `model` and `effort` of `spawn_subagent` (`--connection`, `--model`, `--effort` for `--orch-ctl spawn`), and `list_subagent_profiles` lists the choices, with `search` for long model lists.
- Agent definitions can have a `check` command with `check_retries` (default 2, max 5). It runs in the agent's folder, outside the sandbox, for up to 10 minutes, and its failure output goes back to the agent.
- An agent definition can build on another one with `extends`: it takes over what it does not say itself, and its instructions follow the other's.
- Workers can message their parent, their siblings (workers started by the same parent) and their own subagents, with the new `send_message` and `read_messages` tools (`--orch-ctl send` and `inbox` for scripts). Messages to the main chat end `wait_subagents` and go along with your next prompt.
- The tool lists of an agent definition also apply to subagents on API connections, and an allowlist there also limits MCP servers.
- Run records: each session that starts workers writes a private JSON-lines file in `~/.config/feather-code/orchestrator-runs` (newest 200 kept). Turn off with `"orch_run_records": false`. **Show run record** is in the Subagents tab.
- The Subagents tab shows each worker's cost (where the backend reports it), check result and unread messages.
- Two optional group chats, both off by default: one for the agents that the same agent started (`#siblings`), or one for everyone (`#global`, within one tab). Agents post and read with `send_message` and `read_messages`, and an @mention notifies the agent it names. You can read and post in them from the Subagents tab.
- Syntax highlighting in the theme's colours for code blocks, JSON, tool calls and their output, diffs, permission requests, and context and rule files. Diffs keep their red and green tint behind the code. A `.theme` file can set its own colours with `syn_keyword`, `syn_string` and so on.
- The Subagents tab shows logs and group chats like the main chat: Markdown, highlighted code and JSON, coloured tool, error and check lines, links, **Copy code**, and @mentions.
- **Send messages with** in Settings: **Enter** (default) or **Ctrl+Enter**, which leaves Enter for new lines.
- Empty fields say what they are for.
- **Push** in the Changes tab pushes the current branch to the branch of the same name on its remote, creates it there if needed, and never forces. A line below shows the branch, where it goes, and how many commits wait to be pushed or pulled.
- `wait_subagents` says what each running worker is doing, and returns once with `waiting_for_approval` when a worker's permission request has had no answer for 30 seconds. `list_subagents` shows the same.
- `read_subagent_log` (`--orch-ctl log --id <id>`) shows an agent what a worker below it is doing and the latest lines of its log.
- A worker that was stopped or failed can be continued with `message_subagent` and keeps its conversation: always on Claude Code, Codex and API connections once its session has begun, and on Antigravity and other ACP agents that can reopen a conversation. A worker that you stopped goes on only after you write to it or to the main chat.
- A worker that waits for your approval is announced in the chat and marked **needs your approval** in the Subagents tab. If you do not answer, a notification reminds you after 2, 15 and 60 minutes.
- Run records also have tool results with their duration, errors, how long each approval waited, withdrawn approvals, who stopped a worker, and token usage. Logs name the command or file of a tool call.

### Changed

- Approval requests show the command or file in the list and explain the scope of repeat grants. The foreground dialog and inspector offer the same choices.
- In split view and compare groups, the message box shows who receives a normal send and what `Ctrl+Shift+Enter` does.
- Status shows usage and checkpoint figures in aligned columns. Unreported context and limits no longer look like zero use.
- New API connections use a single OpenAI-compatible form. Existing named connections and legacy IDs remain readable.
- PDF support is an optional folder plugin. Linux packages no longer include the PDF server. New server entries default to separate processes.

- `/` in an empty message box no longer opens the command palette. `Ctrl+K` does.
- The inspector's Status tab has two cards. **Session** is the same for every agent: state, memory, agent, team, **View Context**, **Usage & Budget** and **Checkpoints**, the last two in one style. The card below it is named after the chat's connection and holds what depends on it: session ID, process, context, a bar for each limit, **Compact** and **Continue in New Chat**. Buttons keep their names and places, and what an agent does not report says so.
- Each chat remembers which cards you opened, also after a restart or when you reopen it. The global `inspector_folds` setting is no longer used.
- A path typed in the folder field applies when you press Enter or leave the field, and `~` works.
- In Antigravity's Auto mode, agents start and manage subagents without asking. **Settings → Subagents in Auto mode** turns that off.
- Teams replace multi-agent schemas. The files in `~/.config/feather-code/schemas` are no longer read, but stay where they are. The bundled Teamwork schema is now the **Teamwork** team, and chats that used a schema open with the team **None**. What a role had of its own is now in its agent definition. Limits for the whole session or across tabs, prompts per role and token caps are gone; each agent of a team has its own limit.
- On Linux, files and folders are chosen in the desktop's own dialog (through the XDG portal), not in zenity's.
- **Reveal** shows a file in the default file manager, even when another one answers for it on D-Bus.
- The Subagents tab holds agents only. A shell command that Claude Code reports as a task stays one card in the chat, which says when it runs in the background and how it ended. The sidebar lists such a command only while it is in the background.
- The Changes tab groups its buttons: those for the selected file are below the list, and those for the whole repository are below the diff in the order of the work: stage, message, commit, push.
- A worker on another connection than its spawner uses that connection's default effort if its agent definition names none, instead of the spawner's.
- The question whether to trust a project names the connections that its agents use.
- One menu button (☰, `F10`) at the top left replaces the Session, View and Agent menus. It is shorter: it has the settings and what concerns the whole chat or window. **All commands…** opens the command palette, which still lists everything.
- The chat reads like a document. Your messages are in bubbles on the right, replies run down the page, and neither is labelled. Exports still say who wrote what.
- Code blocks are rounded cards with a **Copy** button that fold when you click their header. Each tool call is one such card, with its headline in the header and an **Input** and an **Output** section below. `Code in backticks` has a rounded background, and tables wrap inside their cells.
- The steps of a chat show their state as a small icon: a green dot when done, a red circle with an exclamation mark when failed, an open ring before that, which turns while the step runs.
- The message box is one rounded card with attachments at its top and the buttons to attach, stop and send at its bottom. Pictures are shown as tiles, other files as an icon and a name. The emoji picker and text edit mode are in the row below, next to the menus.
- The button that chooses the working folder is part of the path field.
- One button sets the model and the effort. Changing the model keeps the effort if the new one has it.
- Pictures in messages, and local ones in replies, appear as thumbnails. A click shows them large over the dimmed window, and a click beside them or `Esc` closes them.
- File links have an icon and a colour for their type and show the file's name instead of its path. Pointing at one shows the path. Names of existing files in backticks are links too.
- The highlight in pickers and lists lines up with its row.
- The thumb of a scrollbar has a minimum length, so it stays easy to grab in a long chat.
- All themes share one set of controls. A theme sets colours only, so `radius`, `caps`, `mono`, `lines` and `font` in `.theme` files are ignored. Bloomberg, for example, no longer has square corners and its own font.
- Buttons, fields, dropdowns, lists, scrollbars, tabs, menus and tooltips look the same everywhere, and dialogs size themselves from the interface font.
- The sidebar has the same margins as the inspector, with the filter field at its top and the scrollbar beside the rows. Chat tabs start clear of it.
- **Session**, **View** and **Agent** look like the other buttons.
- The Default Dark theme has brighter accent and syntax colours. Its blacks, whites and grays are unchanged.
- Nested brackets in code take different colours in every theme, so that pairs are easy to find. Arguments of shell commands are coloured too.
- Questions and alerts use the app's theme and answer to Enter and Escape.
- Tool calls show the command, file content or edit itself instead of raw JSON.

### Removed

- The Gemini CLI backend. Google replaced Gemini CLI with Antigravity CLI (`agy`), which feather-code already runs. Saved tabs that used it open on Claude Code, and worker slots that used it need another backend.

### Fixed

- API chats mark incomplete replies, including dropped streams, empty answers and output cutoffs. Feather checks the entire tool batch before running any call. Active streams can run longer than ten minutes.

- `Ctrl+J` reveals the pending approval and focuses the request list even when the window is too narrow for both sidebars. The approval count comes first in the status bar.
- ACP no longer substitutes a persistent grant for a one-time approval.
- A pending approval can no longer carry over when an agent reuses a request ID.
- After switching a chat to another connection, the inspector kept the limits and the compact command of the one before.
- The sidebar's scrollbar no longer disappears when the pointer moves over the list after using it.
- Views stay where you scrolled them while several agents work: the list of agents in the Subagents tab (and the lists of permissions, checkpoints, context files and changes) no longer jumps back to the selected row at every step, the sidebar no longer shifts when a subagent starts or ends, and an open subagent card or log stays at the same line when its oldest part is dropped.
- Clicking a chat tab no longer shifts the tabs when there are more than fit, and a click with a slightly moving mouse selects the tab instead of dragging it. Dragging starts once the pointer has left the tab.
- `Enter` no longer adds an empty line to the message it sends, and shortcuts such as `Ctrl+Shift+L` no longer type a control character into the message box.
- **Always** on a permission request of Antigravity counted only once for tools where it offers no lasting permission, such as MCP tools. feather-code now remembers it until the agent restarts: for an MCP tool with any arguments, for anything else the identical call.
- Workers whose agent definition has `isolation: worktree` could not start outside a git repository, even with `worktree: false` in the call. The call now decides, and the definition's wish applies only inside a repository. `list_subagent_profiles` shows what applies.
- Dialogs open at their intended size on desktops that list every mode of a monitor, such as COSMIC.
- Interrupting a chat on an API connection no longer makes the model forget the tools that it had already run in that turn.
- A message to a worker whose check command is running is delivered when the check passes, instead of staying unread.
- A late idle report of a worker's last turn no longer ends its next one.
- Stopping a worker also clears its open permission requests from the counts in the window.
- The lines between groups of menu entries could not be seen.
- The list of active rule files for Antigravity includes `AGENTS.md`, and the files in `.agents` and `~/.gemini/config`.
- Text no longer sits too low, overlaps or shows widely spaced digits on systems whose color emoji font is made of bitmaps, such as Debian, Ubuntu and Pop!_OS.
- Status tab content stopped short of the right edge of the tab buttons.
- Text with `@` was drawn as `@@` in chat titles and other places.
- Turning the mouse wheel over a short chat scrolled the inspector.
- Picking an agent in the composer only took effect with the next message.
- Limits in an agent definition (`disallowedTools`, `maxTurns`, plan mode) were lost when the app passed agents to Claude Code.

## [0.1.0] - 2026-12-23

### Added

- Worker slots can inherit, replace or extend their parent’s system prompt. Clear **Inherit orchestrator instructions** to disable nested spawning for a worker.
- Release packages: deb, rpm, AppImage and Flatpak for Linux, and experimental, unsigned builds for macOS (Apple
  silicon and Intel) and Windows.
- Multiple named **OpenAI-compatible API endpoints** (`Agent → Connections…`) with quick-fill presets (OpenRouter, Hugging Face, OpenAI, Ollama, LM Studio, or custom `/v1` URLs), `0600` key storage in `secrets.json`, zero-dependency HTTPS/SSE streaming via `curl`, coding tools (`Ask first`, `Accept edits`, `Auto`, `Plan`, `Chat only`), and native multi-agent orchestration tools (`list_subagent_profiles`, `spawn_subagent`, `wait_subagents`, `message_subagent`, `list_subagents`, `stop_subagent`, `ask_user_interview`).
- **System prompt viewer/editor** (`Agent → System prompt…`, Inspector **Session Config**, composer `≡` menu, and Command Palette) with a live read-only effective prompt preview, live next-turn updates on API endpoints, per-endpoint default prompts, and optional trust-gated workspace rules (`AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md`, `~/.codex/AGENTS.md`, `.feather-code/rules/*.md`).
- **Searchable, scrollable, bounded-height model selector** (`ModelField`) across the composer bar, right inspector, Connections Manager, and Multi-Agent Schema Editor for large model catalogs (100–500+ models).
- **Emoji support**: automatic color emoji font fallback across regular, bold, italic, and monospace text; `:shortcode:` expansion in Markdown prose/tables; emoji-safe grapheme clustering in truncation and wrapping; and a searchable emoji picker (`Ctrl+Shift+E`, floating composer button, menus, and Command Palette) with `:prefix` completion.
- **Configurable max composer width** (default `60%` of window width, adjustable `35%–100%` in Settings), centering the input box, attachments strip, and grouped composer controls on wide windows.
- **Active Context & Rules manager modal** (`View / Edit…` in the Inspector) to filter, preview, reveal, copy paths, and edit context/rule files.
- The inspector and the status bar show how full the agent's context is (Claude, Codex and ACP agents that report it).
- **Compact context** asks the agent to compact, and **Continue in a new chat** carries a summary over to a fresh one.
- Project trust: plugins, schemas and project agents from a project folder run only after you accept their exact
  content. Changes ask again, and **Agent → Plugins…** shows the status of each item.
- Plugin installs and updates are staged and reviewed before they take effect.
- Rewind restores files and the transcript to before a turn. Files that did not exist then go to the Trash, the
  present state is saved, and **Undo last rewind (files)** brings it back.
- **Kept worktrees…** in the command palette lists subagent worktrees that hold unapplied work, with open and
  discard actions. The app announces them when it closes.
- Keyboard: Ctrl+1 to Ctrl+9 switch tabs, F3 and Shift+F3 find next and previous, Up and Down recall sent
  messages, Backspace removes the last attachment in an empty composer, and the Menu key opens the tab menu.
- Find in transcript searches in both directions and includes subagent work in search and export.
- A bundled teamwork plugin is included.
- Both MCP companion crates (`mcp-share`, `pdf-mcp`) ship the MIT licence text.

### Changed

- Left sidebar folder organizers now display the lowest-level directory name in bold followed by the dimmed full path and a full-path hover tooltip.
- Redesigned the right inspector Status tab: Pending Permissions are pinned at the top (hidden when empty), all 6 sections are collapsible with persisted fold state and summary badges, Plugins & MCP wrapped labels measure dynamically without overlap, and Active Context & Rules shows a compact summary with a dedicated View/Edit modal.
- Dialogs have their own message queue, so an open dialog no longer drops agent events.
- Quitting or closing asks first when agents are running, and waits briefly for them to stop.
- Cost is counted across processes and restarts.
- Subagent worktrees are removed automatically only when git proves they are clean and they hold no ignored files
  other than build output.
- Rewind keeps text you typed, and repeated rewinds do not lose it.
- Servers an agent starts during a Codex or Gemini turn outlive that turn. They are ended when you stop the agent or
  quit, even when they were started detached.
- `git commit` from the inspector runs in the background, and a failed commit keeps your message.
- Orchestrator callers are identified by a per-child token. Depth, parent and reachable targets no longer come
  from arguments, and grandchildren inherit the caller's working folder, model and a capped permission mode.
- The inspector no longer rescans files every three seconds, and shows permission requests in full.
- Streaming replies redraw at most every 40 ms; long replies and subagent lanes are capped with a visible note.
- Theme catalogue is cached, and small thumbnails are kept as real small copies.

### Fixed

- OpenAI-compatible chats preserve reasoning and tool-call metadata across rounds, recover from rejected tool exchanges, and report tool incompatibilities instead of silently dropping tools.
- Subagents use configured connection defaults and follow live parent settings and schema changes. Nested workers inherit prompts and model settings from their immediate parent.
- The Inspector avoids a crash when refreshing worker details and resets scrolling when switching between workers in different chats.
- Hooks no longer hang the app: a hook that leaves a background process holding its output no longer blocks, and
  hook process groups are killed as a whole. PostToolUse hooks match tool names as regular expressions.
- Agent startup and interrupt for ACP agents (startup failure, interrupt, resume and modes), and a permission
  request withdrawn by the agent is honoured.
- A turn that is interrupted clears its pending permission flags.
- An agent that never reads its input can no longer block the app, and its exit is always noticed and cleaned up.
- Unreadable config and tab files are moved aside and reported instead of overwritten. Failed tab saves are shown
  and retried. A second running copy no longer undoes the first one's tabs or settings.
- Schema editor keeps unsaved edits on reload and never overwrites another schema's file. Interviews ask before
  discarding answers and show long text in full.
- Inspector git actions pass file names literally, so reverting `[id].js` leaves `i.js` alone. Reverting a staged
  rename restores both paths, and conflicted files are refused.
- Forking, or rewinding, a long chat passes on the first request and the newest messages. It used to pass on the
  oldest and drop the most recent work.
- `/compact` works as the first message after a chat is reopened with skills enabled.
- Rewind no longer loses files; checks run before anything changes. Line endings and private file modes come back
  exactly, and partial clones work.
- A message queued while a budget cap trips returns to the message box instead of being lost.
- A chat whose conversation can no longer be resumed gives the message back instead of failing on every try.
- Stopping subagents no longer waits for their SubagentStop hooks.
- Saved history loads past damaged lines, and every copy of a chat is moved to the Trash when you trash it.
- Drafts, broadcasts, tab switches and the slash palette keep unsent text.
- Bare URLs stay whole in Markdown.
- Theme menu duplicates, doubled `%` characters and system theme detection.
- Images: thumbnails keep their real size, and oversized images are refused before they are decoded.
- Quitting on a signal no longer handles queued events after the window has closed.
- Clipboard helper tools time out instead of hanging.

### Security

- A project hook is checked again right before it runs, so an edited script does not run unseen. The trust prompt
  shows everything that takes effect, and links to a parent folder make a project untrustable.
- Project content cannot replace your plugins or the built-in schema. Permission modes granted by a plugin never
  exceed the session's own. Links that leave the repository are rejected, and MCP configs are private to each
  session.
- Writes are safer: atomic writes keep modes and symlinks and clean up after themselves, and secrets are written
  0600 from the first byte.
- Transcript links that start with `-` are refused.
- Inspector never follows untracked links.
- `pdf-mcp`: file access is confined to real paths (symlinks are resolved before reading or writing), every
  redirect on a remote fetch is checked, and private and local addresses are blocked. Hostile PDFs cannot make the
  parser allocate or recurse without bound.
- `mcp-share`: the daemon checks ownership of its runtime folder, redacts secrets from `--status` and logs, bounds
  per-client queues, and fails pending requests cleanly when the daemon dies.
- The orchestrator keeps its caller token off the command line.
