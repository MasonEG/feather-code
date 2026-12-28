# Feather Code terminology proposal

Status — proposed. The connection and MCP changes establish the terms below on the screens they touch. This document covers the remaining work.

## Start with the decisions a user makes

A person **opens a chat** in a **project**, picks a **connection** and a **model**, and optionally selects an **agent** and a **team**. The agent can use **tools** and start **subagents**. A user can return to a saved chat even after the process that ran it has stopped.

Use this short explanation in onboarding and as a check on menu labels. Keep real distinctions in technical details. A tab is a place on screen. A chat can be closed, saved and reopened in a different tab. A session belongs to a running connection and may have its own resume ID.

## Vocabulary by surface

| Concept | Preferred words | Where to change or retain the current word |
|---|---|---|
| Product | Feather Code | Use in headings, menus, notifications and package descriptions. Keep `feather-code` for the executable, paths, crate, links and app ID. |
| Conversation | Chat, saved chat | Use **Find chats**, **Refresh saved chats**, **Chat settings**. Reserve session for diagnostics and actual connection lifetimes. |
| Window controls | Tab, new tab, reopen closed tab | Use in tab navigation. Closing a tab does not imply deleting a chat. |
| Turn | Message, reply, turn | A message is what a person sends, a reply is what they see, a turn includes tool calls. Keep **Max turns** with that explanation. |
| Project | Project, project folder, working folder | Use project for trust and rules. Show the actual working folder when it differs, for example in a worktree. Preserve Git repository and sandbox terms where technically meaningful. |
| Runtime choice | Connection | Replace backend, provider and adapter in user-visible selectors and errors. Use the saved name, with the ID in diagnostics if needed. A provider is a company. An endpoint is the API address. |
| Connection type | CLI, ACP, OpenAI-compatible API | Show once in setup and diagnostics. Use **Base URL**, **API key**, **Key environment variable** and **Model** in the form. Do not infer a provider from an address or a display name. |
| Inference | Model, reasoning effort | Preserve provider model IDs and supported effort values. Use **Default** when the connection chooses and **Inherit** only when a value comes from the parent. |
| Reusable instructions | Agent, agent definition | Use Agent in pickers. Use agent definition for the editable file. Use **Base agent** for inheritance. A connection runs an agent. Selecting a connection does not select instructions. |
| Delegation | Team, team member, subagent | A team member is an allowed agent definition. A subagent is a running or completed instance. Replace schema, profile, worker slot and role where they describe membership. Keep the member ID where two members refer to the same agent. |
| Delegation limits | Can start, maximum concurrent runs, maximum depth | Explain who can start whom. Use **No team** for disabled delegation, **No available members** when a selected team has none. Distinguish exhausted concurrency from approval waits. |
| Relationships | Main chat, parent agent, sibling agents | Use group chat names as stored. Leave `#siblings` and `#global` intact. |
| Extensibility | Plugin, skill, command, tool | A plugin packages components. A skill gives instructions. A slash command invokes an action or prompt. A tool is callable by a model. Avoid using extension as a synonym for all four. |
| MCP | MCP server, local, remote, shared | Say **Local (stdio)** and **Remote (HTTP)** in details. Shared means one server process and shared state. A plugin can supply multiple servers. Explain that API is a per-server opt-in. |
| Status | Configured, starting, ready, failed, unavailable | Configured means selected. Ready requires observed discovery. Show tool counts only when measured. An unsupported transport is unavailable. A failed start needs a reason and a next action. Never imply that a CLI connected solely from configuration. |
| Approvals | Approvals, allow once, allow for this chat, deny | Describe the exact scope of each decision. If a backend only permits the same arguments, say **Allow this request again**. Keep sandbox and approval mode separate. Project trust permits loading code and instructions and needs its own explanation. |
| Usage | Context, tokens used, reported cost, spending limit | Context is the current input window, usage is cumulative. Use **Not reported** for missing figures. A cost cap depends on what the connection reports. Never show a missing cost as zero. |
| History and files | Saved chat, transcript, checkpoint, rewind, undo rewind | Use transcript for exported text. Say whether a rewind changes messages, files or both. Keep commit, branch, worktree, restore and discard distinct. |
| UI nouns | Message box, sidebar, inspector, command palette | Use each consistently in keyboard help, settings and docs. Keep platform menu conventions and existing shortcuts. |

## First pass through the repository

