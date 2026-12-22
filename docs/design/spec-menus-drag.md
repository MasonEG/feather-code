> Historical: this describes the retired Tauri app (`app/`), not the current FLTK front end.

# Existing code
This list covers what already exists so nobody rebuilds it. All of it was checked against the working tree, including the user's uncommitted edits: themes-extra import, reveal(), the .hl span in folder headings, and the main window built in setup().

UI (app/ui/app.js, 921 lines):
- The tab model lives in `tabs` (Map), `bySid` and `panes` (`[{tabs:[ids], active, strip}]`), at app.js:72-78. The code assumes at most 2 panes: moveTab uses `1 - focusPane`, and toggleSplit pushes or splices index 1.
- newTab(o) at app.js:80-91 takes backend, cwd, model, mode, resume, title and historyPath.
- tabTitle at :94. openTab(t, pane) at :96-102 only focuses a tab that is already open somewhere; it does not move it.
- closeTab(id) at :104-122 removes empty panes and always keeps one tab open.
- buildView(t) at :127-165.
- openHistory(item) at :457-472 de-duplicates by nativeId and always opens in focusPane. It replays through load_history with a temporary sid `h<tabid>` and a 400 ms timer.
- render() at :475-494 rebuilds every pane DOM. Line 480 has a capture-phase mousedown on each pane that sets focusPane and calls render() when focus changes. renderTabs() at :496-508 replaces strip children: click activates, middle-click (onauxclick button 1) closes, and there is an × button and a + button.
- renderSide() at :510-547 draws:
  - an "Open" heading plus live-tab items;
  - folder groups keyed by `it.cwd`, in history mtime order;
  - `.heading.fold` headings that toggle `cfg.side_folds[dir]` (default closed);
  - at most 25 items per folder (50 while filtering).
  - `sideItems[]` holds `{open}` for keyboard navigation and `data-i`. No element carries an id of its tab, session or folder.
- Both renderTabs and renderSide run again on every setState (:395-400), so they re-run during streaming. Any drag or drop-indicator DOM inside strips or the sidebar is wiped mid-drag.
- overlay(el, dim) and closeOverlay() at :581-588. closeOverlay re-focuses the active textarea.
- palette() at :591-617 has keyboard navigation (arrows, Enter, Esc) and uses `reveal()` at :192.
- COMMANDS at :620-647 already include "Copy session id" (navigator.clipboard.writeText), "Move tab to the other pane", "Split view", "Restart the agent" and "Close tab".
- MENUS and openMenu(btn) at :727-747 draw a `.dropdown` in #overlay. There is no keyboard navigation, it is not clamped to the viewport, and it closes only on an outside mousedown.
- toggleSplit at :685-697, moveTab at :698-709, cycle at :710-716, restart(t) at :717-725.
- Global keydown at :845-872 returns early whenever #overlay is visible. Filter keys at :874-881 handle arrows, Enter and Esc over sideItems.
- The #splitter mouse-drag at :892-896 is the existing mouse-drag pattern.
- There is no contextmenu, draggable, dragstart or pointer-drag code anywhere in the UI.
- cfg DEFAULTS at :24-29 hold `side_folds` and nothing else for sidebar state. saveCfg is debounced to write_config.

CSS (app/ui/app.css):
- .heading/.fold :74-86, .item :87-95, .pane/.tabs/.tab :97-111, #overlay :198-199, .pal :200-208.
- .dropdown/.opt/.sep :209-214: the style the context menu should reuse.

Rust (app/src-tauri/src/main.rs):
- open_external(target) at :199-209 already runs `xdg-open` on any existing absolute path, folders included. So "Reveal folder" can already use invoke('open_external', {target: dir}). Caveats: it splits on ':', so paths containing ':' break, and the spawned child is never waited on, so it lingers as a zombie.
- history.rs list() returns `{backend, path, native_id, cwd, title, mtime, size}`; path is the absolute .jsonl. peek() already honours Claude's `custom-title` records.
- There are no trash, reveal-item or rename commands.

Tauri:
- tauri 2.13.1, tauri-runtime-wry 2.14.0, wry 0.58.2 (Cargo.lock).
- `withGlobalTauri: true`, so `window.__TAURI__.webview.getCurrentWebview().onDragDropEvent` is available (confirmed in tauri-2.13.1/scripts/bundle.global.js).
- capabilities/default.json has core:default, which includes core:event:default and is enough for drag-drop listeners.
- tauri.conf.json does not set `dragDropEnabled`, so it defaults to true (tauri-utils config.rs:2343/2808). main.rs:296-298 builds the window with WebviewWindowBuilder::from_config, so the config value applies.
- How the native drop handler behaves on Linux (wry-0.58.2/src/webkitgtk/drag_drop.rs:73-133):
  - It only engages when GTK delivers `text/uri-list` data (info==2).
  - Its drag-motion callback always returns false, so it does not block DOM dragover.
  - On drop, if uri-list paths were stored, it calls drop_finish. tauri-runtime-wry lib.rs:4569-4603 returns true from the handler, so WebKit never delivers the DOM `drop` event for OS file drops, or for any internal HTML5 drag whose payload WebKit exposes as uri-list (dragging an <a> or <img> does).
  - Positions are GTK widget coordinates: logical pixels, which equal CSS clientX/Y because the page fills the webview. They are wrapped as "PhysicalPosition" with no scaling, so do not divide by devicePixelRatio on Linux.
  - On drop, tauri also adds the dropped paths to the asset/fs scope (tauri manager/window.rs:239-247). That is useful for the thumbnail work.

