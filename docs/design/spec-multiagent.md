> Historical: this describes the retired Tauri app (`app/`), not the current FLTK front end.

# Existing code
What already exists. Do not rebuild these.

- Subagent events already carry a parent. In app/src-tauri/src/backends/claude.rs, `Mapper::line` (line 46) reads `parent_tool_use_id` (line 48) and puts it as `parent` on `delta` (l.79), `block`, `tool` and `tool_result` (l.118). `user` events have no parent.
- app/ui/app.js `onEvent` (l.289) reads `ev.parent` (l.292) and passes it to `row()` (l.203). `row()` only adds the CSS class `sub`, and the CSS (app.css l.123 and l.165) only indents it and adds "↳". There is no nesting and no per-agent grouping.
  - Subagent tools go into whatever work bubble is last (`workGroup`, l.213), mixed in with the parent's own tools.
  - Their chips count toward the parent bubble (`updWork` l.229 counts `:scope > .row.tool`).
  - Subagent text (kind `text`) is not WORK (l.202), so it goes straight to the log and splits the bubble.
  - The Agent/Task tool shows as a plain tool row, summarised by `input.description` (`toolSummary` l.281). Its result is one flat text dump.
- None of these are handled yet: `system` subtypes other than `init`/`compact_boundary` (claude.rs l.50-62, so task_started/progress/updated/notification, background_tasks_changed, session_state_changed and notification are dropped), `tool_progress`, `tool_use_result` metadata, the `agent_id`/`tool_use_id` fields of `can_use_tool`, and the `agents` list in the initialize response (claude.rs l.165-176 keeps only `commands` and `models`).
- The initialize request is a bare `{"subtype":"initialize"}` (claude.rs l.246). It does not ask for forwarded subagent text or progress summaries.
- Saved-session replay (history.rs l.93-106) skips `isSidechain` lines and never reads `<session>/subagents/agent-*.jsonl`. Those files exist on this machine, each with `agent-*.meta.json` holding `toolUseId`, `agentType` and `description`.
- Tabs and sessions:
  - Tab state (`newTab` l.80-91) has state, cost, tokens, perms and unread.
  - The dot classes are running, waiting, idle and exited (app.css l.93-94).
  - An unread idle tab borrows the `waiting` colour (`renderTabs` l.504), so "needs permission" and "unread" look the same.
  - The sidebar's "Open" section (`renderSide` l.518-525) shows one row per tab with a state dot.