| Area and owning files | Concrete change | Verification |
|---|---|---|
| Chat navigation — `desktop/palette_commands.rs`, `main_menu.rs`, `menus.rs`, `sidebar.rs`, `saved.rs` | Align “Filter sessions” and “Refresh saved sessions” with saved chats. Group chat actions under Chat and tab actions under Tabs. Preserve old search words as aliases where helpful. | Search by old and new words, use keyboard shortcuts, reopen a closed tab and resume an archived chat. |
| Connection labels — `ui.rs`, `desktop/send.rs`, `notify.rs`, `events.rs`, `view.rs` | Use the existing connection label helper for compare titles, notifications and resume messages. “Next message resumes … thread …” becomes “Your next message continues this chat on …”. Keep the ID available to copy. | Rename an API connection. Confirm the new label appears in all views and old chats still resolve. Test a deleted connection. |
| Setup and errors — `connections.rs`, `theme.rs`, `session/start.rs`, `backends/` | Use **Add API connection…** and **Test connection**. Give one recovery action with the actual menu name. Preserve original stderr in details, omit secrets. | Check missing executable, bad URL, rejected key, missing model, unreachable server and unsupported tools. |
| Inspector — `inspector/build.rs`, `status_data.rs`, `format.rs`, `status_tab.rs` | Review Session as **Chat**. Leave **Session ID** in the connection card. Use **View context** consistently. Explain MCP counts, shared state and cost uncertainty on hover. | Compare narrow and wide layouts at default and enlarged fonts, including empty, running, failed and waiting states. |
| Agents and teams — `agents_ui.rs`, `teams_ui.rs`, `agent_files.rs`, `teams.rs`, `team_plan.rs` | Separate what an agent runs on from membership and limits. Replace obsolete diagram and schema instructions with an example using a reusable agent and two members. | Duplicate, edit, save and reopen inherited agents. Confirm hand-written Markdown, comments and unknown fields survive. |
| Model-facing help — `orch_mcp.rs`, `plugin_bridge.rs`, `orchestrator/profiles.rs`, `backends/api.rs` | Explain that each returned profile represents a team member. Keep literal parameter names in backticks. Replace “configured worker slot” with “member of the selected team”. Keep descriptions shared across API tools and MCP. | Compare advertised tools with accepted arguments, including no team, leaf agents, a fixed model and user interviews. |
| Plugins and permissions — `plugins_ui.rs`, `trust.rs`, `permission_modes.rs`, `desktop/inspector_sync.rs` | Separate enabling a plugin, trusting project files and allowing a tool call. Show the source, executable and scope before approval. | Test local and project plugins, changed trust, denied tools and disabled servers. |
| Documentation and distribution — README, AGENTS, current design specs, desktop entry, package metadata and screenshots | Match the actual route and control text. Keep a dated note on retired designs. Replace stale screenshots only after controls settle. | Follow every setup sequence with a fresh configuration. Check renamed menu paths, internal anchors and package descriptions. |

## Compatibility and delivery

1. Inventory visible strings separately from code identifiers. Search labels, tooltips, dialogs, empty states, command descriptions, notifications, prompt fragments, documentation and package metadata. Classify each hit by meaning. Exclude build output, generated themes, vendored PDF assets and old release notes.
2. Land navigation and connection wording together. Reuse existing label helpers for names shared by multiple views. Avoid adding a translation framework for an English copy edit.
3. Land agent, team and tool wording with their prompts and examples. Regenerate screenshots and update the keyboard reference in the same change as the affected controls.
4. Keep Rust implementation names such as `Backend` and `Session` where they describe actual responsibilities. Rename private types only in a separate focused refactor when the old name is materially confusing.
5. Freeze serialized keys, history directories, permission identifiers, server IDs, protocol methods, command flags, log fields and Markdown frontmatter. Examples include `backend`, `slot_id`, `mcpServers`, `list_subagent_profiles`, `--slot` and `--backend`. A future wire rename needs a reader for both spellings, an explicit write format, migration fixtures and a rollback plan. No data migration is required for this proposal.

**Done when** a new user can follow the README using the words shown on screen, distinguish a saved chat from a running process, see which connection and agent are active, and tell which MCP servers are configured versus verified. Existing scripts, histories and agent files must round-trip. Run formatting, Clippy, application and companion tests, and review screenshots at two font sizes before merging each UI pass.