# Spec
# Context menus and drag reordering for the sidebar and tabs: implementation spec

## 0. Decisions
1. **Internal drags use pointer events, not HTML5 DnD.** Keep `dragDropEnabled` at its default (true), so the attachments agent gets native OS file drops through `getCurrentWebview().onDragDropEvent`. On WebKitGTK, HTML5 DnD for internal items runs through GTK DnD, which causes three problems:
   - Any payload WebKit turns into `text/uri-list` (anchors, images) is swallowed by wry's handler: no DOM `drop`, and a bogus `tauri://drag-drop` fires.
   - Drag images are flaky with compositing turned off (`WEBKIT_DISABLE_COMPOSITING_MODE=1`).
   - The handler would get tangled up with the file-drop feature.

   Pointer drags never touch GTK DnD, so the two features cannot conflict.
2. Mark every draggable app element `draggable="false"`, give it CSS `-webkit-user-drag: none`, and add a `dragstart` preventDefault guard on `#app`. This stops a tab, sidebar row or thumbnail from starting a native drag that wry would mistake for a file drop. The guard is `document.addEventListener('dragstart', e => { if (e.target.closest?.('.tab, .item, .heading, .thumb')) e.preventDefault(); })`. The thumbnail owner should keep `.thumb` in that selector.
3. Build **one** menu component, `ctxMenu()`, and port `openMenu()` (the menubar menus) onto it so both behave the same.
4. Stay at a maximum of 2 panes, as the rest of the code assumes. All placement logic goes through one new function, `placeTab()`.
5. Drag state lives in a module-level object and hit-testing reads live geometry (`elementFromPoint` plus `data-*` attributes). Indicators are a single fixed-position `#dropmark` element outside the strips and sidebar, so the frequent `renderTabs()`/`renderSide()` calls during streaming cannot destroy them.

## 1. Config additions (app.js DEFAULTS, line 24-29)
Add:
```js
side_titles: {},      // native_id -> custom title (history rename; also applied to live tabs with that nativeId)
side_pins: [],        // native_ids pinned, in order
dir_pins: [],         // folder paths pinned (sorted first)
dir_order: [],        // folder paths in user order (drag-reordered); folders not listed follow, by recency
```
- Merging stays shallow, as today (`{...DEFAULTS, ...JSON.parse(...)}`).
- Always treat these as arrays or objects defensively, for example `cfg.side_pins ||= []`, in case an old config holds null.

## 2. Reusable context menu
### JS (new section after `openMenu`, app.js ~727)
```js
/** items: [{t, k?, run, disabled?, check?: bool, danger?: bool, sub?: items}] | '-'.
 *  at: {x, y} (client px) or an Element (menu opens under it). Returns the close fn. */
function ctxMenu(items, at, { onClose } = {}) { ... }
```
**Behaviour**
- Build `h('div', {class:'dropdown ctx', tabindex:'-1', role:'menu'})`. Each entry becomes `.opt` (role menuitem, `data-i`), or `.sep` for '-'. Disabled entries get `.opt.disabled` and are skipped by the keyboard.
- Mount it through `overlay(dd)` but replace `o.onmousedown`: a mousedown on `#overlay` outside the menu closes it, and so does a `contextmenu` on the overlay. When the user right-clicks elsewhere, close the menu and **re-dispatch**: call `document.elementFromPoint(e.clientX, e.clientY)` after hiding the overlay, then dispatch a new `MouseEvent('contextmenu', {clientX, clientY, bubbles:true})` on it, so a right-click on another row moves the menu, as native menus do.
- **Positioning:** measure after mounting with `dd.getBoundingClientRect()`.
  - `x = min(at.x, innerWidth - w - 4)`; if `at.y + h > innerHeight - 4`, use `y = max(4, at.y - h)`.
  - For Element anchors: `x = r.left`, `y = r.bottom + 2`, flipping above when needed.
  - Set `max-height: calc(100vh - 8px); overflow-y: auto`.
- **Keyboard:** handle keys on `dd`, which is focused on open.
  - ArrowDown/ArrowUp move a `.sel` class and wrap, skipping separators and disabled entries. Home/End jump to the ends.
  - Enter/Space run the selected entry. Esc closes.
  - Typing a letter selects the next entry whose text starts with it.
  - ArrowRight opens `sub` if there is one; ArrowLeft or Esc in a submenu returns to the parent. Submenus are optional; the spec only needs them for "Move to pane".
  - Call `e.stopPropagation()` so the document keydown handler (app.js:845) never sees the keys.
  - Hover sets `.sel`, which replaces the CSS `:hover` rule, so mouse and keyboard share one highlight.