- Panes: at most 2. `toggleSplit` (l.685), `moveTab` (l.698, uses `1 - focusPane`) and `closeTab` (l.116-119) all assume two.
- There is no broadcast or compare feature.
- Notifications: `notify()` (l.402) uses the web `Notification` API and only works after the "Turn on notifications" command (l.646). It probably does nothing in WebKitGTK/wry. It fires on permission requests (l.351) and on results (l.372). There is no window urgency hint, no "jump to the waiting tab" and no waiting count in the status bar.
- `err()` (l.407) always writes to the active tab, not the tab that failed. This matters once one action sends to several tabs.
- Agent definitions: nothing in the code. The CLI here is 2.1.353 at ~/.local/bin/claude. `claude --help` confirms these flags:
  - `--agent <agent>` and `--agents <json>`
  - `--forward-subagent-text`: forwards subagent text and thinking with `parent_tool_use_id`; works only with -p and stream-json.
  - `--bg` and `claude agents --json`, which prints a JSON array of `{pid, cwd, kind, startedAt, sessionId, name, status:'busy'|'idle'}`. I ran it read-only.
  - There is no ~/.claude/agents or project .claude/agents here. Plugin agents exist under ~/.claude/plugins/synced/*/agents/*.md.
- Wire shapes, confirmed from the agent SDK 0.3.306 typings (sdk.d.ts in ~/Develop/llm-stuff/Marinara-Engine/.pnpm) and the CLI binary's strings:
  - `task_started`: task_id, tool_use_id, description, subagent_type, is_backgrounded, spawn_depth, parent_task_id, task_type, workflow_name, prompt, skip_transcript, ambient.
  - `task_progress`: task_id, tool_use_id, description, subagent_type, usage {total_tokens, tool_uses, duration_ms}, last_tool_name, summary.
  - `task_updated`: task_id and patch {status pending|running|completed|failed|killed|paused, description, end_time, error, is_backgrounded}.
  - `task_notification`: task_id, tool_use_id, status completed|failed|stopped, output_file, summary, usage.
  - `background_tasks_changed`: tasks[{task_id, task_type, subagent_type, description, parent_task_id, ambient}]. This is a full-replace level signal, and it resets when the process restarts.
  - `session_state_changed`: state idle|running|requires_action. It is only emitted with env `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`; that string is in the binary.
  - Control requests `stop_task {task_id}` and `background_tasks {tool_use_id?}`.
  - Initialize request fields `forwardSubagentText` and `agentProgressSummaries`.
  - Initialize response field `agents: [{name, description, model?}]`.
  - `can_use_tool` carries `tool_use_id`, `agent_id`, `title` and `description`.
  - `tool_progress {tool_use_id, tool_name, parent_tool_use_id, elapsed_time_seconds, task_id}`.
  - AgentInput: description, prompt, subagent_type, model, run_in_background, name, isolation.
  - AgentOutput is `status:'completed'` with agentId, agentType, totalTokens, totalToolUseCount, totalDurationMs, resolvedModel, or `status:'async_launched'` with agentId and outputFile. Live messages put it in `tool_use_result`; transcripts put it in `toolUseResult` (checked in a real transcript).
- Tauri is 2.13.1 (Cargo.lock). `Window::request_user_attention(Option<tauri::UserAttentionType>)` exists (window/mod.rs l.2070), and `tauri::UserAttentionType` is re-exported (lib.rs l.229). This project's own commands need no capability entries; the current commands work without them.
- `notify-send` is not installed here. `gdbus` is.

# Spec
# Multi-agent support: implementation spec

Priorities: **MUST** = core of the request, **SHOULD** = strongly recommended, **NICE** = optional. Style: dense rows, text labels, no icons, keyboard first, theme variables only.

Coordination: the right-click/drag and image stages also edit `renderTabs`, `renderSide`, `closeTab` and the pane functions. Wherever this spec adds a context-menu entry, it is written as an item list (`taskMenuItems(t, task)`, `laneMenuItems(t, lane)`) to plug into whatever context-menu helper that stage adds (e.g. `ctxMenu(x, y, items)`). The pane generalisation (B3) should land before tab drag-between-panes, or be merged with it.

---
## A. Back end (Rust)

### A1 MUST: claude.rs `Mapper`

**Struct (l.38).** Replace `cur_msg: String` with `cur_msg: HashMap<String, String>`, keyed by parent tool-use id (`""` for the main thread). Parallel subagents streaming at once would otherwise overwrite each other's message id, and the `delta` keys would merge two agents' text into one block.
- `message_start` (l.67): `self.cur_msg.insert(pkey, id)`.
- `content_block_delta` (l.78-79): look up `self.cur_msg[&pkey]`.
- `pkey` = `parent.as_str().unwrap_or("")`.

**`system` arm (l.50).** New subtypes. Every emitted event also gets `"parent": parent`.
- `task_started` → `{"kind":"task","op":"start","task_id","tool_use_id","description","subagent_type","task_type","background":is_backgrounded,"depth":spawn_depth,"parent_task":parent_task_id,"workflow":workflow_name,"ambient": ambient||skip_transcript}`
- `task_progress` → `{"kind":"task","op":"progress","task_id","tool_use_id","description","tokens":usage.total_tokens,"tools":usage.tool_uses,"ms":usage.duration_ms,"last_tool":last_tool_name,"summary"}`
- `task_updated` → `{"kind":"task","op":"update","task_id","patch"}`
- `task_notification` → `{"kind":"task","op":"end","task_id","tool_use_id","status","summary","output_file","tokens","tools","ms"}`, with the last three taken from `usage`.
- `background_tasks_changed` → `{"kind":"tasks","tasks": o["tasks"]}`
- `session_state_changed` → `idle` emits `{"kind":"state","state":"idle"}`; `running` emits `{"kind":"state","state":"running"}`; `requires_action` emits nothing (the permission event covers it).
- `notification` → only when priority is `high` or `immediate`: `{"kind":"note","text":o["text"]}`. NICE.

**New top-level type `tool_progress`** → `{"kind":"tool_progress","id":tool_use_id,"secs":elapsed_time_seconds,"parent":parent_tool_use_id}`. SHOULD.

**`user` arm, `tool_result` emit (l.118).** Add `"meta": agent_meta(o)`, where `fn agent_meta(o:&Value)->Value`:
- takes `o.get("tool_use_result").or(o.get("toolUseResult"))`;
- if it is an object with `agentId` or `status == "async_launched"`, returns `{agentId, agentType, status, totalTokens, totalToolUseCount, totalDurationMs, resolvedModel, outputFile}`;
- otherwise returns Null;
- never forwards `prompt` or `content`, which are large.

There is one such object per message, so attach it only to the block whose `tool_use_id` matches. A user message normally holds one tool_result.

**`user` arm, text.** Skip emitting `user` text when `parent` is not null. Subagent prompts already show in the lane, and replayed subagent transcripts begin with the prompt as a user line.

**`control_request` → `permission` (l.155).** Add `"tool_use_id": r["tool_use_id"], "agent_id": r["agent_id"], "title": r["title"], "description": r["description"]`.

**`control_response` (l.165).**
- `fc-init`: also emit `"agents": r["response"]["agents"]` in the `commands` event.
- If the response is `subtype=="error"` and `request_id=="fc-init"`, return `Some(json!({"type":"control_request","request_id":"fc-init2","request":{"subtype":"initialize"}}))`. This retries without the new fields in case an older CLI rejects them. Treat `fc-init2` the same as `fc-init`.

### A2 MUST: `Claude::start` (claude.rs l.200-247)
- After l.221: `cmd.env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1");`. This makes the CLI report turns it starts on its own, e.g. after a background task finishes, which today arrive while the tab says idle.
- l.246: send `{"subtype":"initialize","forwardSubagentText":true,"agentProgressSummaries":true}`. Use the init request, not the `--forward-subagent-text` flag: an unknown flag makes older CLIs exit.
- With the other options: `if !o.agent.is_empty() { cmd.args(["--agent", &o.agent]); }`

### A3 MUST: backends/mod.rs
- `StartOpts` (l.46): add `#[serde(default)] pub agent: String,` with doc comment "Claude only: --agent".
- `Backend` trait (l.32): add `fn task(&self, _action: &str, _arg: &str) -> Result<(), String> { Err("not supported by this back end".into()) }`.
- Update the doc table (l.1-18) with rows for `task`, `tasks` and `tool_progress`, plus the new `permission` and `tool_result` fields.
- claude.rs `impl Backend`:
  - `fn task(&self, action, arg)`:
    - `"stop"` → `self.control(json!({"subtype":"stop_task","task_id":arg}))`
    - `"background"` → `self.control(if arg.is_empty() { json!({"subtype":"background_tasks"}) } else { json!({"subtype":"background_tasks","tool_use_id":arg}) })`
    - anything else → Err.

### A4 MUST: main.rs new commands
Register all of these in `generate_handler!` (l.301).
- `#[tauri::command] fn task_action(st: State<App>, id: String, action: String, task_id: String) -> Result<(), String> { get(&st,&id)?.task(&action,&task_id) }`
- `#[tauri::command] fn list_agents(cwd: String) -> Vec<Value>`: calls the new `agents::scan(&expand(&cwd))`.
- `#[tauri::command] fn attention(window: tauri::WebviewWindow, title: String, body: String) -> Result<(), String>`:
  - `window.request_user_attention(Some(tauri::UserAttentionType::Informational))`, ignoring errors;
  - then a desktop notification: `notify-send -a feather-code TITLE BODY` if `find_program("", "notify-send", &[])`, otherwise `gdbus call --session --dest org.freedesktop.Notifications --object-path /org/freedesktop/Notifications --method org.freedesktop.Notifications.Notify feather-code 0 '' TITLE BODY '[]' '{}' 8000`;
  - `spawn()` and do not wait;
  - pass TITLE and BODY as separate `arg()`s, never through a shell;
  - no new crate or plugin, no capability change.
- **NICE** `#[tauri::command] fn claude_sessions(program: String) -> Vec<Value>`:
  - runs `claude agents --json` using `claude::locate(&program)`;
  - reads stdout in a thread and kills the child after 5 s;
  - returns the parsed array, or `[]` on any failure.

### A5 MUST: new module `app/src-tauri/src/agents.rs` (add `mod agents;` in main.rs)
- `pub fn scan(cwd: &str) -> Vec<Value>` reads `*.md` (one level, plus one subfolder level) from:
  - `home()/.claude/agents` → `source:"user"`
  - `<dir>/.claude/agents` for `<dir>` = cwd and each parent up to and excluding `$HOME` → `source:"project"`
- `fn front(text:&str) -> HashMap<String,String>`: reads a YAML frontmatter between the leading `---` lines as `key: value`, one line per key, with surrounding quotes stripped. For `description`, take the first line and handle `>`/`|` block scalars by joining the indented lines that follow. Truncate it to 200 characters.
- Output: `{name: front.name or file_stem, description, model, tools, source, path}`.
- Dedupe by name with project winning over user. Sort by name.
- Plugin and built-in agents come from the init `agents` list on the UI side (B6). Do not scan ~/.claude/plugins.

### A6 SHOULD: history.rs replay of subagents
In `replay` (l.93), after the main loop:
- for every `<path without .jsonl>/subagents/agent-*.jsonl`, read the `.meta.json` next to it (`toolUseId`, `agentType`);
- replay its lines with `v["parent_tool_use_id"] = json!(toolUseId)` set before `m.line(...)`, and without the `isSidechain` skip;
- use a fresh `Mapper` per file.

Lanes route by parent id, so their position in the log is right whatever order the events arrive in. Nested subagents work the same way: their meta `toolUseId` points at a tool inside the parent subagent's file. Count these lines in `n`.

---
## B. UI (app/ui/app.js, app.css, index.html)

### B1 MUST: agent lanes (nested, collapsible)
**State.** `newTab` (l.85) gains `lanes: new Map()` (tool_use_id → lane), `tasks: new Map()` (task_id → task), `bg: new Map()` (live background set), `agent: o.agent || ''` and `group: o.group || null`.

**`isAgentTool(name, input)`**: returns `/^(Agent|Task)$/.test(name) && input && typeof input === 'object' && ('prompt' in input || 'subagent_type' in input)`.

**`agentLane(t, ev, parent)`** is called from the `tool` case (l.309) when `isAgentTool`.

Body structure:
```
div.lane.running
  div.head.lh  span.name"Agent"  span.ty(subagent_type||'agent')  span.ds(description)  span.spin  span.lv(live)  span.st(stats)
  div.lb
    div.prompt (input.prompt, collapsed to 3 lines; click toggles .open)
    … child rows
```
- Create it with `row(t, 'tool agent pending', 'agent', body, parent)`. A nested agent therefore lands inside its parent's lane.
- Keep `.name` and `.head` as the first descendants. `updWork` reads `r.querySelector('.name')` and `.head` (l.238 and l.243), so the bubble chip says `Agent ×2` and the live line shows the lane head.
- `lh.onclick` toggles `lane.open`, not `row.open`.
- Store `{id, r, el, lb, ty, ds, lv, st, spin, type, desc, status:'running', bg:!!input.run_in_background, tools:0, tokens:0, ms:0, t0:Date.now(), taskId:null, summary:''}` in `t.lanes`.

**`row()` (l.203).**
- Before the WORK test: `const lane = parent && t.lanes.get(parent); if (lane) { lane.lb.append(r); r._lane = lane; updLane(lane); }`. Else keep today's path.
- Keep the `sub` class only when there is a parent with no known lane, e.g. a subagent started before this tab saw its Agent call.
- Stick-to-bottom logic stays.

**`updLane(l)`.**
- Stats text: `[`${l.tools} tools`, l.tokens && `${(l.tokens/1000).toFixed(1)}k tok`, `${Math.round((l.ms || Date.now()-l.t0)/1000)} s`]`, joined with ` · `.
- Live text: the last `:scope > .row.tool.pending .head` text in `l.lb`, else `l.summary`, else the first line of the result.
- Class on `l.el`: `running` | `bg` | `done` | `err` | `stopped`.
- `spin.hidden = !(running||bg)`.

**Counts.**
- In the `tool` case, when `t.lanes.get(parent)` exists, do `lane.tools++`. Progress events overwrite it with `max(local, ev.tools)`.
- A 1 s interval runs `updLane` on lanes with status running or bg, but only while some exist (start and stop the timer lazily).

**`tool_result` (l.321), when `t.lanes.has(ev.id)`.**
- `meta.status==='async_launched'`: `lane.status='bg'`, `lane.bg=true`, remove `pending` from the row; the lane stays live.
- Otherwise: status is `err` if `is_error`, else `done`.
- Copy tokens, tools and ms from `ev.meta` when present.
- Append `row(t,'text sub-result',lane.type, h('div',{class:'body md',html:md(content)}), ev.id)` so the result renders as Markdown inside the lane.
- Skip the generic `out` text.

**`textBlock` (l.264).** Label is `t.lanes.get(parent)?.type` when there is a parent, else `backendLabel`.

**`task` events.** `onTask(t, ev)` does:
- `start`: `t.tasks.set(id, {...ev, status:'running', t0:Date.now()})`, and link `lane.taskId` via `ev.tool_use_id`.
- `progress`: update tokens, tools, ms, summary and `last_tool` on both the task and its lane.
- `update`: merge `patch`; `patch.status` killed → stopped, failed → err, completed → done.
- `end`: final status, summary, `output_file` and usage; when a lane exists, finish it like tool_result does (the result for a background agent arrives only here). For `task_type` local_bash or monitor with no lane, add a main-log note row: `bg  <description>  completed · <summary>`, with a link to `output_file` (handled by the existing `a[href]` → `open_external`).
- Tasks with `ambient` set are never shown in activity counts.
- Then `renderTabs()`, `renderSide()`, `renderStatus()`.

**`tasks` event.** `t.bg = new Map(ev.tasks.filter(x => !x.ambient).map(x => [x.task_id, x]))`, then re-render.

**Resets.** On `state: 'exited'` (l.384), in `restart` (l.717) and in `ensureStarted`: `t.bg.clear()`, and every lane still running or bg becomes `stopped`. The level is per process.

**`settleWork` (l.254).** Skip pending rows inside live background lanes: `if (!r.closest('.lane.bg')) r.classList.remove('pending')`. Do not settle lanes whose status is `bg`.

**Auto-turns.** At the top of `onEvent`, for `delta`, `block` and `tool` when `!ev.replay && t.state === 'idle'`, call `setState(t, 'running')`. This is the fallback when session-state events are missing.

**`tool_progress`** (SHOULD). Write `Ns` into the tool row's `.arg::after` via `data-secs` on the row.

**Menu items.** Commands "Expand all tool output" and "Collapse all tool output" (l.640-641) also toggle `.lane`. `laneMenuItems(t, lane)`:
- `Stop this agent`: `task_action stop lane.taskId`, enabled when it has a taskId and is live;
- `Send to background`: `task_action background lane.id`, enabled when running and not bg;
- `Copy result`;
- `Open output file` when there is one.

**CSS** (app.css, after l.165). Dense, uses theme variables:
- `.lane{border-left:2px solid var(--outline);margin:1px 0 2px}`
- `.lane .lh{display:flex;gap:8px;align-items:center;white-space:nowrap;cursor:pointer;padding:0 6px}`
- `.lane .ty{color:var(--accent);font-family:var(--mono)}` `.lane .ds{color:var(--text)}` `.lane .lv{color:var(--dim);font-family:var(--mono);font-size:.92em;flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis}` `.lane .st{color:var(--faint);font-size:.86em;flex:none}`
- `.lane .spin` reuses the `.bubble .spin` rule: change the selector to `.bubble .spin, .lane .spin`.
- `.lane .lb{display:none;padding-left:10px}` `.lane.open .lb{display:block}`
- `.lane.bg .st::after{content:" · background"}` `.lane.err .ty{color:var(--bad)}` `.lane.stopped .ty{color:var(--faint)}` `.lane.done{border-left-color:var(--grid)}`
- `.lane .prompt{font-family:var(--mono);font-size:.9em;color:var(--dim);white-space:pre-wrap;max-height:4.2em;overflow:hidden;cursor:pointer}` `.lane .prompt.open{max-height:none}`
- `.row.tool.agent > .lbl{color:var(--accent)}`
- `.caps .lane .ty` uppercase, matching the rule at l.24.

### B2 MUST: running agents and tasks per tab (sidebar and status)
**Helper** `liveTasks(t)`: union of
- `t.bg` values, and
- lanes with status running (foreground) and their task,
deduped by taskId, and excluding ambient tasks.

**`renderSide` (l.518-525).** Under each open-tab item, add one sub-item per live task:
```
h('div',{class:'item task','data-i':i}, h('span',{class:'dot running'}), h('span',{class:'t',text:`${x.subagent_type||x.task_type||'task'}  ${x.description}`}), h('span',{class:'m',text:elapsed}))
```
- Selecting it (it is in `sideItems` for keyboard nav) opens the tab, then opens the bubble and the lane, then `reveal()`s the lane row.
- Its context menu is `taskMenuItems(t,x)`: `Stop` (task_action stop) and `Go to`.
- The tab item's `.m` becomes `claude · 2 bg` when `t.bg.size`.
- CSS: `.item.task{padding-left:34px;color:var(--dim)} .item.task .t{font-size:.92em}`

**`renderTabs` (l.504).**
- Dot class: `t.perms.size ? 'waiting' : t.state === 'running' ? 'running' : t.unread ? 'unread' : t.state`. This stops unread borrowing `waiting`.
- After the title, `h('span',{class:'n',text: String(n)})` when there are live background tasks.
- CSS: `.dot.unread{background:var(--accent);opacity:.6}` `.dot.waiting{animation:pulse 1s ease-in-out infinite}` `.tab .n{color:var(--faint);font-size:.86em}`

**`renderStatus` (l.558).** Append `agents N` (live lanes of the active tab) and `bg M`. Add a new span `#st-tabs` (index.html l.35, before `#st-limits`) showing all tabs: `2 running · 1 waiting`. Clicking it calls `jumpAttention()`.

**Palette command** `Send running work to the background` (g:'agent') → `task_action background ''`. Enabled when the active tab is claude and running.

### B3 SHOULD: more than two panes (grid)
- `MAXP = 4`.
- `splitPane()` replaces `toggleSplit` behaviour for adding a pane. If `panes.length < MAXP`: push an empty pane, then move the active tab there when its pane has more than one tab, otherwise open a new tab there.
- Keep `Ctrl+\` as a toggle: one pane → split; more than one → `mergePanes()`, which concatenates every pane into pane 0 (today's behaviour, generalised).
- New commands:
  - `Add pane` (Ctrl+Alt+\\)
  - `Merge panes`
  - `Focus next pane` (Ctrl+Alt+ArrowRight / Left)
  - `Close pane` (moves its tabs into the neighbouring pane)
- `moveTab(to = (focusPane+1) % panes.length)` (l.698): create pane 1 if there is only one; drop the source pane if it ends up empty.
- `closeTab` (l.116-119): remove every empty pane, keeping at least one, and clamp `focusPane`.
- `render()` (l.475): `host.className = 'n' + panes.length`.
- CSS:
  - `#panes.n3{display:grid;grid-template-columns:repeat(3,minmax(0,1fr))}`
  - `#panes.n4{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));grid-template-rows:repeat(2,minmax(0,1fr))}`
  - `#panes.n4 .pane:nth-child(n+3){border-top:1px solid var(--grid)}`
  - `#panes.n4 .pane:nth-child(odd){border-left:0}`
- Ctrl+1…9 stays per pane.

### B4 SHOULD: broadcast and compare
- **`Compare in parallel…`** (g:'session', menu Session). A palette of presets:
  - `claude + codex`
  - `claude opus + claude sonnet`
  - `claude + codex + claw`
  - `2 × claude`

  It creates tabs with the active tab's cwd and `group:'g'+(++gseq)`, puts each in its own pane (B3; capped at MAXP, extras go into the last pane) and focuses the first.
- **Composer (`buildView` l.138).** When `t.group`, a toggle text button `.field.bc` in `.opts` reads `to all N` / `this tab`. It defaults to on, and its state lives in `t.bcast`.
- **`send()` (l.437).** If `t.group && t.bcast` → `broadcast(t, text)`, which calls `send(x, text)` for every tab with the same group. Send to the others first. Skip a member that is codex and running; mark it with an err row in that tab.
- **Errors.** Refactor `err(e)` to `err(e, t = activeTab())`. `ensureStarted` and `send` pass their `t` (l.420, 427, 440, 447) so failures land in the right tab.
- **Command `Send to every idle tab`** (Ctrl+Shift+Enter in the composer). It sends the message box text to all tabs whose state is new, idle or saved. The hint span shows `sent to N tabs`.
- **After a group turn.** When every member reports `result`, each tab gets a note row: `compare  claude 41.2 s $0.121 · codex 33.0 s`. Use `t.lastTurn = {ms, cost}`, recorded in the `result` case.
- **Tab title.** The tab tooltip says `group of N`. The strip shows the group marker as `.tab .grp` text `=N`, not an icon.

### B5 MUST: attention when any tab needs you
- **`notify(t, msg, urgent)`** (l.402):
  - if `!document.hasFocus()` → `invoke('attention', {title:'feather-code', body:`${tabTitle(t)}: ${msg}`}).catch(()=>{})`, falling back to the web Notification only if that call fails;
  - urgent (permission) requests always mark the tab;
  - `finished` notifications fire only when unfocused, as today.
- **`permission` case (l.331).**
  - When `t.tools.get(ev.tool_use_id)` sits in a lane, or `ev.agent_id` is set, prefix `what` with `[${lane.type}] ` and give `.lbl` the text `allow?` plus a `.who` title.
  - Use `ev.title || ev.description` as the tooltip when present.
  - Call `notify(t, …, true)`.
  - If `t !== activeTab()`, flash `#st-tabs` (CSS `.flash{color:var(--archive)}`) for 3 s.
- **`jumpAttention()`**: picks the next tab (round-robin after the active one) with `perms.size`, else the first unread one. It calls `openTab(x)`, then scrolls the log to the last `.row.perm:not(.done)`.
  - Key: Ctrl+J (add `j: jumpAttention` to `map` at l.862). It is free in this app.
  - Command: `Go to the tab that needs you`.
- **Stale counts.** Answering a permission in a background tab clears its waiting dot through `setState` (already done in `decide`).

### B6 MUST (picker) / SHOULD (cache): agent definitions and `--agent` for a new tab
- **Agent selector.** Add `t.ui.agent = h('select',{class:'field',title:'Agent (claude --agent)'})` to `.opts` after `mode` (l.139). It is shown only when `t.backend==='claude'`; toggle `hidden` in `fillModes` (l.167). Options are `['', 'no agent']` plus `agentChoices(t)`.
- **`refreshAgents(t)`**: async. Calls `invoke('list_agents',{cwd:t.cwd})` and merges in `cfg.agent_cache` (plugin and built-in agents learned from init), deduped by name with file entries winning.
  - Runs on buildView, on `path.onchange` (l.144), on `backend.onchange` and when the select gets focus.
  - Option text is the name. The tooltip is `description · model · source`.
- **On change.** `t.agent = value`. Disabled once `t.sid` exists, like backend and path (l.429-430).
- **`ensureStarted` (l.423).** Add `agent: t.backend==='claude' ? t.agent : ''` to `o`.
- **`commands` case (l.375).**
  - `t.agents = ev.agents || []`.
  - Save to `cfg.agent_cache`, a name → {description, model} map capped at 200 entries, then `saveCfg()` only if it changed.
  - Add `agent_cache: {}` to `DEFAULTS` (l.24).
- **Palette.**
  - `New tab with agent…` (g:'session', menu Session) → a palette of agents (g = source) → `openTab(newTab({backend:'claude', agent:name}))`.
  - `Ask a subagent…` (g:'agent') → a palette of `t.agents` (live list) → puts `Use the ${name} agent to ` into the message box. NICE.
- **Status bar** shows `agent NAME` when set. `tabTitle` stays as it is.

### B7 NICE
- Sidebar section `Elsewhere`. Every 15 s while the sidebar is visible, poll `claude_sessions(cfg.claude_path)`.
  - Mark history items whose `native_id === sessionId` with `.m` = `busy` or `idle` in `--archive` colour.
  - Before `openHistory` resumes such a session, the first send asks in a hint: `running in another window: send again to fork it`.
- Codex and ACP have no subagent concept in their current mappings, so lanes stay Claude-only. Leave ACP `_meta` parent ids for later.
- An `Agents overview` dialog (Ctrl+Shift+A) with one row per tab: dot, title, backend/model, folder, state, cost, ctx, live agents, waiting perms, memory (`mem.sessions[sid]`). Keys: arrows, Enter to open, `i` to interrupt, `s` to stop the selected task. Refresh it on every `renderStatus` while it is open.

---
## C. Config and capabilities
- No change to tauri.conf.json, capabilities/default.json or Cargo.toml for this area. Window attention runs on the Rust side through a custom command, and notifications use `notify-send`/`gdbus` (no plugin).
- Leave the user's uncommitted main.rs and tauri.conf.json changes alone (`create:false` plus building the window in setup). The new commands only extend `generate_handler!`.

## D. Edge cases to handle
- **Parallel subagents.** Streaming deltas need the per-parent `cur_msg` (A1). Two lanes in one bubble are both direct `.row.tool` children, so chips read `Agent ×2`.
- **Background agents** (`run_in_background`):
  - the tool_result returns at once with `async_launched`;
  - the lane stays `bg` and updates after the turn's `result`;
  - `task_notification` finishes it;
  - the CLI may then start a turn on its own: handled by session_state and the auto-running fallback.
- **Agent events before their lane exists.** Happens on resume or with a missing tool event: fall back to the `sub` indent, and keep tasks in `t.tasks` and the sidebar.
- **Nested agents** (`spawn_depth > 1`): lanes nest naturally because routing is by parent id.
- **Process exit or restart.** Clear `t.bg` and mark live lanes `stopped`. A `stop_task` on a stale id returns a control error and shows as an error row. It is harmless.
- **Replay.** `permission` and `result` are ignored during replay (already). `task` events are not in transcripts. Lanes come from A6 plus `toolUseResult` metadata.
- **Older CLI.** If initialize with the new fields fails, retry it without them (A1). The unknown env var is ignored. `--agent` is only passed when chosen.
- **Broadcast.** Codex refuses a second message while running. Failures must go to the right tab (`err(e,t)`). Permission prompts in several tabs at once are handled by Ctrl+J cycling.
- **Agent names.** They may contain `:` (plugin agents). Pass them as one argv element. `splitArgs` is not involved.
- **Performance.** Cap lane result text at 60000 characters, like tool output (l.328). The lane timer runs only while live lanes exist.

# Files
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/claude.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/backends/mod.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/history.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/agents.rs (new)
/home/mgil/Develop/feather-code/app/ui/app.js
/home/mgil/Develop/feather-code/app/ui/app.css
/home/mgil/Develop/feather-code/app/ui/index.html
/home/mgil/Develop/feather-code/README.md

# Risks
- Not checked against a live run: whether CLI 2.1.353 in stream-json mode sends subagent tool_use messages without `forwardSubagentText`, and whether the init field is honoured the same way as the `--forward-subagent-text` flag. I did not start a real model session. Verify with `feather-code --probe claude "use the Explore agent to list files"`, setting `forwardSubagentText` in the init.
- `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS` is undocumented. I found the name in the binary, but its exact value format ("1") is assumed.
- The `--agent` flag exists, but how it combines with `--resume` (does a resumed session keep or switch its agent) is untested.
- The `task_*` and `background_tasks_changed` schemas come from SDK typings 0.3.306, not from this exact CLI build. Field names could differ slightly, so map defensively with `unwrap_or` and Null.
- The web Notification API in WebKitGTK/wry probably does nothing, so the desktop notification has to come from `notify-send`/`gdbus`. On COSMIC (this machine), `request_user_attention` may be ignored.
- The other stages (right-click/drag, images) edit the same functions: renderTabs, renderSide, closeTab, the pane code and `row()`. Merge carefully. The multi-pane grid (B3) and tab drag-between-panes should share one pane model.
- `err()` writes to the active tab rather than the failing one. Broadcast makes this visible, so fix it as part of B4.
- Replaying subagent transcripts (A6) can make large sessions slower to open. Consider replaying subagents only when a lane is expanded, through a `load_subagent(path, tool_use_id, sid)` command.