- **Closing:**
  - `blur` on window: `addEventListener('blur', close, {once:true})`.
  - `wheel` on the overlay: the overlay covers the lists, so a scroll attempt arrives here.
  - `resize`.
  - Picking an entry: close **first**, then `run()`, so `closeOverlay()` focusing the textarea does not undo focus that run() sets (a rename input, for example).
  - `onClose()` fires on every close path; openMenu uses it to drop `btn.classList.remove('open')`.
- `closeOverlay()` focuses the active textarea. That is fine for most entries, but rename sets focus after close, inside run().

**Port openMenu (app.js:734-747):** map `MENUS[btn.dataset.menu]` names to `{t, k, run}` from COMMANDS, then call `ctxMenu(items, btn, {onClose: () => btn.classList.remove('open')})`. That fixes the current lack of keyboard navigation and viewport clamping. Optional: Left/Right inside a menubar menu could switch to the neighbouring menu.

**Where the event handler attaches:** one delegated listener, `document.addEventListener('contextmenu', onContext)`:
```js
function onContext(e) {
  const el = e.target.closest('.tab[data-tab], #side-list .item, #side-list .heading[data-dir], .tabs');
  if (!el) return;                 // leave textareas/inputs/transcript text alone (native copy/paste menu)
  e.preventDefault();
  const items = menuFor(el);       // dispatch on dataset
  if (items) ctxMenu(items, { x: e.clientX, y: e.clientY });
}
```
- An empty area of `.tabs` gets "New tab", "New tab in this folder", "Split view"/"Unsplit" and "Close all in this pane".
- **Keyboard opening.** Add `ContextMenu` / `Shift+F10` in two places:
  1. In the `#filter` keydown (app.js:875): when `sideSel >= 0`, open `sideItems[sideSel].menu()` anchored to `$('#side-list .sel')`.
  2. In the global keydown (non-mod branch, app.js:858) when focus is **not** in a text field with a value: open the active tab's menu, anchored to `panes[focusPane].strip.querySelector('.tab.active')`.
- Also add Ctrl+Shift+F10, or a palette command "Tab actions…", which opens the tab menu as a palette for discoverability.

### CSS (after app.css:214)
```css
.dropdown.ctx { min-width: 200px; max-height: calc(100vh - 8px); overflow-y: auto; outline: none; }
.dropdown .opt.sel { background: var(--sel_bg); color: var(--sel_fg); } .dropdown .opt.sel .k { color: inherit; }
.dropdown .opt.disabled { color: var(--faint); cursor: default; } .dropdown .opt.disabled:hover { background: none; color: var(--faint); }
.dropdown .opt.danger .t { color: var(--bad); } .dropdown .opt.danger.sel .t { color: inherit; }
.dropdown .opt .ck { width: 1em; flex: none; }      /* ✓ column for check items (Pin) */
.dropdown .opt.has-sub::after { content: "›"; color: var(--faint); }
```
- Change `.dropdown .opt:hover` to `.sel`, managed by JS, so keyboard and mouse share one highlight.
- Text only, no icons; use `✓` as a check glyph only where a check entry needs it.

## 3. Small shared helpers (new, near `escH`, app.js ~198)
```js
const copy = (s) => navigator.clipboard.writeText(s || '').then(() => toast(`copied ${s.length > 40 ? s.slice(0,40)+'…' : s}`)).catch(err);
function toast(text, ms = 1600)   // a #toast element (fixed, bottom-right above #status); optional, or reuse #st-left
function askText(title, initial, { placeholder } = {}) -> Promise<string|null>
  // A .pal-styled box with one input. Enter resolves the value, Esc/outside resolves null. Uses overlay().
  // Do not use window.prompt(): it is not reliable in Tauri/WebKitGTK.
function confirmBox(title, body, okLabel = 'OK', { danger } = {}) -> Promise<boolean>
  // A .dialog with two .btn; Enter confirms, Esc cancels; the danger button uses .btn.primary with a --bad background.
const histTitle = (it) => cfg.side_titles[it.native_id] || it.title || it.native_id;
```
**Inline tab rename (preferred over askText for tabs):**
- On "Rename", swap the tab's `.t` for `<input class="field tabedit">` holding the current title.
- Enter commits: `t.title = v; if (t.nativeId) cfg.side_titles[t.nativeId] = v; saveCfg()`. Esc cancels; blur commits.
- Set `renaming = t.id` while editing and make `renderTabs()` leave that tab's element alone, or simply re-insert the input. Otherwise the next state event (`setState` → `renderTabs`) destroys the input mid-typing. Simplest approach: `renderTabs` checks `if (renaming === id) return existingEl`.
- `askText` is used for sidebar rename, since the sidebar re-renders too.

## 4. Pane and tab placement (replaces ad-hoc splicing)
### New function `placeTab(id, toPane, index = Infinity)` (put it after `moveTab`, app.js ~709)
- Remove `id` from whichever pane holds it. If that pane's `active === id`, set its active to its neighbour.
- If `toPane === panes.length` and `panes.length < 2`, push a new pane `{tabs:[], active:null}`. That push is the "split" action.
- Insert at `Math.min(index, panes[toPane].tabs.length)`. Set that pane's active to `id` and `focusPane = toPane`.
- Collapse empty panes. Panes are removed **after** insertion and the target index adjusted; use the same rule as closeTab (app.js:116-119), but set `focusPane = panes.findIndex(p => p.tabs.includes(id))`.
- Call `render()`.
- Rewrite `moveTab()` as `placeTab(t.id, panes.length === 1 ? 1 : 1 - focusPane)`. Leave toggleSplit alone, but it may reuse placeTab.
- `openTab(t, pane)`: leave as is. Callers that need to move a tab call placeTab.

### `openHistory(item, pane = focusPane, { fork } = {})` (change at app.js:457)
- When the session is already open, `placeTab(t.id, pane)` if `pane !== currentPane(t)`; otherwise keep focusing it.
- Creation passes `title: histTitle(item)`.
- `fork`: always make a new tab even if one is open, with `t.fork = true` (see §7).
- Add `const paneOf = (id) => panes.findIndex(p => p.tabs.includes(id));`.

## 5. Tab menu (`tabMenu(t)` returns items)
| Entry | Action |
|---|---|
| Rename… | inline rename (§3) |
| New tab in this folder | `placeTab(newTab({backend:t.backend, cwd:t.cwd, model:t.model, mode:t.mode}).id, paneOf(t.id), idx+1)` (newTab already calls buildView; `tabs.set` happens inside newTab) |
| Fork conversation (claude, only when `t.nativeId`) | new tab with `resume:t.nativeId, fork:true`, replay the transcript via `load_history` when `t.historyPath` is set, or find it in `history` by native_id; see §7 |
| Move to other pane / Split right | `placeTab(t.id, panes.length === 1 ? 1 : 1 - paneOf(t.id))`; label "Split right" when there is one pane; disabled when it is the only tab in a 1-pane layout? No: splitting with one tab is allowed, and placeTab handles it (pane 0 empties, then the new pane collapses back, so effectively a no-op). Disable it when `panes.length === 1 && panes[0].tabs.length === 1`. |
| Restart the agent | `restart(t)`; disabled when `!t.sid` |
| Interrupt | disabled unless running or waiting |
| - | |
| Copy session id | `copy(t.nativeId)`; disabled when empty |
| Copy folder path | `copy(t.cwd)` |
| Reveal folder | `invoke('reveal_path', {path: t.cwd})` (§8) |
| Reveal transcript | when `t.historyPath`, or a Claude tab with nativeId: compute `~/.claude/projects/<cwd with / and . replaced by ->/<id>.jsonl`, or better, look it up in `history` by native_id; disabled when unknown |
| - | |
| Close | `closeTab(id)` |
| Close others | close every other id in **this pane** |
| Close to the right | ids after the index in this pane |
| Close all in this pane | |

- Close-many must confirm if any of the tabs being closed is `running` or `waiting`: "2 agents are still working. Close them?".
- Iterate over a **copy** of the id array, because closeTab mutates panes and may delete or collapse the pane.
- Add COMMANDS entries for discoverability: "Rename tab…", "Close other tabs", "Close tabs to the right", "Copy folder path", "Reveal folder", "Fork conversation". Add them to MENUS.session too.

## 6. Sidebar menus
Give the rows identity in `renderSide()` (app.js:510-547):
- Open items: `'data-tab': t.id`.
- History items: `'data-sid': it.native_id`.
- Folder headings: `'data-dir': dir`.
- Extend `sideItems.push({open, menu: () => ...})` for keyboard access.
- Keep `const histById = new Map(history.map(i => [i.native_id, i]))`, rebuilt in loadHistory.

**Open-session item menu:** same as `tabMenu(t)`, plus "Open in other pane" (`placeTab(t.id, other)`).

**History item menu (`histMenu(it)`)**

| Entry | Action |
|---|---|
| Open | `openHistory(it)` |
| Open in other pane / Open in split | `openHistory(it, panes.length === 1 ? 1 : 1 - focusPane)`. The pane is created when needed: openHistory → newTab → `placeTab(id, toPane)` instead of `openTab`. |
| Fork conversation | `openHistory(it, focusPane, {fork:true})` |
| Rename… | `askText('Rename session', histTitle(it))`; empty string deletes `cfg.side_titles[id]`; also update the live tab title if open |
| Pin / Unpin (check) | toggle `it.native_id` in `cfg.side_pins` |
| - | |
| Copy session id / Copy folder path / Copy resume command | `copy(it.native_id)`, `copy(it.cwd)`, ``copy(`cd ${shq(it.cwd)} && claude --resume ${it.native_id}`)`` |
| Reveal transcript | `invoke('reveal_path', {path: it.path})` (selects the file in the file manager) |
| - | |
| Move to Trash… (danger) | `confirmBox('Move this session to the Trash?', `${histTitle(it)}\n${it.path}`, 'Move to Trash', {danger:true})`, then `invoke('trash_session', {path: it.path})`, then drop it from `history` and from `side_pins`/`side_titles`, then `renderSide()` |

- Disable "Move to Trash" when a tab with that nativeId has a live `sid`; its title text says "close the tab first".
- If a tab is open without a sid, also clear `t.historyPath`.

**Folder heading menu (`dirMenu(dir, items)`)**

| Entry | Action |
|---|---|
| New session here | `openTab(newTab({cwd: dir}))` |
| New session here in other pane | `placeTab(newTab({cwd:dir}).id, other)` |
| Open latest | `openHistory(items[0])` |
| Pin folder / Unpin folder | toggle in `cfg.dir_pins` |
| Collapse all / Expand all | set `cfg.side_folds[d] = true/false` for every dir in the current grouping |
| Show more (when more than 25 items) | `cfg.side_more[dir] = true` (optional), raising the per-folder limit |
| - | |
| Copy folder path / Reveal folder | |
| Move up / Move down | the keyboard alternative to dragging; edits `cfg.dir_order` |
| Reset folder order | `cfg.dir_order = []` |

**Menu on the "Open" heading:** "Close all tabs" (with confirm), "New tab".

### Grouping, pinning and ordering in renderSide
After building `groups` (app.js:526-532):
1. **Pinned section.** Build `pinned = cfg.side_pins.map(id => histById.get(id)).filter(Boolean).filter(matchFn)`. If it is non-empty, push `heading 'Pinned'` (same style as the "Open" heading, with `data-heading="pinned"`) and then the items, which keep their folder name as `.m` text instead of `ago`. Pinned items are **also** left in their folder; they are simply duplicated. Stale pinned ids (transcript gone) are dropped from cfg on loadHistory.
2. **Folder order.** Sort `[...groups]` by:
   - pinned dirs first (`dir_pins` index);
   - then by `dir_order` index for listed dirs;
   - then unlisted dirs by recency, which is today's insertion order.

   While a filter query is active, the same order applies.
3. History item text uses `histTitle(it)`. The filter `match()` must also check the custom title.
4. A pinned folder heading gets class `pinned` (CSS: `.heading.fold.pinned .hl::after { content: " ·pinned"; color: var(--faint); }`, or a small `.pin` text badge). No icons.

## 7. Fork (Claude only)
- `ensureStarted` (app.js:409-433): `if (t.fork && t.backend === 'claude' && t.resume) o.extra_args = [...o.extra_args, '--fork-session'];` and after a successful start set `t.fork = false`.
- No Rust change: claude.rs:211 already passes `--resume`, and extra_args are appended.
- The new native id arrives in `init` and overwrites `t.nativeId` (app.js:295).
- The tab title is `'fork: ' + title`.
- Codex and ACP: hide the entry.

## 8. New Rust commands (main.rs; register in generate_handler! at :301-304)
```rust
/// Shows a file selected in the file manager (FileManager1 D-Bus), or opens a folder. Falls back to xdg-open on the folder.
#[tauri::command]
fn reveal_path(path: String) -> Result<(), String>
```
- `let p = PathBuf::from(expand(&path)); if !p.exists() { Err }`.
- **Folder:** `xdg-open <dir>`.
- **File:** try `gdbus call --session --dest org.freedesktop.FileManager1 --object-path /org/freedesktop/FileManager1 --method org.freedesktop.FileManager1.ShowItems "['file://<percent-encoded>']" ""`.
  - Percent-encode bytes outside `[A-Za-z0-9/._~-]`.
  - If gdbus fails to spawn or exits non-zero, use `xdg-open parent`.
- Run everything through a helper `fn spawn_detached(cmd: Command)` that starts a thread doing `child.wait()`. This avoids zombies; reuse it in open_external.
- No shell, arguments only.

```rust
/// Moves a Claude Code transcript (and its sibling <id>/ folder of subagent/tool files, if any) to the freedesktop Trash.
#[tauri::command]
fn trash_session(path: String) -> Result<(), String>
```
- **Safety:** canonicalize, then require that the path is inside `home()/.claude/projects/`, has extension `jsonl`, is a regular file, and its parent's parent is `projects`. Otherwise return Err. The UI must never be able to trash an arbitrary path.
- **Mechanism:** first try `gio trash <file> [<dir>]` (Command, status checked). This handles per-volume trash. Fallback is the spec implementation in a new `sys.rs` fn `trash(p: &Path) -> io::Result<()>`:
  - `$XDG_DATA_HOME/Trash` (default `~/.local/share/Trash`).
  - Create `files/` and `info/`.
  - Pick a unique name (`name`, `name.2`, …).
  - Write `info/<name>.trashinfo` containing `[Trash Info]\nPath=<percent-encoded abs path>\nDeletionDate=YYYY-MM-DDThh:mm:ss`. Local time needs no chrono: compute it from SystemTime as UTC, which the spec tolerates, or use `date +%FT%T`.
  - Then `fs::rename`. On EXDEV, return Err ("can't trash across filesystems") rather than copying.
- **Sibling folder:** `path.with_extension("")` (the `<id>/` folder seen in `~/.claude/projects/*/<uuid>/`). Trash it too when it is a directory.
- No new crates are needed. The `trash` crate would be an alternative (it adds ~10 deps); not recommended, because memory and size are the project's focus.

Optional, not required: `fn rename_session(path, title)`, which appends `{"type":"custom-title","customTitle":title,"sessionId":id}` to the transcript so Claude Code's own `/resume` list shows the rename. history.rs peek() already reads that record type.
- Do **not** do this while the session is live.
- Default to cfg-only (`side_titles`) as the task asks. This is an "also write to the transcript" follow-up.

**Capabilities and config:**
- No changes are needed in tauri.conf.json or capabilities/default.json for this area. The commands are app commands, which are allowed without ACL entries in Tauri 2 apps with no plugins.
- Keep `dragDropEnabled` unset (true).
- No Cargo features are needed. The `protocol-asset` feature and `assetProtocol` config belong to the thumbnails agent.

## 9. Pointer-based drag and drop
### State and engine (new section, app.js after the render functions, ~556)
```js
let drag = null;   // { kind: 'tab'|'hist'|'live'|'dir', id, x0, y0, started, ghost, target }
function dragArm(e, kind, id, label)    // called from pointerdown on tabs/items/headings
function dragMove(e)                     // window pointermove
function dragEnd(e)                      // window pointerup / pointercancel; Esc keydown cancels
function dropTarget(x, y, kind)          // -> {type:'strip', pane, index, rect} | {type:'pane', pane, side:'center'|'right'|'left', rect}
                                         //  | {type:'dir', before: dir|null, rect} | null
function showMark(tgt)                   // positions #dropmark (fixed div) or hides it
```
**Arming**
- On `pointerdown` with `button === 0` on `.tab[data-tab]` (not on `.x`), `#side-list .item[data-tab|data-sid]` or `.heading.fold[data-dir]`, record x0/y0.
- Do **not** preventDefault, or click and focus break.
- Add `pointermove`, `pointerup` and `pointercancel` listeners on **window**, not on the element: render() can replace the element (pane mousedown → render at app.js:480, and streaming setState). For the same reason, do not use `setPointerCapture` on the row element. If capture is wanted for leaving the window, call it on `document.documentElement`.

**Starting**
- The drag starts after the pointer moves more than 5 px.
- Create the ghost: `h('div', {class:'dragghost', text: label})`, appended to body (fixed, pointer-events:none).
- Set `document.body.classList.add('dragging')`, which sets `user-select:none` and the grabbing cursor, and clear any text selection: `getSelection().removeAllRanges()`.

**Moving**
- Move the ghost to x+12, y+8.
- Compute `tgt = dropTarget(e.clientX, e.clientY, drag.kind)` and call `showMark(tgt)`.
- Auto-scroll: within 24 px of an edge of `#side-list`, or of a `.tabs` strip horizontally, scroll by 8 px per move, or with a rAF loop while held.

**Ending**
- If started, apply the drop and set `suppressClick = true` until the next tick. Add a capture-phase `click` listener on document that swallows one click when `suppressClick` is set, so the tab does not activate and the folder does not toggle after a drop.
- Tear down the ghost, the mark and the class.
- If not started, do nothing and let the normal click run.

**Cancelling:** Esc during a drag (keydown capture listener that checks `drag?.started`), window `blur` and `pointercancel` all cancel.

**Hit-testing (`dropTarget`)** uses `document.elementFromPoint` with the ghost set to pointer-events:none.
- Over a `.tabs` strip of pane `pi`, which is identified by `data-pane` set in render():
  - index = number of `.tab` elements whose midpoint is left of x;
  - result `{type:'strip', pane: pi, index}`;
  - the mark is a 2 px vertical bar at the boundary, using the strip's rect for height.
- Over a pane's `.view` area:
  - if `panes.length === 1` and x is in the right 35 % of the pane, the result is `{type:'pane', pane:1, side:'right'}`, which means split. The mark is a translucent rectangle over the right half.
  - Left 35 % is optional: insert a new pane at 0, which needs `panes.unshift`. With max 2 panes, keep only right-split, or support left-split by unshifting and adjusting focusPane.
  - otherwise `{type:'pane', pane: pi, side:'center'}`, which appends to that pane. The mark outlines the pane.
- Over `#side-list` while dragging a **dir**: the target is the nearest `.heading.fold` boundary by midpoint, giving `{type:'dir', before}`. The mark is a 2 px horizontal bar.
- Over `#side-list` while dragging a tab: return null. Optional: dropping a tab on a folder heading could open a new tab there. Not needed.

**Applying, by kind**
- `tab` → strip: `placeTab(id, pane, index)`. When reordering within the same pane, adjust the index if the source index is below the target (`if (sameP && from < index) index--`).
- `tab` → pane center: `placeTab(id, pane)`.
- `tab` → split: `placeTab(id, 1)`. If the tab is the only one in pane 0, the result is a no-op, so do not show the split mark in that case.
- `live` (sidebar open item) behaves the same as `tab`.
- `hist` (sidebar saved session) → strip/pane/split: `openHistory(it, pane)` followed by `placeTab(newId, pane, index)`. Have openHistory return the tab: `return t`.
- `dir` → `{before}`: rebuild `cfg.dir_order` from the **currently displayed** folder order (all group keys, so unlisted dirs get fixed positions), move the dragged dir before `before` (or to the end), then `saveCfg(); renderSide()`. Pinned and unpinned dirs stay in separate blocks; if a drag crosses the block boundary, clamp it into its own block.

**Interaction with the pane focus mousedown (app.js:480).** A pointerdown on a tab in the non-focused pane triggers render() before the drag arms. Attach the pointerdown listener with delegation on `#panes`/`#side-list` (capture), reading `data-tab` from `e.target.closest('.tab')`, so the arm records the **id**, which survives the element rebuild. Never store element references.

**Interaction with native file drop (attachments agent).** Pointer drags generate no GTK drag, so `tauri://drag-*` events never fire for them. If that agent's handler also wants to show a drop overlay on panes, it should use the same `dropTarget(x, y, 'file')` hit-test with the Tauri position as-is: on Linux it is already logical/CSS px, so do not divide by devicePixelRatio. On another OS, divide by devicePixelRatio; branch on `navigator.platform`. Suggest that both features share `showMark`.

### render() and renderTabs() changes
- `render()` (app.js:479): add `'data-pane': i` to `.pane`, and set `strip.dataset.pane = i`.
- `renderTabs()` (app.js:501): add `'data-tab': id`, `draggable: 'false'` and `oncontextmenu` (or rely on the delegated listener).
  - Keep `onclick`, but have it check `suppressClick`; the global capture swallower covers this.
  - Add a dblclick on the tab: `rename`, the standard behaviour.
  - Add a dblclick on the empty strip area: new tab (`e.target === strip`).
- Do not re-render the strip during an active tab drag? Not needed, because the mark lives outside the strips. Do keep `renaming` handling (§3).

### CSS (append to app.css)
```css
.tab, .item, .heading.fold { -webkit-user-drag: none; }
body.dragging, body.dragging * { cursor: grabbing !important; user-select: none !important; -webkit-user-select: none !important; }
.dragghost { position: fixed; z-index: 20; pointer-events: none; background: var(--menu); color: var(--menu_fg); border: 1px solid var(--accent);
             border-radius: var(--radius); padding: 0 8px; height: var(--row); line-height: var(--row); white-space: nowrap; max-width: 260px;
             overflow: hidden; text-overflow: ellipsis; box-shadow: 0 4px 14px rgb(0 0 0 / .35); opacity: .92; }
#dropmark { position: fixed; z-index: 19; pointer-events: none; display: none; }
#dropmark.bar { display: block; background: var(--accent); }                       /* 2px insertion bar (tabs: vertical, folders: horizontal) */
#dropmark.zone { display: block; background: color-mix(in srgb, var(--accent_bg) 22%, transparent); border: 2px solid var(--accent); border-radius: var(--radius); }
.tab.dragsrc, .item.dragsrc, .heading.dragsrc { opacity: .45; }                     /* re-applied in renderTabs/renderSide when drag?.id matches */
.tabedit { height: calc(var(--barh) - 8px); width: 14em; font-size: .95em; }
.heading.fold.pinned .hl { font-style: normal; } .heading .pin { color: var(--faint); font-weight: 400; }
```
- index.html: add `<div id="dropmark"></div>` and, if a toast is used, `<div id="toast" hidden></div>` before `#overlay`. CSS for the toast: fixed, bottom `calc(var(--sth) + 6px)`, right 10px, `.dropdown` colours.

## 10. Edge cases checklist
- **Streaming re-renders.** `renderTabs()`/`renderSide()` run on every state event. The drag mark, ghost and drag state live outside the strips and sidebar. The rename input is protected with `renaming`. The `.dragsrc` class is re-applied from `drag.id` inside renderTabs and renderSide.
- **render() on mousedown in an unfocused pane** replaces the elements. The drag uses ids and window listeners.
- **Close many:** iterate over copies; closeTab may collapse panes, and closing the last tab opens a new one (app.js:120); confirm when agents are running.
- **Pane indices after collapse:** placeTab recomputes `focusPane` from the id, never from a stale index.
- **Fewer than 2 panes:** "other pane" entries become "Split right"; a split drop is not offered when it would empty the only pane.
- **Filter active:** folders are all expanded (`q ? false`). Keep folder drag-reorder enabled, since the order is the same. Collapse/Expand all writes `side_folds`, but the filter overrides it until cleared; that is fine.
- **History refresh** (`loadHistory`) replaces `history` objects. Menus and drags hold `native_id`, not objects, and look items up through `histById` at action time.
- **Pinned ids whose transcripts are gone** (deleted, folder missing, filtered out by history.rs:33-35, or beyond `limit: 400`): skip them silently and prune on loadHistory, but only prune ids that are missing **and** whose file does not exist. Simpler: do not prune at all and just skip; the cost is negligible.
- **Trash safety:** path validation lives in Rust. The UI refuses while a live tab has that nativeId. Also remove the item from `history` locally so no reload is needed.
- **Trash the session you're in?** The transcript of a currently running Claude session that was not opened from the sidebar has a live tab only if this app started it; external CLI sessions are not detectable. Warn in the confirm text when `mtime` is less than 60 s ago: "This session was active in the last minute".
- **Clipboard:** navigator.clipboard is already used (app.js:630) and works on a secure origin; keep `.catch(err)`.
- **Context menu over text:** do not preventDefault in `.log`, `textarea` or `input`, so the native copy/paste menu stays there.
- **Right-click selection:** a right-click on a history item does not open it. Mark it visually with a `.ctx` class while its menu is open, removed in onClose.
- **Keyboard:** palette-level and menu-level keys are handled on the menu element with stopPropagation. The global handler already returns while #overlay is visible (app.js:848), but it also handles Escape for `.dialog`. confirmBox's `.dialog` must handle its own Esc, or rely on that line: `closeOverlay()` plus `refreshAllEmpty()` are harmless.
- **Middle-click on a sidebar open item** could close the tab (`onauxclick`, button 1), the standard behaviour; optional.
- **Mac modifier labels:** reuse `key()`.
- **Own title bar:** `#menubar` has `data-tauri-drag-region`. None of the new drag sources are inside it, so there is no conflict.

## 11. README
Add rows to the Shortcuts table:
- `Shift+F10` / `Menu` key: actions for the selected tab or session
- double-click a tab: rename
- drag tabs: reorder, or move to the other pane, or drop on the right edge to split
- drag folders: reorder

In the "What's in it" list, under the sidebar bullet, mention pin, rename, trash and fork.

# Files
/home/mgil/Develop/feather-code/app/ui/app.js
/home/mgil/Develop/feather-code/app/ui/app.css
/home/mgil/Develop/feather-code/app/ui/index.html
/home/mgil/Develop/feather-code/app/src-tauri/src/main.rs
/home/mgil/Develop/feather-code/app/src-tauri/src/sys.rs
/home/mgil/Develop/feather-code/README.md

# Risks
1. Both renderTabs() and renderSide() rebuild their DOM on every agent state event (app.js:395-400), and render() rebuilds the panes on a mousedown in an unfocused pane (app.js:480). Several things must survive those rebuilds:
   - drags must track ids and listen on window;
   - the drop indicator and ghost must live outside the rebuilt containers;
   - inline tab rename must be protected, or the input is destroyed mid-edit.
2. WebKitGTK and wry native file drop: dragDropEnabled must stay true for the attachments agent. Any native HTML5 drag of an <a> or <img> (transcript links, future thumbnails) carries text/uri-list. wry then intercepts it (drop_finish, returns true), so WebKit never delivers DOM drop and a spurious tauri://drag-drop fires with web URLs as "paths". Mitigation: pointer-based internal drags, draggable=false, -webkit-user-drag:none, and a dragstart preventDefault guard. The file-drop handler should also ignore paths that do not exist or do not start with '/'. Tauri drop positions on Linux are logical px despite the PhysicalPosition type (no scaling in tauri-runtime-wry lib.rs:4572-4590); do not divide by devicePixelRatio there.
3. Pane logic assumes at most 2 panes (moveTab uses 1 - focusPane, toggleSplit splices index 1). placeTab must recompute focusPane from the tab id after a pane collapses. Supporting a left split or more than 2 panes means touching toggleSplit, moveTab, closeTab and render together.
4. Trash is destructive and runs outside the sandbox:
   - trash_session must validate in Rust that the canonicalized path is a .jsonl directly under ~/.claude/projects/<proj>/;
   - prefer `gio trash`, falling back to the freedesktop layout; rename across filesystems fails (EXDEV), so return an error, never fall back to deleting;
   - also trash the sibling <uuid>/ folder.
   The UI cannot tell whether an external Claude CLI process is still writing that transcript; warn when mtime is recent.
5. FileManager1.ShowItems via gdbus is not provided by every file manager (COSMIC Files may lack it). Fall back to xdg-open on the parent folder. The existing open_external splits on ':' and never reaps xdg-open children; reveal_path should not inherit either flaw.
6. The --fork-session flag: confirm it against the installed Claude CLI (2.1.x supports it together with --resume). Codex and ACP have no equivalent, so hide the entry.
7. Custom titles live only in cfg.side_titles, so Claude Code's own /resume list will not show them unless the optional custom-title append is done. Never append while a session is live.
8. The context menu re-dispatches contextmenu after a right-click outside the menu. That re-dispatch relies on elementFromPoint after hiding #overlay, so the overlay must be hidden synchronously first.