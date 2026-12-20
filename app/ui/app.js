// feather-code UI. Plain modules, no framework: the webview is the heavy part, so the page itself stays small.
import { BUILTIN as FM_THEMES } from './themes.js';
import { EXTRA } from './themes-extra.js';
const BUILTIN = { ...FM_THEMES, ...EXTRA };  // feather-fm's themes, then feather-code's own
import { md } from './md.js';

const T = window.__TAURI__;
const invoke = T ? T.core.invoke : async (cmd) => { throw new Error(`no Tauri (${cmd})`); };
const $ = (s, el = document) => el.querySelector(s);
const h = (tag, attrs = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === 'class') e.className = v; else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k === 'text') e.textContent = v; else if (k === 'html') e.innerHTML = v; else e.setAttribute(k, v === true ? '' : v);
  }
  for (const k of kids.flat()) if (k != null) e.append(k.nodeType ? k : document.createTextNode(k));
  return e;
};
const isMac = navigator.platform.startsWith('Mac');
const home = { dir: '' };

// ---------------------------------------------------------------- config
const DEFAULTS = {
  theme_dark: 'blender-dark', theme_light: 'blender-light', appearance: 'system', font_size: 13, ui_font: '', mono_font: '',
  backend: 'claude', claude_model: '', codex_model: '', permission_mode: 'default', sandbox: 'workspace-write', cwd: '',
  claude_path: '', codex_path: '', acp_command: '', claude_args: '', codex_args: '',
  mcp: {}, mcp_enabled: false, mcp_strict: true, side_width: 250, side_folds: {}, own_titlebar: true,
  side_titles: {},   // native id -> the person's own name for a saved session (also shown on its open tab)
  side_pins: [],     // native ids pinned to the top of the sidebar, in order
  dir_order: [],     // folders in the person's own order (dragged); folders not listed follow, newest first
  agent_cache: {},   // agent name -> {description, model}: plugin and built-in agents learned from Claude's init
  restore_tabs: 'yes',   // 'yes': start with the last run's tabs; 'no': one new tab
};
let cfg = { ...DEFAULTS };
let saveTimer = 0;
const saveCfg = () => { clearTimeout(saveTimer); saveTimer = setTimeout(() => invoke('write_config', { text: JSON.stringify(cfg, null, 1) }).catch(() => {}), 300); };

// ---------------------------------------------------------------- themes (feather-fm's .theme format)
let userThemes = [];
function parseTheme(text) {
  const o = {};
  for (const line of text.split('\n')) {
    const m = line.match(/^\s*([\w-]+)\s*=\s*(.*?)\s*$/);
    if (m) o[m[1]] = m[2];
  }
  return o;
}
function themeById(id) {
  const u = userThemes.find((t) => t.id === id);
  if (u) { const o = parseTheme(u.text); return { ...parseTheme(BUILTIN[o.inherit] || BUILTIN['blender-dark']), ...o }; }
  return BUILTIN[id] ? parseTheme(BUILTIN[id]) : null;
}
const allThemes = () => [...Object.keys(BUILTIN), ...userThemes.map((t) => t.id).filter((id) => !BUILTIN[id])];
const fontList = (s) => s.split(',').map((f) => f.trim()).filter(Boolean).map((f) => /\s/.test(f) ? `"${f}"` : f).join(', ');
function systemDark() { return !matchMedia('(prefers-color-scheme: light)').matches; }
function currentSide() { return cfg.appearance === 'system' ? (systemDark() ? 'dark' : 'light') : cfg.appearance; }
function applyTheme(id) {
  const t = themeById(id || (currentSide() === 'dark' ? cfg.theme_dark : cfg.theme_light)) || parseTheme(BUILTIN['blender-dark']);
  const r = document.documentElement.style;
  for (const [k, v] of Object.entries(t)) if (/^#[0-9a-f]{3,8}$/i.test(v)) r.setProperty(`--${k}`, v);
  r.setProperty('--radius', `${Math.max(0, Math.min(12, +t.radius || 0))}px`);
  const font = cfg.ui_font || t.font;
  const mono = cfg.mono_font || t.mono_font;
  if (font) r.setProperty('--font', fontList(font) + ', "DejaVu Sans", sans-serif'); else r.removeProperty('--font');
  if (mono) r.setProperty('--mono', fontList(mono) + ', "DejaVu Sans Mono", monospace'); else r.removeProperty('--mono');
  r.setProperty('--fs', `${cfg.font_size}px`);
  r.setProperty('--row', `${Math.round(cfg.font_size * 1.55)}px`);
  document.body.classList.toggle('codex-layout', t.layout === 'codex');
  document.body.classList.toggle('caps', t.caps === 'yes');
  document.body.classList.toggle('mono', t.mono === 'yes');
  document.body.classList.toggle('lines', t.lines === 'yes');
  document.documentElement.style.colorScheme = t.appearance === 'light' ? 'light' : 'dark';
}

// ---------------------------------------------------------------- sessions and tabs
// A tab is a session. It starts no process until the first message: an open tab costs nothing.
let seq = 0;
const tabs = new Map();      // tab id -> tab
const bySid = new Map();     // backend session id (and replay ids) -> tab
const panes = [{ tabs: [], active: null }];
let focusPane = 0;
let history = [];
let histById = new Map();    // native id -> saved session (menus and drags hold ids; objects change on every reload)
let detected = {};

function newTab(o = {}) {
  const id = `t${++seq}`;
  const backend = o.backend || cfg.backend;
  const t = {
    id, sid: null, backend, cwd: o.cwd || cfg.cwd || home.dir, model: o.model ?? cfg[backend + '_model'] ?? '',
    effort: o.effort || '',
    selections: o.selections || {}, sourceId: o.sourceId || '',
    mode: o.mode || cfg.permission_mode, resume: o.resume || '', title: o.title || '', state: 'new', nativeId: o.resume || '',
    cost: 0, tokens: { in: 0, out: 0 }, blocks: new Map(), tools: new Map(), perms: new Map(), commands: [], historyPath: o.historyPath || '',
    unread: false, programPath: '',
    atts: [],            // composer attachments: {path, name, mime, isDir, size}
    urls: new Set(),     // every object URL made for this tab (thumbnails), revoked when it closes
    thumbs: new Map(),   // image path -> Promise<{url, w, h}>: one thumbnail per image, shared by chips and rows
    lanes: new Map(),    // Agent/Task tool_use id -> lane (a subagent's nested, foldable part of the log)
    tasks: new Map(),    // task id -> what the CLI said about it (task start/progress/update/end)
    bg: new Map(),       // task id -> live background task (the CLI's own full list; cleared when the process goes)
    agent: o.agent || '', agentFiles: [],
    queue: [],           // messages typed while the agent works: {text, atts, r}, sent one per 'idle'
    sent: [], hix: 0, stash: null,   // what the person sent (ArrowUp/Down walk it), and the draft put aside meanwhile
    findHits: [], findIx: -1,
  };
  buildView(t);
  tabs.set(id, t);
  return t;
}

function backendLabel(b) { return { claude: 'claude', codex: 'codex', acp: 'claw' }[b] || b; }
function tabTitle(t) { return t.title || (t.cwd ? t.cwd.replace(home.dir, '~').split('/').filter(Boolean).pop() || '~' : 'new'); }

function openTab(t, pane = focusPane) {
  for (const p of panes) if (p.tabs.includes(t.id)) { focusPane = panes.indexOf(p); p.active = t.id; render(); return; }
  if (pane >= panes.length) { if (panes.length < 2) panes.push({ tabs: [], active: null }); pane = panes.length - 1; }
  panes[pane].tabs.push(t.id);
  panes[pane].active = t.id;
  focusPane = pane;
  render();
}

async function closeTab(id) {
  const t = tabs.get(id);
  if (!t) return;
  if (t.sid) invoke('stop_session', { id: t.sid }).catch(() => {});
  // Kept for Ctrl+Shift+T (and the next start), before the tab's resources go.
  if (keepable(t)) { closed.push({ ...snapTab(t), pane: paneOf(id) }); if (closed.length > MAX_CLOSED) closed.shift(); }
  releaseTab(t);
  tabs.delete(id);
  for (const [k, v] of bySid) if (v === t) bySid.delete(k);
  for (const p of panes) {
    const i = p.tabs.indexOf(id);
    if (i < 0) continue;
    p.tabs.splice(i, 1);
    if (p.active === id) p.active = p.tabs[Math.min(i, p.tabs.length - 1)] || null;
  }
  if (panes.length > 1 && panes.some((p) => !p.tabs.length)) {
    panes.splice(panes.findIndex((p) => !p.tabs.length), 1);
    focusPane = 0;
  }
  if (!panes[0].tabs.length) openTab(newTab());
  render();
  saveState(true);
}

const activeTab = () => tabs.get(panes[focusPane]?.active);

// ---------------------------------------------------------------- views
function buildView(t) {
  const log = h('div', { class: 'log', tabindex: '-1' });
  const ta = h('textarea', { rows: 1, spellcheck: 'false', placeholder: 'Message the agent…', 'aria-label': 'Message', title: 'Enter sends · Shift+Enter new line · / commands' });
  const submit = h('button', { class: 'send', title: 'Send (Enter)', 'aria-label': 'Send message', onclick: () => { ta.focus(); send(t); } });
  const backend = h('select', { class: 'field', title: 'Agent' },
    h('option', { value: 'claude', text: 'Claude Code' }), h('option', { value: 'codex', text: 'Codex' }),
    h('option', { value: 'acp', text: 'OpenClaw (ACP)' }));
  backend.value = t.backend;
  const path = h('input', { class: 'field path', spellcheck: 'false', title: 'Folder: Tab completes', value: t.cwd.replace(home.dir, '~') });
  const model = h('input', { class: 'field model', spellcheck: 'false', placeholder: 'Model', 'aria-label': 'Model', title: 'Type a model ID or leave blank for the default', value: t.model });
  const picker = h('button', { class: 'btn', title: 'Switch model', 'aria-label': 'Switch model', text: '▾', onclick: () => modelPicker(t) });
  const modelBox = h('div', { class: 'modelBox' }, model, picker);
  const effort = h('select', { class: 'field', title: 'Reasoning effort', 'aria-label': 'Reasoning effort', hidden: true });
  const mode = h('select', { class: 'field', title: 'Permission mode' });
  const agent = h('select', { class: 'field agent', title: 'Agent the session runs as (claude --agent)', hidden: true });
  const hint = h('span', { class: 'hint' });
  const atts = h('div', { class: 'atts', hidden: true });
  const attBtn = h('button', { class: 'btn att-add', text: 'Attach', title: `Attach files (${key('Ctrl+Shift+A')}); or paste an image, or drop files here`,
    onclick: () => pickFiles(t) });
  const fq = h('input', { class: 'field', spellcheck: 'false', placeholder: 'Find in this session' });
  const fn = h('span', { class: 'fn' });
  const find = h('div', { class: 'findbar', hidden: true }, fq, fn,
    h('button', { class: 'btn', text: 'prev', title: 'Shift+Enter · Shift+F3', onclick: () => doFind(t, -1) }),
    h('button', { class: 'btn', text: 'next', title: 'Enter · F3', onclick: () => doFind(t, 1) }),
    h('button', { class: 'btn', text: 'close', title: 'Esc', onclick: () => closeFind(t) }));
  fq.oninput = () => { t.findIx = -1; doFind(t, 1); };
  fq.onkeydown = (e) => {
    if (e.key === 'Enter') { doFind(t, e.shiftKey ? -1 : 1); e.preventDefault(); }
    else if (e.key === 'Escape') { closeFind(t); e.preventDefault(); e.stopPropagation(); }
  };
  t.ui = { log, ta, backend, path, model, modelBox, effort, mode, agent, hint, atts, attBtn, find, fq, fn,
    view: h('div', { class: 'view' }, find, log, h('div', { class: 'composer' }, atts, h('div', { class: 'message' }, ta, submit), h('div', { class: 'opts' }, attBtn, backend, path, modelBox, effort, mode, agent, hint))) };
  fillModes(t);
  backend.onchange = () => {
    t.selections[t.backend] = { model: t.model, effort: t.effort, mode: t.mode, resume: t.nativeId || t.resume, fork: !!t.fork };
    if (t.backend === 'claude') t.sourceId = t.nativeId || t.resume;
    t.backend = backend.value;
    const previous = t.selections[t.backend];
    t.model = model.value = previous?.model ?? cfg[t.backend + '_model'] ?? '';
    t.effort = previous?.effort || '';
    t.mode = previous?.mode || (t.backend === 'codex' ? cfg.sandbox : cfg.permission_mode);
    t.liveModel = '';
    t.resume = previous?.resume || (t.backend === 'claude' ? t.sourceId : '');
    t.fork = !!previous?.fork;
    t.nativeId = t.fork ? '' : t.resume;
    fillModes(t); refreshEmpty(t); renderStatus(); refreshAgents(t); saveState();
    if (t.sourceId) showSessionTarget(t);
  };
  agent.onchange = () => { t.agent = agent.value; renderStatus(); };
  agent.onfocus = () => refreshAgents(t);
  if (!t.resume) refreshAgents(t);
  mode.onchange = () => {
    t.mode = mode.value;
    saveState();
    if (t.sid) invoke('set_option', { id: t.sid, key: t.backend === 'acp' ? 'mode' : 'permission_mode', value: mode.value }).catch((e) => err(e, t));
  };
  effort.onchange = async () => {
    const value = effort.value;
    if (t.backend === 'acp') {
      effort.value = t.acpEffort?.current ?? '';
      await invoke('set_option', { id: t.sid, key: 'effort', value }).catch((e) => err(e, t));
      return;
    }
    const previous = t.effort;
    t.effort = value;
    if (t.sid) {
      t.effortUpdate = invoke('set_option', { id: t.sid, key: 'effort', value }).catch((e) => {
        t.effort = previous;
        err(e, t);
      });
      effort.disabled = true;
      await t.effortUpdate;
      t.effortUpdate = null;
    }
    fillEfforts(t);
    saveState();
  };
  model.onchange = () => {
    t.model = model.value = model.value.trim();
    t.liveModel = '';
    fillEfforts(t);
    renderStatus(); saveState();
    if (t.sid) invoke('set_option', { id: t.sid, key: 'model', value: t.model || (t.backend === 'claude' ? 'default' : '') }).catch((e) => err(e, t));
  };
  model.onkeydown = (e) => {
    if (e.key === 'Enter') ta.focus();
    if (e.key === 'ArrowDown') { e.preventDefault(); modelPicker(t); }
  };
  path.onchange = () => { t.cwd = expand(path.value.trim()); render(); refreshAgents(t); };
  path.onkeydown = async (e) => {
    if (e.key !== 'Tab') return;
    e.preventDefault();
    const c = await invoke('complete_dir', { prefix: path.value }).catch(() => []);
    if (c.length === 1) path.value = c[0].replace(home.dir, '~');
    else if (c.length > 1) {
      let p = c[0];
      for (const x of c) while (!x.startsWith(p)) p = p.slice(0, -1);
      path.value = p.replace(home.dir, '~');
      hint.textContent = c.map((x) => x.split('/').slice(-2, -1)[0]).slice(0, 12).join('  ');
    }
  };
  ta.oninput = () => { ta.style.height = 'auto'; ta.style.height = Math.min(ta.scrollHeight + 2, innerHeight * 0.4) + 'px'; saveState(); };
  ta.onkeydown = (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(t); }
    else if (e.key === 'Escape' && (t.state === 'running' || t.state === 'waiting')) { e.preventDefault(); interrupt(t); }
    // Up on the first line goes back through what was sent; Down on the last line comes forward, then to the draft.
    else if (e.key === 'ArrowUp' && !e.shiftKey && !e.altKey && !modKey(e) && ta.selectionStart === ta.selectionEnd
      && !ta.value.slice(0, ta.selectionStart).includes('\n') && t.hix > 0) { e.preventDefault(); walkSent(t, -1); }
    else if (e.key === 'ArrowDown' && !e.shiftKey && !e.altKey && !modKey(e) && ta.selectionStart === ta.selectionEnd
      && !ta.value.slice(ta.selectionEnd).includes('\n') && t.hix < t.sent.length) { e.preventDefault(); walkSent(t, 1); }
    else if (e.key === '/' && !ta.value) { setTimeout(() => commandPalette(t), 0); }
    else if (e.key === 'Backspace' && !ta.value && t.atts.length && !e.ctrlKey && !e.altKey) { e.preventDefault(); dropAtt(t, t.atts.length - 1); }
  };
  // A pasted image becomes an attachment; text pastes are left alone.
  ta.onpaste = (e) => {
    const cd = e.clipboardData;
    if (!cd) return;
    let fs = [...(cd.files || [])];
    if (!fs.length) fs = [...(cd.items || [])].filter((i) => i.kind === 'file').map((i) => i.getAsFile()).filter(Boolean);
    fs = fs.filter((f) => f.type.startsWith('image/'));
    if (!fs.length) return;
    e.preventDefault();
    addBlobs(t, fs);
  };
  refreshEmpty(t);
}

function fillEfforts(t) {
  const pick = t.ui.effort;
  const catalog = t.backend === 'codex' ? detected.codex_efforts : t.claudeEfforts;
  const model = t.model || 'default';
  const levels = catalog && Object.hasOwn(catalog, model)
    ? catalog[model]
    : t.backend === 'codex' ? ['low', 'medium', 'high'] : ['low', 'medium', 'high', 'xhigh', 'max'];
  const choices = t.backend === 'acp'
    ? t.acpEffort?.choices || []
    : levels.length
      ? [{ value: '', name: 'Effort: default' }, ...levels.map((value) => ({ value, name: 'Effort: ' + value }))]
      : [];
  pick.replaceChildren(...choices.map(({ value, name }) => h('option', { value, text: name })));
  const current = t.backend === 'acp' ? t.acpEffort?.current : t.effort;
  pick.value = choices.some(({ value }) => value === current) ? current : '';
  pick.hidden = !choices.length;
  pick.disabled = !!t.effortUpdate || (!t.sid && busy(t));
}

function fillModes(t) {
  const m = t.ui.mode;
  const opts = t.backend === 'claude'
    ? [['default', 'ask first'], ['acceptEdits', 'accept edits'], ['auto', 'auto'], ['plan', 'plan'], ['bypassPermissions', 'bypass']]
    : t.backend === 'codex'
      ? [['read-only', 'read-only'], ['workspace-write', 'workspace write'], ['danger-full-access', 'full access']]
      : [['', 'agent default']];
  m.replaceChildren(...opts.map(([v, l]) => h('option', { value: v, text: l })));
  const want = t.backend === 'codex' && !opts.some(([v]) => v === t.mode) ? (cfg.sandbox || 'workspace-write') : t.mode;
  m.value = opts.some(([v]) => v === want) ? want : opts[0][0];
  t.mode = m.value;
  t.ui.modelBox.hidden = t.backend === 'acp';
  fillEfforts(t);
  fillAgents(t);
}

function refreshEmpty(t) {
  if (t.ui.log.childElementCount && !t.ui.log.querySelector('.empty')) return;
  const p = { claude: detected.claude, codex: cfg.codex_path || detected.codex, acp: cfg.acp_command || detected.openclaw }[t.backend];
  t.ui.log.replaceChildren(h('div', { class: 'empty', html:
    `<div>${p ? `<span class="good">●</span> ${escH(p)}` : `<span class="bad">●</span> ${backendLabel(t.backend)} not found: set its path in Settings (<kbd>Ctrl+,</kbd>)`}</div>
     <div>Nothing runs until you send the first message.</div>
     <div><kbd>Ctrl+K</kbd> commands · <kbd>Ctrl+T</kbd> new tab · <kbd>Ctrl+\\</kbd> split · <kbd>Ctrl+B</kbd> sidebar ·
     <kbd>Esc</kbd> interrupt · <kbd>Ctrl+Shift+Y</kbd> theme</div>` }));
}

// Scroll only the element's own list to show it: scrollIntoView also scrolls every ancestor, the page included.
function reveal(el) {
  const box = el?.parentElement;
  if (!box) return;
  if (el.offsetTop < box.scrollTop) box.scrollTop = el.offsetTop;
  else if (el.offsetTop + el.offsetHeight > box.scrollTop + box.clientHeight) box.scrollTop = el.offsetTop + el.offsetHeight - box.clientHeight;
}
const escH = (s) => String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
const expand = (p) => p === '~' ? home.dir : p.startsWith('~/') ? home.dir + p.slice(1) : p;

// ---------------------------------------------------------------- small shared helpers
const copy = (s) => navigator.clipboard.writeText(s || '').then(() => toast(`copied ${(s || '').length > 40 ? s.slice(0, 40) + '…' : s || 'nothing'}`)).catch((e) => err(e));

let toastTimer = 0;
/** A short message at the bottom right, above the status bar. */
function toast(text, ms = 1600) {
  const el = $('#toast');
  el.textContent = text;
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.hidden = true; }, ms);
}

/** One line of text from the person: resolves the text on Enter, null on Esc or a click outside. */
function askText(title, initial = '', { placeholder = '' } = {}) {
  return new Promise((resolve) => {
    let done = false;
    const end = (v) => { if (done) return; done = true; closeOverlay(); resolve(v); };
    const input = h('input', { spellcheck: 'false', placeholder, value: initial });
    input.onkeydown = (e) => {
      e.stopPropagation();
      if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); end(input.value); }
      else if (e.key === 'Escape') { e.preventDefault(); end(null); }
    };
    overlay(h('div', { class: 'pal ask' }, h('div', { class: 'title', text: title }), input));
    $('#overlay').onmousedown = (e) => { if (e.target.id === 'overlay') end(null); };
    input.focus();
    input.select();
  });
}

/** A yes/no question: resolves true on the OK button or Enter, false on Cancel, Esc or a click outside. */
function confirmBox(title, body, okLabel = 'OK', { danger = false } = {}) {
  return new Promise((resolve) => {
    let done = false;
    const end = (v) => { if (done) return; done = true; closeOverlay(); resolve(v); };
    const ok = h('button', { class: 'btn primary' + (danger ? ' danger' : ''), text: okLabel, onclick: () => end(true) });
    const dlg = h('div', { class: 'dialog confirm', tabindex: '-1' },
      h('h2', {}, h('span', { class: 'grow', text: title })),
      body ? h('div', { class: 'sect', text: body }) : null,
      h('div', { class: 'sect acts' }, h('button', { class: 'btn', text: 'Cancel', onclick: () => end(false) }), ok));
    dlg.onkeydown = (e) => {
      e.stopPropagation();
      if (e.key === 'Escape') { e.preventDefault(); end(false); }
      else if (e.key === 'Enter' && !e.target.closest('button:not(.primary)')) { e.preventDefault(); end(true); }
    };
    overlay(dlg, true);
    $('#overlay').onmousedown = (e) => { if (e.target.id === 'overlay') end(false); };
    ok.focus();
  });
}

// Thinking and tool calls go into a "work" bubble: one line while folded, saying what is running or what ran.
const WORK = /^(tool|thinking)\b/;
const modKey = (e) => e.ctrlKey || e.metaKey;
// Queued messages stay at the bottom of the log: new rows go in above the first of them.
const logTail = (t) => t.queue[0]?.r || null;
function row(t, cls, label, body, parent) {
  const log = t.ui.log;
  log.querySelector('.empty')?.remove();
  const stick = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
  // A subagent's rows go into its lane; a parent with no lane seen (it started before this tab saw it) just indents.
  const lane = parent && t.lanes.get(parent);
  const r = h('div', { class: `row ${cls}${parent && !lane ? ' sub' : ''}` }, h('div', { class: 'lbl', text: label }), body);
  if (cls === 'user' || cls === 'text') r.append(h('button', { class: 'cp rowcp', text: 'copy', title: 'Copy this message' }));
  if (lane) { lane.kids.append(r); r._lane = lane; updLane(lane); }
  else if (WORK.test(cls)) { const g = workGroup(t); g.bb.append(r); r._g = g; updWork(g); } else log.insertBefore(r, logTail(t));
  if (stick) log.scrollTop = log.scrollHeight;
  return r;
}

function workGroup(t) {
  const log = t.ui.log;
  if (t.work && t.work.r.parentNode === log && t.work.r.nextElementSibling === logTail(t)) return t.work;
  const bb = h('div', { class: 'bb' });
  const g = { bb, verb: h('span', { class: 'verb' }), spin: h('span', { class: 'spin' }), live: h('span', { class: 'live' }), chips: h('span', { class: 'chips' }) };
  const bh = h('div', { class: 'bh', title: 'Show or hide the steps' }, g.verb, g.spin, g.live, g.chips);
  g.bubble = h('div', { class: 'bubble' }, bh, bb);
  bh.onclick = () => g.bubble.classList.toggle('open');
  g.r = h('div', { class: 'row work' }, h('div', { class: 'lbl', text: 'work' }), h('div', { class: 'body' }, g.bubble));
  g.r._g = g;
  log.insertBefore(g.r, logTail(t));
  t.work = g;
  return g;
}

const plural = (n, w) => `${n} ${w}${n === 1 ? '' : 's'}`;
function updWork(g) {
  const tools = [...g.bb.querySelectorAll(':scope > .row.tool')];
  const thinks = g.bb.querySelectorAll(':scope > .row.thinking');
  const pending = tools.filter((r) => r.classList.contains('pending'));
  const failed = tools.filter((r) => r.classList.contains('err')).length;
  const now = pending[pending.length - 1];
  const thinkingNow = !tools.length && g.live.dataset.streaming === '1';
  g.verb.textContent = now ? 'Running' : tools.length ? plural(tools.length, 'tool call') : thinkingNow ? 'Thinking' : 'Thought';
  g.spin.hidden = !now && !thinkingNow;
  g.live.textContent = now ? (now._laneOf ? laneLine(now._laneOf) : (now.querySelector('.head')?.textContent || '').trim())
    : tools.length ? '' : (thinks[0]?.querySelector('.body').textContent || '').trim().split('\n')[0];
  g.live.style.fontFamily = now ? '' : 'var(--font)';
  g.live.style.fontStyle = now || tools.length ? '' : 'italic';
  const counts = new Map();
  for (const r of tools) { const n = r.querySelector('.name').textContent.split(':').pop(); counts.set(n, (counts.get(n) || 0) + 1); }
  const chips = [];
  if (thinks.length && tools.length) chips.push(h('span', { class: 'chip think', text: 'thought' }));
  const top = [...counts].slice(0, 5);
  for (const [n, c] of top) chips.push(h('span', { class: 'chip', text: c > 1 ? `${n} ×${c}` : n }));
  if (counts.size > top.length) chips.push(h('span', { class: 'chip', text: `+${counts.size - top.length}` }));
  if (failed) chips.push(h('span', { class: 'chip bad', text: `${failed} failed` }));
  g.chips.replaceChildren(...chips);
}

// The turn is over (or was cut off): nothing in its bubbles is still running.
function settleWork(t) {
  // A background agent outlives the turn: its lane and the steps inside it stay live.
  for (const r of t.ui.log.querySelectorAll('.row.tool.pending')) if (!r.closest('.lane.bg') && r._laneOf?.status !== 'bg') r.classList.remove('pending');
  for (const l of t.lanes.values()) if (l.status === 'running') finishLane(t, l, 'stopped');
  for (const r of t.ui.log.querySelectorAll(':scope > .row.work')) { r._g.live.dataset.streaming = ''; updWork(r._g); }
}

// Streaming text: append to the raw text, re-render the block's Markdown at most once a frame.
function textBlock(t, key, kind, text, parent, whole) {
  let b = t.blocks.get(key);
  if (!b) {
    const body = h('div', { class: kind === 'text' ? 'body md' : 'body' });
    const r = row(t, kind, kind === 'text' ? (parent && t.lanes.get(parent)?.type) || backendLabel(t.backend) : 'think', body, parent);
    if (kind === 'thinking') r.onclick = () => r.classList.toggle('open');
    b = { body, text: '', raf: 0, g: r._g };
    r._raw = () => b.text;   // copy and export take the Markdown source, never the rendered text
    if (b.g) b.g.live.dataset.streaming = whole ? '' : '1';
    t.blocks.set(key, b);
  }
  b.text = whole ? text : b.text + text;
  if (!b.raf) b.raf = requestAnimationFrame(() => {
    b.raf = 0;
    const log = t.ui.log;
    const stick = log.scrollHeight - log.scrollTop - log.clientHeight < 60;
    if (kind === 'text') b.body.innerHTML = md(b.text); else b.body.textContent = b.text;
    if (b.g) updWork(b.g);
    if (stick) log.scrollTop = log.scrollHeight;
  });
}

function toolSummary(name, input) {
  if (!input || typeof input !== 'object') return String(input ?? '');
  const pick = input.command ?? input.file_path ?? input.path ?? input.pattern ?? input.url ?? input.query ?? input.description ?? input.prompt;
  if (pick != null) return String(pick).split('\n')[0];
  const s = JSON.stringify(input);
  return s.length > 200 ? s.slice(0, 200) + '…' : s;
}

function onEvent(ev) {
  const t = bySid.get(ev.sid);
  if (!t) return;
  const parent = ev.parent || null;
  // The CLI can start a turn on its own (after background work ends); if no state event said so, the output does.
  // Not a subagent's output: a background agent keeps talking after the turn is over.
  if (!ev.replay && !parent && t.state === 'idle' && (ev.kind === 'delta' || ev.kind === 'block' || ev.kind === 'tool')) setState(t, 'running');
  switch (ev.kind) {
    case 'init':
      if (ev.native_id && ev.native_id !== t.nativeId) { t.nativeId = ev.native_id; saveState(); }
      if (ev.model && t.backend !== 'codex') t.liveModel = ev.model;
      if (Array.isArray(ev.mcp)) t.mcp = ev.mcp;
      if (Array.isArray(ev.modes?.availableModes) && t.backend === 'acp') {
        t.ui.mode.replaceChildren(...ev.modes.availableModes.map((m) => h('option', { value: m.id, text: m.name || m.id })));
        t.ui.mode.value = ev.modes.currentModeId || '';
      }
      break;
    case 'effort':
      if (t.backend === 'acp' && !ev.replay) { t.acpEffort = ev; fillEfforts(t); }
      break;
    case 'delta': textBlock(t, ev.key, ev.block, ev.text || '', parent, false); break;
    case 'block': textBlock(t, ev.key, ev.block, ev.text || '', parent, true); break;
    case 'user':
      if (ev.text || ev.images?.length) userRow(t, ev.text || '', imgList(ev.images));
      if (ev.text) remember(t, ev.text);
      if (!t.title && ev.text) t.title = ev.text.slice(0, 60);
      break;
    case 'tool': {
      const name = String(ev.name || 'tool');
      const pl = parent && t.lanes.get(parent);
      if (pl && (LIVE.has(pl.status) || !pl.metaTools)) pl.tools++;
      if (isAgentTool(name, ev.input)) { agentLane(t, ev, parent); break; }
      const out = h('div', { class: 'out' });
      const inp = typeof ev.input === 'object' ? JSON.stringify(ev.input, null, 2) : String(ev.input ?? '');
      out.textContent = inp;
      const head = h('div', { class: 'head' }, h('span', { class: 'name', text: name.replace(/^mcp__/, '').replace(/__/g, ':') }), '  ',
        h('span', { class: 'arg', text: toolSummary(name, ev.input) }));
      const r = row(t, 'tool pending', name.startsWith('mcp') ? 'mcp' : 'tool', h('div', {}, head, out), parent);
      head.onclick = () => r.classList.toggle('open');
      t.tools.set(ev.id, { r, out, inp, arg: head.lastChild });
      break;
    }
    case 'tool_progress': {
      const x = t.tools.get(ev.id);
      if (x?.arg && x.r.classList.contains('pending') && ev.secs != null) x.arg.dataset.secs = Math.round(ev.secs);
      break;
    }
    case 'tool_result': {
      const x = t.tools.get(ev.id);
      if (!x) break;
      if (x.lane) { laneResult(t, x.lane, ev); break; }
      x.r.classList.remove('pending');
      if (x.arg) delete x.arg.dataset.secs;
      if (ev.is_error) x.r.classList.add('err');
      if (x.r._g) updWork(x.r._g);
      if (x.r._lane) updLane(x.r._lane);
      const c = String(ev.content ?? '');
      x.out.textContent = x.inp + (c ? '\n────────\n' + (c.length > 60000 ? c.slice(0, 60000) + '\n… (cut)' : c) : '');
      // Screenshots and images a tool read: thumbnails between the tool's line and its output, shown while folded.
      if (ev.images?.length && !x.thumbs) { x.thumbs = thumbsEl(t, imgList(ev.images)); x.out.before(x.thumbs); }
      break;
    }
    case 'permission': {
      if (ev.replay) break;
      const what = h('div', { class: 'what', text: `${ev.tool}  ${toolSummary(ev.tool, ev.input)}` });
      const decide = (d) => {
        invoke('respond_permission', { id: t.sid, requestId: ev.request_id, decision: d }).catch((e) => err(e, t));
        r.classList.add('done');
        r.querySelector('.lbl').textContent = d === 'deny' ? 'denied' : 'allowed';
        t.perms.delete(ev.request_id);
        setState(t, 'running');
      };
      const acts = h('div', { class: 'acts' },
        h('button', { class: 'btn primary', onclick: () => decide('allow') }, 'Allow', h('kbd', { text: 'y' })),
        h('button', { class: 'btn', onclick: () => decide('always') }, 'Always allow', h('kbd', { text: 'a' })),
        h('button', { class: 'btn', onclick: () => decide('deny') }, 'Deny', h('kbd', { text: 'n' })));
      const tips = [ev.title || ev.description || ''];
      if (ev.input && typeof ev.input === 'object' && Object.keys(ev.input).length > 1) tips.push(JSON.stringify(ev.input, null, 2));
      if (tips.some(Boolean)) what.title = tips.filter(Boolean).join('\n\n');
      // A subagent asking: say which one.
      const lane = t.tools.get(ev.tool_use_id)?.r._lane || null;
      const who = lane ? lane.type : ev.agent_id ? 'subagent' : '';
      if (who) what.textContent = `[${who}] ${what.textContent}`;
      const r = row(t, 'perm', 'allow?', h('div', {}, what, acts));
      if (who) r.querySelector('.lbl').title = lane ? `asked by the ${lane.type} agent: ${lane.desc}` : `asked by subagent ${ev.agent_id}`;
      t.perms.set(ev.request_id, decide);
      setState(t, 'waiting');
      notify(t, `${who ? `[${who}] ` : ''}${backendLabel(t.backend)} wants to use ${ev.tool}`, true);
      if (!tabSeen(t)) {
        flashTabs();
        if (document.hasFocus()) toast(`${tabTitle(t)}: wants to use ${ev.tool} · ${key('Ctrl+J')} goes there`, 4000);
      }
      break;
    }
    case 'plan':
      row(t, 'plan', 'plan', h('div', { class: 'body plan' }, (ev.entries || []).map((e) =>
        h('div', { class: e.status || '', text: `${e.status === 'completed' ? '☑' : '☐'} ${e.content ?? ''}` }))));
      break;
    case 'result': {
      if (ev.replay) break;
      if (typeof ev.cost === 'number') t.cost = ev.cost;
      const u = ev.usage || {};
      const tin = (u.input_tokens || 0) + (u.cache_read_input_tokens || 0) + (u.cache_creation_input_tokens || 0);
      if (tin) t.tokens.in = tin;
      if (u.output_tokens) t.tokens.out += u.output_tokens;
      const bits = [];
      if (ev.duration_ms) bits.push(`${(ev.duration_ms / 1000).toFixed(1)} s`);
      if (typeof ev.cost === 'number') bits.push(`$${ev.cost.toFixed(4)} total`);
      if (tin) bits.push(`${(tin / 1000).toFixed(1)}k context`);
      if (ev.stop_reason && ev.stop_reason !== 'end_turn') bits.push(String(ev.stop_reason));
      if (ev.is_error && ev.text) row(t, 'err', 'error', h('div', { class: 'body', text: String(ev.text) }));
      row(t, 'result', ev.is_error ? 'failed' : 'done', h('div', { class: 'body', text: bits.join(' · ') || '—' }));
      notify(t, `${backendLabel(t.backend)} finished`);
      break;
    }
    case 'commands': t.models = ev.models; t.claudeEfforts = ev.efforts; t.commands = ev.commands || []; fillEfforts(t); if (Array.isArray(ev.agents)) learnAgents(t, ev.agents); break;
    case 'task': onTask(t, ev); break;
    case 'tasks': onTasks(t, ev); break;
    case 'limits': t.limits = ev.windows; break;
    case 'note': row(t, 'note', '·', h('div', { class: 'body', text: ev.text })); break;
    case 'error': row(t, 'err', 'error', h('div', { class: 'body', text: String(ev.text ?? '') })); break;
    case 'stderr':
      if (/error|fatal|denied|not found|failed/i.test(ev.text)) row(t, 'err', 'stderr', h('div', { class: 'body', text: ev.text }));
      break;
    case 'state':
      if (ev.program) t.programPath = ev.program;
      if (ev.state === 'exited') {
        if (t.state !== 'stopping') row(t, 'note', 'exit', h('div', { class: 'body', text: `the agent exited${ev.code != null ? ` (status ${ev.code})` : ''}; send again to restart it` }));
        if (t.sid) bySid.delete(t.sid);
        t.sid = null;
        t.resume = t.nativeId;
        resetLive(t);
        unqueue(t);
      }
      if (ev.failed) unqueue(t);
      setState(t, ev.state);
      break;
  }
}

// A tab is seen when it is the shown tab of a pane and the window has focus.
const tabSeen = (t) => document.hasFocus() && panes.some((p) => p.active === t.id);

function setState(t, s) {
  const was = t.state;
  t.state = s;
  t.ui.effort.disabled = !!t.effortUpdate || (!t.sid && busy(t));
  if (s !== 'running' && s !== 'waiting') settleWork(t);
  if (((was === 'running' && s === 'idle') || s === 'waiting') && !tabSeen(t)) t.unread = true;
  // The turn is over: send the next queued message, one per 'idle' (never after a restart's 'stopping').
  if (s === 'idle' && was !== 'idle' && was !== 'stopping' && t.queue.length && t.sid) {
    const q = t.queue.shift();
    queueMicrotask(() => dispatch(t, q.text, q.atts, q.r));
  }
  renderTabs(); renderSide(); renderStatus();
  saveState();
}

/** Tells the person about a tab they are not looking at: the desktop's notification while the window is in the
 *  background, the web one only if that fails. Urgent (a permission request) always marks the tab. */
function notify(t, msg, urgent = false) {
  if (urgent && !tabSeen(t)) t.unread = true;
  if (document.hasFocus()) return;
  const body = `${tabTitle(t)}: ${msg}`;
  invoke('attention', { title: 'feather-code', body }).catch(() => {
    if ('Notification' in window && Notification.permission === 'granted') new Notification('feather-code', { body });
  });
}

const err = (e, t = activeTab()) => { if (t) row(t, 'err', 'error', h('div', { class: 'body', text: String(e) })); };

async function ensureStarted(t) {
  if (t.sid) return true;
  const opts = {
    effort: t.backend === 'acp' ? '' : t.effort,
    backend: t.backend, cwd: t.cwd, model: t.backend === 'acp' ? '' : t.model,
    permissionMode: t.backend === 'claude' ? t.mode : '', resume: t.resume || '',
    program: t.backend === 'claude' ? cfg.claude_path : t.backend === 'codex' ? cfg.codex_path : cfg.acp_command,
    extraArgs: splitArgs(t.backend === 'claude' ? cfg.claude_args : t.backend === 'codex' ? cfg.codex_args : ''),
    sandbox: t.backend === 'codex' ? t.mode : '',
    mcpConfig: '', strictMcp: false,
  };
  if (t.backend === 'claude' && cfg.mcp_enabled) {
    try { opts.mcpConfig = await invoke('mcp_write', { servers: cfg.mcp }); opts.strictMcp = !!cfg.mcp_strict; } catch (e) { err(e, t); }
  }
  // Fields Rust expects in snake_case.
  const o = { backend: opts.backend, cwd: opts.cwd, model: opts.model, effort: opts.effort, permission_mode: opts.permissionMode, resume: opts.resume,
    program: opts.program, extra_args: opts.extraArgs, mcp_config: opts.mcpConfig, strict_mcp: opts.strictMcp, sandbox: opts.sandbox,
    agent: t.backend === 'claude' ? t.agent || '' : '' };
  // A fork resumes the saved conversation under a new id (Claude only; the menus offer it nowhere else).
  if (t.fork && t.backend === 'claude' && t.resume) o.extra_args = [...o.extra_args, '--fork-session'];
  try {
    t.sid = await invoke('start_session', { opts: o });
  } catch (e) { err(e, t); return false; }
  t.fork = false;
  t.ui.log.querySelector('.target')?.remove();
  resetLive(t);   // a new process: whatever ran in the last one is gone
  bySid.set(t.sid, t);
  t.ui.backend.disabled = true;
  t.ui.path.disabled = true;
  fillModes(t);
  return true;
}

const splitArgs = (s) => (s || '').match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g)?.map((a) => a.replace(/^["']|["']$/g, '')) || [];

/** The composer's Enter: takes the text and the attachments. While the agent works the message is queued. */
async function send(t, text) {
  text = (text ?? t.ui.ta.value).trim();
  const atts = t.atts;
  if (!text && !atts.length) return;
  t.atts = [];
  renderAtts(t);
  t.ui.ta.value = ''; t.stash = null;
  if (text) remember(t, text);
  t.ui.ta.oninput();
  if (busy(t)) return enqueue(t, { text, atts });
  return dispatch(t, text, atts);
}

/** Keeps a sent message for ArrowUp (the last 100, no repeats in a row). */
function remember(t, text) {
  if (t.sent[t.sent.length - 1] !== text) { t.sent.push(text); if (t.sent.length > 100) t.sent.shift(); }
  t.hix = t.sent.length;
}
/** ArrowUp (-1) / ArrowDown (+1) in the message box: older and newer sent messages, then back to the draft. */
function walkSent(t, d) {
  const ta = t.ui.ta;
  if (t.hix >= t.sent.length) t.stash = ta.value;
  t.hix = Math.max(0, Math.min(t.sent.length, t.hix + d));
  ta.value = t.hix >= t.sent.length ? t.stash ?? '' : t.sent[t.hix];
  ta.oninput();
  // Going back leaves the caret at the start so Up keeps going; coming forward leaves it at the end.
  const at = d < 0 ? 0 : ta.value.length;
  ta.setSelectionRange(at, at);
}

/** A message typed while the agent works: drawn at the bottom of the log as queued, sent when the turn ends. */
function enqueue(t, { text, atts }) {
  const r = userRow(t, text, atts.filter(isImg), atts.filter((a) => !isImg(a)));
  r.classList.add('queued');
  r.querySelector('.lbl').textContent = 'queued';
  const q = { text, atts, r };
  r.append(h('button', { class: 'qx', text: 'cancel', title: 'Take it back into the message box', onclick: () => {
    const i = t.queue.indexOf(q);
    if (i >= 0) t.queue.splice(i, 1);
    r.remove();
    backToComposer(t, [q]);
    renderTabs();
  } }));
  t.queue.push(q);
  t.ui.log.appendChild(r);   // after any earlier queued message (row() put it above the first)
  t.ui.log.scrollTop = t.ui.log.scrollHeight;
  renderTabs();
}

/** Queued messages go back into the message box, oldest first, ahead of whatever is typed there. */
function backToComposer(t, qs) {
  if (!qs.length) return;
  const ta = t.ui.ta;
  ta.value = [...qs.map((q) => q.text), ta.value].filter(Boolean).join('\n\n');
  ta.oninput();
  giveBack(t, qs.flatMap((q) => q.atts));
}
/** Interrupt, exit or restart: nothing queued is sent; it all comes back to the message box. */
function unqueue(t) {
  if (!t.queue.length) return;
  const qs = t.queue.splice(0);
  for (const q of qs) q.r.remove();
  backToComposer(t, qs);
  renderTabs();
}

/** Draws the message (or reuses its queued row) and sends it. A failed send puts the attachments back. */
async function dispatch(t, text, atts = [], queuedRow = null) {
  const sentRow = queuedRow || userRow(t, text, atts.filter(isImg), atts.filter((a) => !isImg(a)));
  if (queuedRow) {
    // The queued row becomes the sent message, at the end of the log (below the turn it waited for).
    queuedRow.classList.remove('queued');
    queuedRow.querySelector('.lbl').textContent = 'you';
    queuedRow.querySelector('.qx')?.remove();
    t.ui.log.insertBefore(queuedRow, logTail(t));
    t.work = null;
  }
  if (!t.title) t.title = (text || atts[0]?.name || '').slice(0, 60);
  const fail = () => {
    sentRow.remove();
    unqueue(t);
    backToComposer(t, [{ text, atts }]);
    if (t.backend === 'codex' && t.sid) {
      const id = t.sid;
      bySid.delete(id);
      t.sid = null;
      t.resume = t.nativeId;
      invoke('stop_session', { id }).catch(() => {});
    }
    t.ui.backend.disabled = t.ui.path.disabled = !!t.sid;
    setState(t, 'idle');
    return false;
  };
  setState(t, 'running');
  t.ui.backend.disabled = t.ui.path.disabled = true;
  if (!(await ensureStarted(t))) return fail();
  try {
    await t.effortUpdate;
    await invoke('send_message', { id: t.sid, text,
      attachments: atts.map((a) => ({ path: a.isDir ? a.path.replace(/\/?$/, '/') : a.path, mime: a.isDir ? '' : a.mime || '', name: a.name })) });
  } catch (e) { err(e, t); return fail(); }
  t.ui.log.scrollTop = t.ui.log.scrollHeight;
  return true;
}

function interrupt(t) {
  if (!t.sid) return;
  unqueue(t);
  invoke('interrupt', { id: t.sid }).catch((e) => err(e, t));
  row(t, 'note', '·', h('div', { class: 'body', text: 'interrupted' }));
}

const histTitle = (it) => cfg.side_titles?.[it.native_id] || it.title || it.native_id;

/** Opens a saved session in `pane` (one past the last pane splits), at `index` of its tabs if given. A fork is
 *  always a new tab that resumes the saved conversation under a new id. Returns the tab. */
async function openHistory(item, pane = focusPane, { fork = false, index } = {}) {
  if (!fork) for (const t of tabs.values()) if (t.nativeId === item.native_id) {
    if (index != null || pane !== paneOf(t.id)) placeTab(t.id, pane, index ?? Infinity); else openTab(t);
    return t;
  }
  const title = histTitle(item);
  const t = newTab({ backend: item.backend, cwd: item.cwd, resume: item.native_id, title: fork ? `fork: ${title}` : title, historyPath: item.path || '' });
  t.state = 'saved';
  if (fork) { t.fork = true; t.nativeId = ''; }
  openTab(t, pane);
  if (index != null) placeTab(t.id, paneOf(t.id), index);
  if (item.path) await replayInto(t, item.path);
  else row(t, 'note', '·', h('div', { class: 'body', text: 'no saved transcript found: your next message continues the conversation as a new session' }));
  return t;
}

function showSessionTarget(t) {
  t.ui.log.querySelector('.target')?.remove();
  const message = t.fork ? 'Your next message forks the Claude conversation.' : t.resume ? 'Your next message resumes ' + backendLabel(t.backend) + '.'
    : 'Your next message starts a new ' + backendLabel(t.backend) + ' chat. The Claude transcript above stays local.';
  row(t, 'note target', '·', h('div', { class: 'body', text: message }));
}

/** Plays a transcript into a tab's log, then notes that the next message resumes it. */
async function replayInto(t, path) {
  const rid = `h${t.id}`;
  bySid.set(rid, t);
  try { await invoke('load_history', { path, sid: rid }); } catch (e) { err(e, t); }
  // Replayed events arrive after the call returns; note the end once they are in.
  setTimeout(() => {
    bySid.delete(rid);
    settleWork(t);
    if (t.sid) return;
    if (t.sourceId && t.backend !== 'claude') showSessionTarget(t);
    else row(t, 'note target', '·', h('div', { class: 'body', text: t.fork ? 'saved session: your next message continues it as a new session'
      : 'saved session: your next message resumes it' }));
    t.ui.log.scrollTop = t.ui.log.scrollHeight;
  }, 400);
}

// ---------------------------------------------------------------- closed tabs, and the tabs of the last run
const closed = [];        // snapshots of closed tabs, newest last (Ctrl+Shift+T)
const MAX_CLOSED = 20;
/** Worth keeping: it has a conversation or something typed. A fresh, empty tab is not. */
const keepable = (t) => !!(t.nativeId || t.resume || t.historyPath || t.ui.ta.value.trim());
/** What it takes to bring a tab back: no process, no log; the transcript is replayed from disk. */
function snapTab(t) {
  return { backend: t.backend, cwd: t.cwd, model: t.model, effort: t.effort, mode: t.mode, resume: t.nativeId || t.resume || '', title: t.title,
    selections: t.selections, sourceId: t.sourceId, historyPath: t.historyPath || '', draft: t.ui.ta.value, agent: t.agent || '', fork: !!(t.fork && !t.nativeId) };
}

/** Makes a tab from a snapshot (not placed in a pane). Lazy: its transcript is replayed the first time it is shown. */
function tabFromSnap(s, { lazy = false } = {}) {
  // Older tabs could carry the Claude transcript's ID into a different CLI.
  if (s.backend !== 'claude' && s.resume && s.historyPath?.endsWith('/' + s.resume + '.jsonl')) {
    s = { ...s, sourceId: s.resume, resume: '', fork: false };
    // The previous UI suggested this single hard-coded ID even on accounts without it.
    if (s.backend === 'codex' && s.model === 'gpt-5.2-codex' && detected.codex_models?.length && !detected.codex_models.includes(s.model)) {
      s.model = cfg.codex_model;
    }
  }
  const t = newTab({ selections: s.selections, sourceId: s.sourceId, backend: s.backend, cwd: s.cwd, model: s.model, effort: s.effort, mode: s.mode, resume: s.resume, title: s.title,
    historyPath: s.historyPath, agent: s.agent });
  if (s.draft) { t.ui.ta.value = s.draft; t.ui.ta.oninput(); }
  if (s.resume) t.state = 'saved';
  if (s.fork) { t.fork = true; t.nativeId = ''; }
  if (lazy) t.pendingReplay = s; else replaySnap(t, s);
  return t;
}
/** Replays a restored tab's transcript (found by its id if the path was not known), or says there is none. */
async function replaySnap(t, s) {
  if (!s.resume && !s.sourceId) return;
  const path = s.historyPath || (s.backend === 'claude' ? await invoke('find_transcript', { nativeId: s.resume }).catch(() => null) : null);
  if (t.released) return;
  if (path) { if (!t.historyPath) t.historyPath = path; await replayInto(t, path); }
  else row(t, 'note', '·', h('div', { class: 'body', text: `restored: no saved transcript here; your next message resumes ${s.resume}` }));
}

/** Brings a snapshot back as a tab in `pane`; a session that is already open is just shown. */
function restoreTab(s, pane = focusPane) {
  const open = s.resume && !s.fork && [...tabs.values()].find((x) => x.nativeId === s.resume);
  if (open) { openTab(open); return open; }
  const t = tabFromSnap(s);
  openTab(t, Math.min(pane ?? focusPane, panes.length - 1));
  return t;
}
function reopenClosed() {
  const s = closed.pop();
  if (s) restoreTab(s, s.pane); else toast('no closed tabs');
}
function closedPalette() {
  if (!closed.length) { toast('no closed tabs'); return; }
  palette(closed.slice().reverse().map((s) => ({ t: s.title || tabTitle({ cwd: s.cwd }), k: (s.cwd || '').replace(home.dir, '~'), g: backendLabel(s.backend),
    run: () => { const i = closed.indexOf(s); if (i >= 0) closed.splice(i, 1); restoreTab(s, s.pane); saveState(); } })),
  { placeholder: 'Reopen a closed tab' });
}

// The open tabs, saved to state.json (not config.json) so the next start can bring them back.
function snapshot() {
  return JSON.stringify({ v: 1, focus: focusPane, closed, panes: panes.map((p) => {
    const keep = p.tabs.map((id) => tabs.get(id)).filter((t) => t && keepable(t));
    return { active: Math.max(0, keep.findIndex((t) => t.id === p.active)), tabs: keep.map(snapTab) };
  }) });
}
let lastState = '', stateTimer = 0, stateReady = false;
function saveState(now = false) {
  if (!stateReady) return;   // not before the last run's tabs are back: an early save would overwrite them
  clearTimeout(stateTimer);
  const write = () => {
    const text = snapshot();
    if (text === lastState) return;
    lastState = text;
    invoke('write_state', { text }).catch(() => {});
  };
  if (now) write(); else stateTimer = setTimeout(write, 500);
}
/** On start: the last run's tabs, each lazy (no process, no replay until it is shown). Returns whether any came back. */
async function restoreSession() {
  let st = null;
  try { st = JSON.parse(await invoke('read_state') || 'null'); } catch { st = null; }
  if (!st || st.v !== 1) return false;
  if (Array.isArray(st.closed)) closed.push(...st.closed.filter((s) => s && typeof s === 'object').slice(-MAX_CLOSED));
  if (cfg.restore_tabs === 'no' || cfg.restore_tabs === false) return false;
  let any = false;
  (Array.isArray(st.panes) ? st.panes : []).slice(0, MAX_PANES).forEach((sp) => {
    const list = (Array.isArray(sp?.tabs) ? sp.tabs : []).filter((s) => s && typeof s === 'object');
    if (!list.length) return;
    if (any && panes.length < MAX_PANES) panes.push({ tabs: [], active: null });
    const p = panes[panes.length - 1];
    for (const s of list) p.tabs.push(tabFromSnap(s, { lazy: true }).id);
    p.active = p.tabs[Math.min(Math.max(0, sp.active | 0), p.tabs.length - 1)];
    any = true;
  });
  if (!any) return false;
  focusPane = Math.min(Math.max(0, st.focus | 0), panes.length - 1);
  render();
  return true;
}

// ---------------------------------------------------------------- subagents: lanes, background tasks, attention
// An Agent (Task) call is a lane: a foldable part of the log that holds the subagent's own steps. Rows find their lane
// by parent id, so parallel and nested agents each get their own. Background agents and shell tasks stay listed (the
// sidebar, the tab strip, the status bar) until the CLI says they ended or the process goes.
const isAgentTool = (name, input) => /^(Agent|Task)$/.test(name) && !!input && typeof input === 'object' && ('prompt' in input || 'subagent_type' in input);
const LIVE = new Set(['running', 'bg']);
const liveLanes = new Set();   // lanes still going, in any tab: the one timer runs only while there are some
let laneTimer = 0;
const MAX_OUT = 60000;
const cutText = (c) => c.length > MAX_OUT ? c.slice(0, MAX_OUT) + '\n… (cut)' : c;

function agentLane(t, ev, parent) {
  const inp = ev.input || {};
  const L = { id: ev.id, t, type: String(inp.subagent_type || 'agent'), desc: String(inp.description || inp.name || ''), prompt: String(inp.prompt || ''),
    status: 'running', bg: !!inp.run_in_background, tools: 0, tokens: 0, ms: 0, t0: Date.now(), taskId: null, summary: '', result: '',
    outputFile: '', replayed: !!ev.replay, loaded: !ev.replay };
  L.ty = h('span', { class: 'ty', text: L.type, title: inp.model ? `model ${inp.model}` : null });
  L.ds = h('span', { class: 'ds', text: L.desc });
  L.spin = h('span', { class: 'spin' });
  L.lv = h('span', { class: 'lv' });
  L.st = h('span', { class: 'st' });
  const lh = h('div', { class: 'lh', title: 'Show or hide what this agent did · right-click for actions' },
    h('span', { class: 'name', text: 'Agent' }), L.ty, L.ds, L.spin, L.lv, L.st);
  const prompt = L.prompt ? h('div', { class: 'prompt', text: L.prompt, title: 'The agent’s instructions: click to show all' }) : null;
  if (prompt) prompt.onclick = () => prompt.classList.toggle('open');
  L.kids = h('div', { class: 'kids' });
  L.res = h('div', { class: 'res' });
  L.el = h('div', { class: 'lane running', 'data-lane': ev.id }, lh, h('div', { class: 'lb' }, prompt, L.kids, L.res));
  lh.onclick = () => openLane(t, L, !L.el.classList.contains('open'));
  const r = row(t, 'tool agent pending', 'agent', h('div', { class: 'lbody' }, L.el), parent);
  r._laneOf = L;
  L.r = r;
  t.tools.set(ev.id, { r, lane: L });
  t.lanes.set(ev.id, L);
  // A task_started can come before the tool call it belongs to.
  for (const [id, k] of t.tasks) if (k.tool_use_id === ev.id) { L.taskId = id; if (k.background) L.bg = true; }
  if (!L.replayed) watchLane(L);
  updLane(L);
}

/** Folds or unfolds a lane. A lane from a saved transcript loads the subagent's own transcript the first time. */
function openLane(t, L, open = true) {
  L.el.classList.toggle('open', open);
  if (open && !L.loaded) loadLane(t, L);
}

async function loadLane(t, L) {
  L.loaded = true;
  const path = await transcriptOf(t).catch(() => '');
  if (!path || t.released) return;
  const rid = `a${t.id}`;   // stays mapped until the tab closes (closeTab drops every id of the tab)
  bySid.set(rid, t);
  const wait = h('div', { class: 'row note' }, h('div', { class: 'lbl', text: '·' }), h('div', { class: 'body', text: 'loading the agent’s steps…' }));
  L.kids.append(wait);
  let n = 0;
  try { n = await invoke('load_subagents', { path, sid: rid, toolUseId: L.id }); } catch (e) { L.loaded = false; wait.lastChild.textContent = String(e); return; }
  // Replayed events arrive after the call returns.
  setTimeout(() => {
    wait.remove();
    for (const r of L.kids.querySelectorAll('.row.tool.pending')) if (!r._laneOf) r.classList.remove('pending');
    for (const x of t.lanes.values()) if (x.replayed && x.status === 'running' && L.el.contains(x.el)) finishLane(t, x, 'stopped', true);
    if (!n && !L.kids.childElementCount) L.kids.append(h('div', { class: 'row note' }, h('div', { class: 'lbl', text: '·' }),
      h('div', { class: 'body', text: 'no transcript of this agent’s steps was saved' })));
    updLane(L);
  }, 400);
}

function watchLane(L) {
  liveLanes.add(L);
  wantTimer();
}
function wantTimer() { if (!laneTimer) laneTimer = setInterval(tickLanes, 1000); }
function tickLanes() {
  for (const L of liveLanes) if (!LIVE.has(L.status) || L.t.released) liveLanes.delete(L); else updLane(L);
  const items = $('#side-list').querySelectorAll('.item.task[data-t0]');
  for (const el of items) el.lastChild.textContent = elapsed(+el.dataset.t0);
  if (!liveLanes.size && !items.length) { clearInterval(laneTimer); laneTimer = 0; }
}
function elapsed(t0) {
  const s = Math.max(0, Math.round((Date.now() - t0) / 1000));
  return s < 60 ? `${s}s` : s < 3600 ? `${Math.floor(s / 60)}m${String(s % 60).padStart(2, '0')}` : `${Math.floor(s / 3600)}h${String(Math.floor(s / 60) % 60).padStart(2, '0')}`;
}

/** What a lane is doing now: its running step, else what the CLI summarised, else its result's first line. */
function laneLive(L) {
  const p = [...L.kids.querySelectorAll(':scope > .row.tool.pending')].pop();
  if (p) return p._laneOf ? `${p._laneOf.type}  ${p._laneOf.desc}` : (p.querySelector('.head')?.textContent || '').trim();
  const res = L.result.trim().split('\n')[0].replace(/[*_`#>]+/g, '').trim();
  return (LIVE.has(L.status) ? L.summary || res : res || L.summary) || { bg: 'working in the background', stopped: 'stopped' }[L.status] || '';
}
/** The lane as one line, for the work bubble's live line. */
const laneLine = (L) => { const lv = laneLive(L); return `${L.type}  ${L.desc}${lv ? '  ·  ' + lv : ''}`; };

function updLane(L) {
  const live = LIVE.has(L.status);
  for (const s of ['running', 'bg', 'done', 'err', 'stopped']) L.el.classList.toggle(s, L.status === s);
  L.spin.hidden = !live;
  const ms = live ? Math.max(L.ms, Date.now() - L.t0) : L.ms;
  L.st.textContent = [plural(L.tools, 'tool'), L.tokens ? `${(L.tokens / 1000).toFixed(1)}k tok` : '', ms ? `${Math.round(ms / 1000)} s` : ''].filter(Boolean).join(' · ');
  L.lv.textContent = laneLive(L);
  if (L.r?._g && L.r.classList.contains('pending')) updWork(L.r._g);
}

/** The result of the lane, as Markdown at the lane's end (with any images it returned). */
function showLaneResult(t, L, text, images = [], isErr = false) {
  L.result = text;
  const body = isErr ? h('div', { class: 'body', text: cutText(text) }) : h('div', { class: 'body md', html: md(cutText(text)) });
  L.res.replaceChildren(h('div', { class: 'row text sub-result' + (isErr ? ' err' : '') }, h('div', { class: 'lbl', text: isErr ? 'failed' : L.type }),
    h('div', {}, body, images.length ? thumbsEl(t, images) : null)));
}

/** The Agent call's own tool_result: the subagent's answer, or (background) that it was launched. */
function laneResult(t, L, ev) {
  const m = ev.meta || {};
  if (m.totalTokens != null) L.tokens = m.totalTokens;
  if (m.totalToolUseCount != null) { L.tools = Math.max(L.tools, m.totalToolUseCount); L.metaTools = true; }
  if (m.totalDurationMs != null) L.ms = m.totalDurationMs;
  if (m.outputFile) L.outputFile = m.outputFile;
  if (m.agentType && L.type === 'agent') { L.type = m.agentType; L.ty.textContent = L.type; }
  if (m.resolvedModel) L.ty.title = `model ${m.resolvedModel}`;
  L.r.classList.remove('pending');
  if (m.status === 'async_launched') {
    L.bg = true;
    if (ev.replay) { L.summary = 'ran in the background'; finishLane(t, L, 'done', true); return; }
    L.status = 'bg';
    watchLane(L);
    updLane(L);
    if (L.r._g) updWork(L.r._g);
    if (L.r._lane) updLane(L.r._lane);
    renderTabs(); renderSide(); renderStatus();
    return;
  }
  if (ev.is_error) L.r.classList.add('err');
  showLaneResult(t, L, String(ev.content ?? ''), imgList(ev.images), !!ev.is_error);
  finishLane(t, L, ev.is_error ? 'err' : 'done', !!ev.replay);
}

/** A lane is over: done, err or stopped. Its own steps are over too (a nested agent still in the background is not). */
function finishLane(t, L, status, quiet = false) {
  const was = L.status;
  L.status = status;
  liveLanes.delete(L);
  if (!L.ms && !L.replayed && LIVE.has(was)) L.ms = Date.now() - L.t0;
  L.r.classList.remove('pending');
  for (const r of L.kids.querySelectorAll(':scope > .row.tool.pending')) if (!r._laneOf) r.classList.remove('pending');
  updLane(L);
  if (L.r._g) updWork(L.r._g);
  if (L.r._lane) updLane(L.r._lane);
  if (!quiet) { renderTabs(); renderSide(); renderStatus(); }
}

/** The process went (exit, restart, a new start): nothing that ran in it is still running. */
function resetLive(t) {
  t.acpEffort = null;
  t.claudeEfforts = null;
  fillEfforts(t);
  t.bg.clear();
  for (const L of t.lanes.values()) if (LIVE.has(L.status)) finishLane(t, L, 'stopped', true);
  for (const k of t.tasks.values()) if (k.status === 'running') k.status = 'stopped';
}

const laneOfTask = (t, id) => {
  const k = t.tasks.get(id);
  return (k?.tool_use_id && t.lanes.get(k.tool_use_id)) || [...t.lanes.values()].find((L) => L.taskId === id) || null;
};

/** task events: start / progress / update / end of a subagent, a background shell, a monitor. */
function onTask(t, ev) {
  const id = ev.task_id;
  if (!id) return;
  const k = t.tasks.get(id) || { task_id: id, status: 'running', t0: Date.now() };
  t.tasks.set(id, k);
  if (ev.tool_use_id) k.tool_use_id = ev.tool_use_id;
  const L = (k.tool_use_id && t.lanes.get(k.tool_use_id)) || [...t.lanes.values()].find((x) => x.taskId === id) || null;
  if (L) L.taskId = id;
  const take = (fields) => { for (const f of fields) if (ev[f] != null) k[f] = ev[f]; };
  if (ev.op === 'start') {
    take(['description', 'subagent_type', 'task_type', 'background', 'depth', 'parent_task', 'workflow', 'ambient']);
    if (L && ev.background) L.bg = true;
  } else if (ev.op === 'progress') {
    take(['description', 'tokens', 'tools', 'ms', 'last_tool', 'summary']);
    if (L) {
      if (ev.tokens != null) L.tokens = ev.tokens;
      if (ev.tools != null) L.tools = Math.max(L.tools, ev.tools);
      if (ev.ms != null) L.ms = ev.ms;
      if (ev.summary) L.summary = String(ev.summary);
      updLane(L);
    }
  } else if (ev.op === 'update') {
    const p = ev.patch || {};
    if (p.description != null) k.description = p.description;
    if (p.error) k.error = String(p.error);
    if (p.is_backgrounded) {
      k.background = true;
      if (L?.status === 'running') { L.bg = true; L.status = 'bg'; L.r.classList.remove('pending'); if (L.r._g) updWork(L.r._g); updLane(L); }
    }
    const st = { killed: 'stopped', failed: 'err', completed: 'done' }[p.status];
    if (st) endTask(t, k, L, st, k.error || '');
  } else if (ev.op === 'end') {
    take(['summary', 'output_file', 'tokens', 'tools', 'ms']);
    endTask(t, k, L, ev.status === 'completed' ? 'done' : ev.status === 'failed' ? 'err' : 'stopped', String(ev.summary || ''));
  }
  renderTabs(); renderSide(); renderStatus();
}

/** A task ended (task_updated and task_notification can both say so: the second only fills in what is missing). */
function endTask(t, k, L, st, text) {
  const first = k.status === 'running';
  if (first) k.status = st;
  t.bg.delete(k.task_id);
  if (L) {
    if (k.tokens != null) L.tokens = k.tokens;
    if (k.tools != null) L.tools = Math.max(L.tools, k.tools);
    if (k.ms != null) L.ms = k.ms;
    if (k.output_file) L.outputFile = k.output_file;
    if (!L.result && text) showLaneResult(t, L, text, [], st === 'err');
    // A foreground agent ends with its tool_result; only a background one (or a failed or stopped one) ends here.
    if (LIVE.has(L.status) && (L.status === 'bg' || st !== 'done')) finishLane(t, L, st, true); else updLane(L);
  }
  if (!first || k.ambient) return;
  const word = st === 'done' ? 'completed' : st === 'err' ? 'failed' : 'stopped';
  const what = k.description || k.subagent_type || k.task_type || 'task';
  if (!L) {
    const out = k.output_file || '';
    row(t, 'note bgnote', 'bg', h('div', { class: 'body' }, `${what}  ${word}${text ? ' · ' + text.split('\n')[0] : ''}`,
      out ? ['  ', h('a', { href: out, title: out, text: 'output' })] : null));
  }
  if (k.background || L?.bg) notify(t, `${what} ${word}`);
}

/** background_tasks_changed: the whole live set, every time. A background lane that drops out of it has ended. */
function onTasks(t, ev) {
  const old = t.bg;
  t.bg = new Map((Array.isArray(ev.tasks) ? ev.tasks : []).filter((x) => x?.task_id && !x.ambient).map((x) => [x.task_id, x]));
  for (const id of old.keys()) if (!t.bg.has(id)) {
    const L = laneOfTask(t, id);
    // Normally the task's own end event finishes it; this is the fallback when that never comes.
    if (L?.status === 'bg') setTimeout(() => { if (L.status === 'bg' && !t.bg.has(id)) finishLane(t, L, 'done'); }, 3000);
  }
  if (t.bg.size) wantTimer();
  renderTabs(); renderSide(); renderStatus();
}

/** What runs in a tab now, besides its main thread: live lanes and background tasks, once each. */
function liveTasks(t) {
  const out = new Map();
  for (const x of t.bg.values()) {
    const k = t.tasks.get(x.task_id);
    // No task_started seen (it links task and tool call): match a live lane by what it says it does.
    let L = laneOfTask(t, x.task_id);
    if (!L) {
      L = [...t.lanes.values()].find((y) => !y.taskId && LIVE.has(y.status) && y.desc === (x.description || '') && (!x.subagent_type || y.type === x.subagent_type)) || null;
      if (L) L.taskId = x.task_id;
    }
    out.set(x.task_id, { taskId: x.task_id, type: x.subagent_type || x.task_type || k?.subagent_type || 'task',
      desc: x.description || k?.description || '', t0: k?.t0 || L?.t0 || 0, lane: L, bg: true });
  }
  for (const L of t.lanes.values()) {
    if (!LIVE.has(L.status) || (L.taskId && t.tasks.get(L.taskId)?.ambient)) continue;
    const id = L.taskId || L.id;
    if (out.has(id)) { out.get(id).lane = L; continue; }
    out.set(id, { taskId: L.taskId, type: L.type, desc: L.desc, t0: L.t0, lane: L, bg: L.status === 'bg' });
  }
  return [...out.values()];
}

/** Scrolls a log so that `el` (however deeply nested) sits near the top. */
function scrollToEl(log, el) {
  const y = el.getBoundingClientRect().top - log.getBoundingClientRect().top + log.scrollTop;
  log.scrollTop = Math.max(0, y - 40);
}

/** Shows a lane: unfolds the bubble and every lane around it, then scrolls to it. */
function showLane(t, L) {
  for (let e = L.el.parentElement; e && e !== t.ui.log; e = e.parentElement) {
    if (e.classList.contains('bubble')) e.classList.add('open');
    else if (e.classList.contains('lane')) { const o = t.lanes.get(e.dataset.lane); if (o) openLane(t, o); }
  }
  openLane(t, L);
  requestAnimationFrame(() => {
    scrollToEl(t.ui.log, L.r);
    L.el.classList.add('hl');
    setTimeout(() => L.el.classList.remove('hl'), 1200);
  });
}

function goTask(t, x) {
  openTab(t);
  const L = x.lane || (x.taskId && laneOfTask(t, x.taskId));
  if (L) showLane(t, L); else toast(`${x.type}: ${x.desc || x.taskId}${x.bg ? ' (in the background)' : ''}`, 3000);
}

async function stopTask(t, id) {
  if (!t.sid || !id) return;
  try { await invoke('task_action', { id: t.sid, action: 'stop', taskId: id }); toast('asked it to stop'); } catch (e) { err(e, t); }
}
async function backgroundWork(t, toolUseId = '') {
  if (!t?.sid) { toast('nothing is running'); return; }
  try { await invoke('task_action', { id: t.sid, action: 'background', taskId: toolUseId }); toast('sent to the background'); } catch (e) { err(e, t); }
}
const openOut = (p) => invoke('open_external', { target: p }).catch((e) => toast(String(e), 3000));

/** The menu of a lane's head line. */
function laneMenuItems(t, L) {
  const live = LIVE.has(L.status);
  return [
    { t: L.el.classList.contains('open') ? 'Fold' : 'Unfold', run: () => openLane(t, L, !L.el.classList.contains('open')) },
    '-',
    { t: 'Stop this agent', danger: true, disabled: !live || !L.taskId || !t.sid, run: () => stopTask(t, L.taskId) },
    { t: 'Send to the background', disabled: L.status !== 'running' || !t.sid || t.backend !== 'claude', run: () => backgroundWork(t, L.id) },
    '-',
    { t: 'Copy result', disabled: !L.result, run: () => copy(L.result) },
    { t: 'Copy prompt', disabled: !L.prompt, run: () => copy(L.prompt) },
    { t: 'Open output file', disabled: !L.outputFile, run: () => openOut(L.outputFile) },
  ];
}

/** The menu of a sidebar task row. */
function taskMenuItems(t, x) {
  const L = x.lane || (x.taskId && laneOfTask(t, x.taskId)) || null;
  const out = L?.outputFile || (x.taskId && t.tasks.get(x.taskId)?.output_file) || '';
  return [
    { t: 'Go to', run: () => goTask(t, x) },
    { t: 'Stop', danger: true, disabled: !x.taskId || !t.sid, run: () => stopTask(t, x.taskId) },
    L ? { t: 'Send to the background', disabled: L.status !== 'running' || !t.sid, run: () => backgroundWork(t, L.id) } : null,
    L ? { t: 'Copy result', disabled: !L.result, run: () => copy(L.result) } : null,
    { t: 'Open output file', disabled: !out, run: () => openOut(out) },
  ].filter(Boolean);
}

// ---- attention: which tabs need the person, and getting there
let flashTimer = 0;
function flashTabs() {
  const el = $('#st-tabs');
  if (!el) return;
  el.classList.add('flash');
  clearTimeout(flashTimer);
  flashTimer = setTimeout(() => el.classList.remove('flash'), 3000);
}

/** The status bar's overview of every tab: how many work, how many wait for an answer, what they cost together. */
function renderAllTabs() {
  const el = $('#st-tabs');
  if (!el) return;
  let run = 0, wait = 0, unread = 0, cost = 0, bg = 0;
  for (const x of tabs.values()) {
    if (x.perms.size) wait++; else if (x.state === 'running') run++;
    if (x.unread && !x.perms.size) unread++;
    bg += x.bg.size;
    cost += x.cost || 0;
  }
  const bits = [];
  if (run) bits.push(`${run} running`);
  if (wait) bits.push(`${wait} waiting`);
  if (unread) bits.push(`${unread} unread`);
  if (bg) bits.push(`${bg} bg`);
  if (cost && tabs.size > 1) bits.push(`$${cost.toFixed(3)} all tabs`);
  el.textContent = bits.join(' · ');
  el.classList.toggle('need', wait > 0);
  el.title = `Every tab. ${key('Ctrl+J')} or a click goes to the tab that needs you`;
}

/** Ctrl+J: the next tab (after the shown one, round) that waits for a permission, else the next unread one. */
function jumpAttention() {
  const order = panes.flatMap((p) => p.tabs).filter((id) => tabs.has(id));
  const cur = activeTab();
  const i0 = order.indexOf(cur?.id);
  const rot = [...order.slice(i0 + 1), ...order.slice(0, i0 + 1)].map((id) => tabs.get(id));
  const x = rot.find((y) => y.perms.size) || rot.find((y) => y.unread && y !== cur);
  if (!x) { toast('no tab needs you'); return; }
  openTab(x);
  requestAnimationFrame(() => {
    const r = [...x.ui.log.querySelectorAll('.row.perm:not(.done)')].pop();
    if (r) scrollToEl(x.ui.log, r); else x.ui.log.scrollTop = x.ui.log.scrollHeight;
  });
}

/** Every live agent and task in every tab, as a palette. */
function tasksPalette() {
  const items = [];
  for (const x of tabs.values()) for (const y of liveTasks(x)) items.push({ t: `${y.type}  ${y.desc}`, k: tabTitle(x), g: y.bg ? 'bg' : 'agent', run: () => goTask(x, y) });
  if (!items.length) { toast('no agents or background tasks are running'); return; }
  palette(items, { placeholder: 'Go to a running agent or task' });
}

// ---- agent definitions: claude --agent for a new tab
/** Agents a Claude tab can run as: ~/.claude/agents and the project's .claude/agents (read in Rust), plus the
 *  plugin and built-in ones Claude listed at a start (cfg.agent_cache). Files win on a name clash. */
function agentChoices(t) {
  const m = new Map();
  for (const [name, a] of Object.entries(cfg.agent_cache || {})) m.set(name, { name, description: a?.description || '', model: a?.model || '', source: 'claude' });
  for (const a of t.agentFiles || []) if (a?.name) m.set(a.name, a);
  return [...m.values()].sort((a, b) => a.name.localeCompare(b.name));
}

async function refreshAgents(t) {
  if (t.backend === 'claude' && !t.sid) t.agentFiles = await invoke('list_agents', { cwd: t.cwd }).catch(() => t.agentFiles || []);
  fillAgents(t);
}

function fillAgents(t) {
  const s = t.ui?.agent;
  if (!s) return;
  const list = t.backend === 'claude' ? agentChoices(t) : [];
  if (t.agent && t.backend === 'claude' && !list.some((a) => a.name === t.agent)) list.unshift({ name: t.agent, description: '', model: '', source: '' });
  s.hidden = t.backend !== 'claude' || !list.length;
  s.disabled = !!t.sid;
  // Rebuilt only when the list changed: rebuilding a select that is open closes it.
  const sig = list.map((a) => [a.name, a.description, a.model, a.source].join('\t')).join('\n');
  if (s._sig !== sig) {
    s._sig = sig;
    s.replaceChildren(h('option', { value: '', text: 'no agent' }),
      ...list.map((a) => h('option', { value: a.name, text: a.name, title: [a.description, a.model, a.source].filter(Boolean).join(' · ') || null })));
  }
  s.value = t.agent || '';
  const cur = list.find((a) => a.name === t.agent);
  s.title = t.agent ? `Runs as the ${t.agent} agent${cur?.description ? ': ' + cur.description : ''} (claude --agent)` : 'Agent the session runs as (claude --agent)';
}

/** The init's agent list: kept per tab, and remembered so a new tab can offer them before its first start. */
function learnAgents(t, list) {
  t.agents = list;
  let changed = false;
  for (const a of list) {
    if (!a?.name) continue;
    const v = { description: String(a.description || '').split('\n')[0].slice(0, 200), model: String(a.model || '') };
    const o = cfg.agent_cache[a.name];
    if (!o || o.description !== v.description || o.model !== v.model) { cfg.agent_cache[a.name] = v; changed = true; }
  }
  const names = Object.keys(cfg.agent_cache);
  if (names.length > 200) { for (const n of names.slice(0, names.length - 200)) delete cfg.agent_cache[n]; changed = true; }
  if (!changed) return;
  saveCfg();
  for (const x of tabs.values()) if (!x.sid) fillAgents(x);
}

async function agentPalette() {
  const cur = activeTab();
  const cwd = cur?.cwd || cfg.cwd || home.dir;
  const files = await invoke('list_agents', { cwd }).catch(() => []);
  const list = agentChoices({ agentFiles: files });
  if (!list.length) { toast('no agents known yet: add some to ~/.claude/agents, or start a Claude tab once', 4000); return; }
  palette(list.map((a) => ({ t: a.name, k: (a.description || '').slice(0, 70), g: a.source || '',
    run: () => openTab(newTab({ backend: 'claude', cwd, agent: a.name })) })), { placeholder: 'New Claude tab running as the agent…' });
}

// ---------------------------------------------------------------- attachments, thumbnails, image viewer
// Image bytes cross the webview boundary raw (read_image / save_image), never as base64. The page keeps only small
// JPEG thumbnails, made lazily as they scroll into view; the full image exists only while the viewer shows it.
const MAX_ATTS = 20;
const isLinux = /Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent);
const MIMES = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', gif: 'image/gif', webp: 'image/webp', bmp: 'image/bmp', svg: 'image/svg+xml' };
const extOf = (p) => { const m = /\.([^./]+)$/.exec(p || ''); return m ? m[1].toLowerCase() : ''; };
const mimeOf = (p) => MIMES[extOf(p)] || '';
const baseName = (p) => String(p || '').replace(/\/+$/, '').split('/').pop() || p;
const isImg = (a) => !a.isDir && String(a.mime || '').startsWith('image/');
/** Images from an event ([{path, mime}]) as the rows and the viewer hold them. */
const imgList = (list) => (list || []).filter((i) => i?.path).map((i) => ({ path: i.path, mime: i.mime || mimeOf(i.path), name: baseName(i.path) }));
/** The drop position in CSS pixels: on Linux wry already reports logical pixels, though it labels them physical. */
const dropXY = (p) => { const d = isLinux ? 1 : devicePixelRatio || 1; return { x: (p?.position?.x || 0) / d, y: (p?.position?.y || 0) / d }; };

async function imageBlob(path, mime) {
  const buf = await invoke('read_image', { path });
  return new Blob([buf instanceof ArrayBuffer ? buf : new Uint8Array(buf)], { type: mime || mimeOf(path) });
}

// At most two images decode at once, so opening a long history full of screenshots stays smooth.
const thumbQ = [];
let thumbBusy = 0;
function pumpThumbs() {
  while (thumbBusy < 2 && thumbQ.length) {
    const job = thumbQ.shift();
    thumbBusy++;
    job().finally(() => { thumbBusy--; pumpThumbs(); });
  }
}

/** Downscales an image to at most `max` CSS px on a canvas and returns a small JPEG's object URL. */
async function makeThumb(t, blob, max = 160) {
  const u = URL.createObjectURL(blob);
  try {
    const img = new Image();
    img.src = u;
    await img.decode();
    const w = img.naturalWidth || max, hh = img.naturalHeight || max;
    const lim = max * Math.min(2, devicePixelRatio || 1);
    const s = Math.min(1, lim / w, lim / hh);
    const c = document.createElement('canvas');
    c.width = Math.max(1, Math.round(w * s)); c.height = Math.max(1, Math.round(hh * s));
    const g = c.getContext('2d');
    g.fillStyle = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim() || '#000';  // transparency
    g.fillRect(0, 0, c.width, c.height);
    g.drawImage(img, 0, 0, c.width, c.height);
    const out = await new Promise((res) => c.toBlob(res, 'image/jpeg', 0.82));
    if (!out) throw new Error('cannot draw this image');
    const url = URL.createObjectURL(out);
    if (t.released) URL.revokeObjectURL(url); else t.urls.add(url);
    return { url, w, h: hh };
  } finally { URL.revokeObjectURL(u); }
}

/** One thumbnail per image path per tab, made at most once (a failed one is tried again next time). */
function thumbFor(t, a) {
  let p = t.thumbs.get(a.path);
  if (!p) {
    p = new Promise((res, rej) => {
      thumbQ.push(async () => {
        try { if (t.released) throw new Error('tab closed'); res(await makeThumb(t, await imageBlob(a.path, a.mime))); } catch (e) { rej(e); }
      });
      pumpThumbs();
    });
    t.thumbs.set(a.path, p);
    p.catch(() => { if (t.thumbs.get(a.path) === p) t.thumbs.delete(a.path); });
  }
  return p;
}

// Thumbnails in the log are filled when they come near the screen; a hidden tab's never are until it is shown.
const thumbObs = new IntersectionObserver((ents) => {
  for (const e of ents) if (e.isIntersecting) { thumbObs.unobserve(e.target); e.target._fill?.(); }
}, { rootMargin: '200px' });

/** A thumbnail button in the log; a click opens the viewer on every image of the tab, in log order. */
function thumbEl(t, a) {
  const img = h('img', { alt: '', draggable: 'false' });
  const b = h('button', { class: 'thumb', title: a.path, onclick: (e) => {
    e.stopPropagation();
    const els = [...t.ui.log.querySelectorAll('.thumb')];
    viewImage(t, els.map((x) => x._img), Math.max(0, els.indexOf(b)));
  } }, img);
  b._img = a;
  b._fill = () => thumbFor(t, a).then((r) => { img.src = r.url; },
    (e) => { b.classList.add('broken'); b.replaceChildren(h('span', { class: 'ext', text: extOf(a.path) || 'img' })); b.title = `${a.path}\n${e}`; });
  thumbObs.observe(b);
  return b;
}
const thumbsEl = (t, list) => h('div', { class: 'thumbs' }, list.map((a) => thumbEl(t, a)));

/** The person's message: its text, then thumbnails of its images, then the other files as chips. */
function userRow(t, text, images = [], files = []) {
  const body = h('div', { class: 'ubody' },
    text ? h('div', { class: 'body', text }) : null,
    images.length ? thumbsEl(t, images) : null,
    files.length ? h('div', { class: 'files' }, files.map((f) => h('span', { class: 'att', title: f.path,
      onclick: () => invoke('open_external', { target: f.path }).catch((e) => toast(String(e), 3000)) },
    h('span', { class: 'ext', text: f.isDir ? 'dir' : extOf(f.path) || 'file' }), h('span', { class: 'n', text: f.name || baseName(f.path) })))) : null);
  const r = row(t, 'user', 'you', body);
  r._raw = () => text;
  r._files = [...images, ...files].map((f) => f.path);
  return r;
}

/** Adds files (absolute paths) to the composer. Folders and missing paths are checked in Rust. */
async function addFiles(t, paths) {
  paths = [...new Set((paths || []).filter((p) => typeof p === 'string' && p.startsWith('/')))];
  if (!paths.length) return;
  let st;
  try { st = await invoke('stat_paths', { paths }); } catch (e) { err(e, t); return; }
  if (st.length < paths.length) toast(`${plural(paths.length - st.length, 'path')} not found`, 3000);
  let over = 0;
  for (const s of st) {
    if (t.atts.some((a) => a.path === s.path)) continue;
    if (t.atts.length >= MAX_ATTS) { over++; continue; }
    t.atts.push({ path: s.path, name: baseName(s.path), mime: s.is_dir ? '' : s.mime || mimeOf(s.path), isDir: !!s.is_dir, size: s.size || 0 });
  }
  if (over) toast(`at most ${MAX_ATTS} attachments: ${plural(over, 'file')} left out`, 3000);
  renderAtts(t);
}

/** Pasted or dragged-in image data: saved to the image cache, then attached like a file. Big or unusual images are
 *  redrawn as a JPEG of at most 2000 px first, so they still go to the agent as an image. */
async function addBlobs(t, files) {
  const imgs = [...files].filter((f) => f.type.startsWith('image/'));
  if (imgs.length < files.length) toast('only images can be pasted; drop files to attach them', 3000);
  const paths = [];
  for (const f of imgs) {
    try {
      let blob = f, ext = { 'image/png': 'png', 'image/jpeg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp' }[f.type];
      if (!ext || f.size > 3.75 * 1024 * 1024) { blob = await reencode(f); ext = 'jpg'; }
      paths.push(await invoke('save_image', new Uint8Array(await blob.arrayBuffer()), { headers: { 'x-ext': ext } }));
    } catch (e) { err(e, t); }
  }
  await addFiles(t, paths);
  t.ui.ta.focus();
}
async function reencode(blob, max = 2000) {
  const u = URL.createObjectURL(blob);
  try {
    const img = new Image();
    img.src = u;
    await img.decode();
    const s = Math.min(1, max / img.naturalWidth, max / img.naturalHeight);
    const c = document.createElement('canvas');
    c.width = Math.max(1, Math.round(img.naturalWidth * s)); c.height = Math.max(1, Math.round(img.naturalHeight * s));
    const g = c.getContext('2d');
    g.fillStyle = '#fff'; g.fillRect(0, 0, c.width, c.height);
    g.drawImage(img, 0, 0, c.width, c.height);
    const out = await new Promise((res) => c.toBlob(res, 'image/jpeg', 0.9));
    if (!out) throw new Error('cannot convert this image');
    return out;
  } finally { URL.revokeObjectURL(u); }
}

async function pickFiles(t) {
  if (!t) return;
  let paths;
  try { paths = await invoke('pick_files', { cwd: t.cwd }); } catch (e) { err(e, t); return; }
  if (paths.length) await addFiles(t, paths);
  t.ui.ta.focus();
}

/** Rebuilds the composer's attachment chips. */
function renderAtts(t) {
  const box = t.ui.atts;
  box.hidden = !t.atts.length;
  const imgs = t.atts.filter(isImg);
  box.replaceChildren(...t.atts.map((a, i) => {
    let kid;
    if (isImg(a)) {
      kid = h('img', { alt: '', draggable: 'false', title: 'View', onclick: () => viewImage(t, imgs, imgs.indexOf(a)) });
      thumbFor(t, a).then((r) => { kid.src = r.url; }, () => kid.replaceWith(h('span', { class: 'ext', text: extOf(a.path) || 'img' })));
    } else kid = h('span', { class: 'ext', text: a.isDir ? 'dir' : extOf(a.path) || 'file' });
    return h('div', { class: 'att', title: a.path }, kid, h('span', { class: 'n', text: a.name }),
      h('button', { class: 'x', text: '×', title: 'Remove (Backspace in an empty message box)', onclick: () => { dropAtt(t, i); t.ui.ta.focus(); } }));
  }));
  t.ui.attBtn.textContent = t.atts.length ? `Attach · ${t.atts.length}` : 'Attach';
}

function dropAtt(t, i) {
  const [a] = t.atts.splice(i, 1);
  renderAtts(t);
  if (a) forgetThumb(t, a.path);
}

/** Frees a thumbnail nothing shows any more (a removed chip whose image was never sent). */
function forgetThumb(t, path) {
  const p = t.thumbs.get(path);
  if (!p || t.atts.some((a) => a.path === path) || [...t.ui.log.querySelectorAll('.thumb')].some((b) => b._img?.path === path)) return;
  t.thumbs.delete(path);
  p.then((r) => { URL.revokeObjectURL(r.url); t.urls.delete(r.url); }, () => {});
}

/** Puts attachments back in the composer (a failed or refused send), ahead of any added since. */
function giveBack(t, atts) {
  if (!atts?.length) return;
  t.atts = [...atts, ...t.atts.filter((a) => !atts.some((b) => b.path === a.path))].slice(0, MAX_ATTS);
  renderAtts(t);
}

/** Everything a closing tab holds outside its DOM: object URLs, pending thumbnails, an open viewer. */
function releaseTab(t) {
  t.released = true;
  for (const L of t.lanes.values()) liveLanes.delete(L);
  if (viewer?.t === t) closeOverlay();
  for (const b of t.ui.view.querySelectorAll('.thumb')) thumbObs.unobserve(b);
  for (const u of t.urls) URL.revokeObjectURL(u);
  t.urls.clear();
  t.thumbs.clear();
}

// ---- the viewer: fit, wheel zoom about the cursor, drag to pan, 100%, the tab's other images with the arrows
let viewer = null;
function viewImage(t, list, index = 0) {
  list = (list || []).filter(Boolean);
  if (!list.length) return;
  const img = h('img', { alt: '', draggable: 'false' });
  const msg = h('div', { class: 'vmsg' });
  const nav = (d, text) => h('button', { class: 'vnav ' + (d < 0 ? 'prev' : 'next'), text, title: d < 0 ? 'Previous (←)' : 'Next (→)', hidden: list.length < 2,
    onpointerdown: (e) => e.stopPropagation(), onclick: (e) => { e.stopPropagation(); go(d); } });
  const stage = h('div', { class: 'stage' }, img, msg, nav(-1, '‹'), nav(1, '›'));
  const info = h('span', { class: 'vinfo grow' });
  const btn = (text, title, fn) => h('button', { class: 'btn', text, title, onclick: (e) => { e.stopPropagation(); fn(); el.focus(); } });
  const el = h('div', { class: 'viewer', tabindex: '-1' }, stage, h('div', { class: 'vbar' }, info,
    btn('Fit', 'Fit to the window (0)', () => fit()), btn('100%', 'Actual size, or back to fit (1)', () => toggle()),
    btn('Open', 'Open in the system viewer (o)', () => openSys()), btn('Copy path', 'Copy the path (c)', () => copy(v.a.path)),
    btn('Close', 'Close (Esc)', () => closeOverlay())));
  const v = viewer = { t, list, i: index, a: null, url: '', w: 0, h: 0, scale: 1, x: 0, y: 0, fit: true, seq: 0 };
  const apply = () => {
    img.style.transform = `translate(${v.x}px, ${v.y}px) scale(${v.scale})`;
    info.textContent = [v.a.name || baseName(v.a.path), v.w ? `${v.w}×${v.h}` : '', v.w ? `${Math.round(v.scale * 100)}%` : '',
      list.length > 1 ? `${v.i + 1}/${list.length}` : ''].filter(Boolean).join('  ·  ');
  };
  const fit = () => {
    if (!v.w) return;
    const r = stage.getBoundingClientRect();
    v.scale = Math.min(1, r.width / v.w, r.height / v.h);
    v.x = (r.width - v.w * v.scale) / 2; v.y = (r.height - v.h * v.scale) / 2;
    v.fit = true;
    apply();
  };
  const zoomAt = (f, cx, cy) => {
    if (!v.w) return;
    const ns = Math.max(0.05, Math.min(32, v.scale * f));
    v.x = cx - (cx - v.x) * (ns / v.scale); v.y = cy - (cy - v.y) * (ns / v.scale);
    v.scale = ns; v.fit = false;
    apply();
  };
  const centre = () => { const r = stage.getBoundingClientRect(); return [r.width / 2, r.height / 2]; };
  const toggle = (cx, cy) => {
    if (v.fit && v.scale !== 1) { const c = cx == null ? centre() : [cx, cy]; zoomAt(1 / v.scale, c[0], c[1]); } else fit();
  };
  const openSys = () => invoke('open_external', { target: v.a.path }).catch((e) => toast(String(e), 3000));
  const load = (i) => {
    v.i = (i + list.length) % list.length;
    v.a = list[v.i];
    const my = ++v.seq;
    if (v.url) { URL.revokeObjectURL(v.url); v.url = ''; }
    v.w = v.h = 0;
    img.hidden = true;
    msg.hidden = false; msg.textContent = 'loading…';
    apply();
    imageBlob(v.a.path, v.a.mime).then(async (blob) => {
      if (my !== v.seq || viewer !== v) return;
      v.url = URL.createObjectURL(blob);
      img.src = v.url;
      await img.decode();
      if (my !== v.seq) return;
      v.w = img.naturalWidth || 300; v.h = img.naturalHeight || 150;
      img.hidden = false; msg.hidden = true;
      fit();
    }).catch((e) => { if (my === v.seq) { msg.textContent = `cannot open ${v.a.path}: ${e}`; img.hidden = true; } });
  };
  const go = (d) => { if (list.length > 1) load(v.i + d); };
  stage.onwheel = (e) => {
    e.preventDefault();
    const r = stage.getBoundingClientRect();
    const dy = e.deltaMode === 1 ? e.deltaY * 30 : e.deltaY;
    zoomAt(Math.max(0.5, Math.min(2, 1.15 ** (-dy / 100))), e.clientX - r.left, e.clientY - r.top);
  };
  stage.onpointerdown = (e) => {
    if (e.button !== 0) return;
    const sx = e.clientX - v.x, sy = e.clientY - v.y;
    stage.setPointerCapture(e.pointerId);
    stage.classList.add('panning');
    const mv = (m) => { v.x = m.clientX - sx; v.y = m.clientY - sy; v.fit = false; apply(); };
    const up = () => { stage.classList.remove('panning'); stage.removeEventListener('pointermove', mv); stage.removeEventListener('pointerup', up); stage.removeEventListener('pointercancel', up); };
    stage.addEventListener('pointermove', mv); stage.addEventListener('pointerup', up); stage.addEventListener('pointercancel', up);
  };
  stage.ondblclick = (e) => { const r = stage.getBoundingClientRect(); toggle(e.clientX - r.left, e.clientY - r.top); };
  el.onkeydown = (e) => {
    e.stopPropagation();
    if (e.ctrlKey || e.metaKey || e.altKey) { if ((e.key === 'c' || e.key === 'C') && !getSelection()?.toString()) { copy(v.a.path); e.preventDefault(); } return; }
    const k = e.key;
    if (k === 'Escape') closeOverlay();
    else if (k === 'ArrowLeft' || k === 'PageUp') go(-1);
    else if (k === 'ArrowRight' || k === 'PageDown' || k === ' ') go(1);
    else if (k === 'Home') load(0);
    else if (k === 'End') load(list.length - 1);
    else if (k === '0' || k === 'f') fit();
    else if (k === '1') toggle();
    else if (k === '+' || k === '=') zoomAt(1.25, ...centre());
    else if (k === '-') zoomAt(0.8, ...centre());
    else if (k === 'o') openSys();
    else if (k === 'c') copy(v.a.path);
    else return;
    e.preventDefault();
  };
  const onResize = () => { if (v.fit) fit(); };
  overlay(el, true);
  addEventListener('resize', onResize);
  overlayCleanup = () => {
    removeEventListener('resize', onResize);
    v.seq++;
    if (v.url) URL.revokeObjectURL(v.url);
    v.url = '';
    if (viewer === v) viewer = null;
  };
  el.focus();
  load(index);
}

// ---- files from the desktop: Tauri's own drag-and-drop events (an OS file drop never reaches the DOM on Linux)
let fileDrag = null;   // { paths, kinds: Map(path -> is_dir) | null } between enter and drop
const dropBlocked = () => !!drag?.started || (!$('#overlay').hidden && !$('#overlay .viewer'));
const oneDir = (fd) => fd?.kinds && fd.paths.length === 1 && fd.kinds.get(fd.paths[0]) === true;
/** A tab still free to change folder: never started, not a saved conversation. */
const freshTab = (t) => t && !t.sid && !t.resume && t.state === 'new';

/** dropTarget for files, plus the + button of a strip, with what a drop there would do as the label. */
function fileTarget(x, y, fd) {
  const plus = document.elementFromPoint(x, y)?.closest('.tabs > .new');
  const dir = oneDir(fd);
  if (plus && dir) {
    const pi = +plus.parentElement.dataset.pane;
    return { type: 'new', pane: pi, mark: 'zone', rect: plus.getBoundingClientRect(), label: 'New tab in this folder' };
  }
  const tgt = dropTarget(x, y, 'file');
  if (!tgt) return null;
  const n = fd?.paths.length || 0;
  const what = n === 1 ? (fd.kinds?.get(fd.paths[0]) ? 'Attach the folder' : 'Attach 1 file') : `Attach ${n} files`;
  if (tgt.type === 'side') tgt.label = dir ? 'New tab in this folder' : `${what} to the current tab`;
  else tgt.label = dir && freshTab(tabs.get(panes[tgt.pane]?.active)) ? 'Use this folder' : what;
  return tgt;
}

function onFileDrag(p) {
  if (!p) return;
  if (p.type === 'leave') { fileDrag = null; showMark(null); return; }
  if (p.type === 'enter') {
    const paths = (p.paths || []).filter((x) => typeof x === 'string' && x.startsWith('/'));  // wry leaves http… "paths" as they are
    const fd = fileDrag = paths.length ? { paths, kinds: null } : null;
    if (fd) invoke('stat_paths', { paths }).then((st) => { if (fileDrag === fd) fd.kinds = new Map(st.map((s) => [s.path, !!s.is_dir])); }).catch(() => {});
  }
  const fd = fileDrag;
  if (!fd || dropBlocked()) { showMark(null); return; }
  const { x, y } = dropXY(p);
  if (p.type !== 'drop') { showMark(fileTarget(x, y, fd)); return; }
  fileDrag = null;
  showMark(null);
  dropFiles(fd, x, y);
}

async function dropFiles(fd, x, y) {
  if (!fd.kinds) {  // dropped before the stat came back
    try { const st = await invoke('stat_paths', { paths: fd.paths }); fd.kinds = new Map(st.map((s) => [s.path, !!s.is_dir])); } catch { fd.kinds = new Map(); }
  }
  if ($('#overlay .viewer')) closeOverlay();
  const tgt = fileTarget(x, y, fd);
  const dir = oneDir(fd) ? fd.paths[0] : null;
  if (dir && (tgt?.type === 'new' || tgt?.type === 'side')) { openTab(newTab({ cwd: dir }), tgt.type === 'new' ? tgt.pane : focusPane); return; }
  const pi = tgt?.type === 'pane' && panes[tgt.pane] ? tgt.pane : focusPane;
  const t = tabs.get(panes[pi]?.active);
  if (!t) return;
  if (focusPane !== pi) { focusPane = pi; render(); }
  if (dir && freshTab(t)) {
    t.cwd = dir;
    t.ui.path.value = dir.replace(home.dir, '~');
    render();
    toast(`folder set to ${dir.replace(home.dir, '~')}`);
    return;
  }
  await addFiles(t, fd.paths);
  t.ui.ta.focus();
}

// Image data dragged from a page or an app that offers bytes, not a file list: the DOM sees these.
const domFiles = (e) => [...(e.dataTransfer?.types || [])].includes('Files');
document.addEventListener('dragover', (e) => {
  if (!domFiles(e) || dropBlocked()) return;
  e.preventDefault();
  const tgt = dropTarget(e.clientX, e.clientY, 'file');
  if (tgt) tgt.label = 'Attach';
  showMark(tgt);
});
document.addEventListener('dragleave', (e) => { if (domFiles(e) && !e.relatedTarget) showMark(null); });
document.addEventListener('drop', (e) => {
  if (!domFiles(e)) return;
  e.preventDefault();
  showMark(null);
  if (dropBlocked()) return;
  const tgt = dropTarget(e.clientX, e.clientY, 'file');
  const t = tabs.get(panes[tgt?.type === 'pane' ? tgt.pane : focusPane]?.active) || activeTab();
  const files = [...(e.dataTransfer.files || [])];
  if (t && files.length) addBlobs(t, files);
});

// ---------------------------------------------------------------- find in the session, copy, export
const hasHL = typeof Highlight === 'function' && !!CSS?.highlights;
const SKIP_FIND = '.lbl, .cp, .qx, button, .findbar';
function openFind(t) {
  if (!t) return;
  t.ui.find.hidden = false;
  const sel = getSelection().toString().trim();
  if (sel && !sel.includes('\n') && t.ui.log.contains(getSelection().anchorNode)) t.ui.fq.value = sel;
  t.ui.fq.focus(); t.ui.fq.select();
  t.findIx = -1;
  doFind(t, 1);
}
function closeFind(t) {
  t.ui.find.hidden = true;
  t.findHits = [];
  if (hasHL) { CSS.highlights.delete('fc-find'); CSS.highlights.delete('fc-cur'); }
  t.ui.ta.focus();
}
/** Finds the text again (the log changes while the agent writes), then moves `dir` hits from the current one. */
function doFind(t, dir = 0) {
  const q = t.ui.fq.value.toLowerCase();
  const log = t.ui.log;
  const hits = [];
  if (q) {
    const w = document.createTreeWalker(log, NodeFilter.SHOW_TEXT, { acceptNode: (n) => n.parentElement?.closest(SKIP_FIND) ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT });
    for (let n = w.nextNode(); n && hits.length < 5000; n = w.nextNode()) {
      const s = n.data.toLowerCase();
      for (let i = s.indexOf(q); i >= 0 && hits.length < 5000; i = s.indexOf(q, i + q.length)) {
        const r = new Range(); r.setStart(n, i); r.setEnd(n, i + q.length); hits.push(r);
      }
    }
  }
  // Keep the place: the current hit is the first one at or after the last one shown.
  let ix = t.findIx;
  const prev = t.findHits[t.findIx];
  if (prev && hits.length && prev.startContainer.isConnected) {
    ix = hits.findIndex((r) => r.compareBoundaryPoints(Range.START_TO_START, prev) >= 0);
    if (ix < 0) ix = hits.length;
    if (dir > 0 && hits[ix] && hits[ix].compareBoundaryPoints(Range.START_TO_START, prev) === 0) ix++;
    else if (dir === 0 && ix >= hits.length) ix = hits.length - 1;
    if (dir < 0) ix--;
  } else ix = dir < 0 ? hits.length - 1 : 0;
  ix = hits.length ? (ix + hits.length) % hits.length : -1;
  t.findHits = hits; t.findIx = ix;
  t.ui.fn.textContent = q ? (hits.length ? `${ix + 1}/${hits.length}${hits.length >= 5000 ? '+' : ''}` : 'none') : '';
  t.ui.fq.classList.toggle('bad', !!q && !hits.length);
  if (hasHL) {
    if (hits.length) { CSS.highlights.set('fc-find', new Highlight(...hits)); CSS.highlights.set('fc-cur', new Highlight(hits[ix])); }
    else { CSS.highlights.delete('fc-find'); CSS.highlights.delete('fc-cur'); }
  }
  const cur = hits[ix];
  if (!cur) return;
  // Unfold whatever hides it: the work bubble, the tool's output, a thought, an agent's lane.
  for (let el = cur.startContainer.parentElement; el && el !== log; el = el.parentElement) {
    if (el.classList.contains('bubble') || el.matches('.row.tool, .row.thinking')) el.classList.add('open');
    if (el.classList.contains('lane')) { const L = t.lanes.get(el.dataset.lane); if (L) openLane(t, L); else el.classList.add('open'); }
    if (el.classList.contains('prompt')) el.classList.add('open');
  }
  if (!hasHL) { const sel = getSelection(); sel.removeAllRanges(); sel.addRange(cur); }
  const rr = cur.getBoundingClientRect(), lr = log.getBoundingClientRect();
  if (rr.top < lr.top || rr.bottom > lr.bottom) log.scrollTop += rr.top - lr.top - log.clientHeight / 3;
}

// Copy buttons: on code blocks (md.js draws them) and on messages. Messages copy their Markdown source.
function copyBtn(b) {
  const r = b.closest('.row');
  const txt = b.parentElement.matches('pre') ? b.parentElement.querySelector('code')?.textContent ?? '' : r?._raw?.() ?? r?.querySelector('.body')?.textContent ?? '';
  navigator.clipboard.writeText(txt).then(() => {
    b.textContent = 'copied';
    setTimeout(() => { if (b.isConnected) b.textContent = 'copy'; }, 1200);
  }, (e) => toast(String(e), 3000));
}
/** The agent's last reply in the main conversation (not a subagent's). */
const lastReply = (t) => [...t.ui.log.querySelectorAll('.row.text')].reverse().find((r) => !r.closest('.lane') && r._raw);
function copyLastReply() {
  const t = activeTab();
  const r = t && lastReply(t);
  if (r) copy(r._raw()); else toast('no reply yet');
}
function copyLastCode() {
  const t = activeTab();
  const c = t && [...t.ui.log.querySelectorAll('.row.text pre code')].pop();
  if (c) copy(c.textContent); else toast('no code block yet');
}
function editLast() {
  const t = activeTab();
  if (!t?.sent.length) { toast('nothing sent yet'); return; }
  t.ui.ta.value = t.sent[t.sent.length - 1]; t.hix = t.sent.length - 1; t.ui.ta.oninput(); t.ui.ta.focus();
}

/** The conversation as Markdown: messages in full (their source), tool calls as one line each, subagents as their result. */
function transcriptMd(t) {
  const out = [`# ${tabTitle(t)}`, [backendLabel(t.backend), t.cwd.replace(home.dir, '~'), t.nativeId].filter(Boolean).join(' · ')];
  let list = false;
  const push = (s, li = false) => { if (li && list) out[out.length - 1] += '\n' + s; else out.push(s); list = li; };
  const fence = (s) => { const f = '`'.repeat(Math.max(3, ...[...s.matchAll(/`+/g)].map((m) => m[0].length + 1))); return `${f}\n${s}\n${f}`; };
  for (const r of t.ui.log.querySelectorAll('.row')) {
    if (r.closest('.lane')) continue;   // inside a subagent: its result says it
    const c = r.classList;
    if (c.contains('queued') || c.contains('note') || c.contains('perm') || c.contains('work') || c.contains('thinking')) continue;
    if (c.contains('user')) {
      push(`**you:**\n\n${r._raw?.() ?? ''}`.trimEnd());
      for (const f of r._files || []) out[out.length - 1] += `\n- attached: \`${f}\``;
    } else if (c.contains('text')) push(`**${r.querySelector('.lbl')?.textContent || 'agent'}:**\n\n${r._raw?.() ?? r.querySelector('.body')?.textContent ?? ''}`);
    else if (c.contains('agent')) {
      const L = r._laneOf;
      if (!L) continue;
      push(`- \`Agent\` ${L.type}: ${L.desc}${L.status === 'err' ? ' (failed)' : ''}`, true);
      if (L.result) push(`> **${L.type}:**\n>\n${L.result.split('\n').map((x) => '> ' + x).join('\n')}`);
    } else if (c.contains('tool')) {
      const name = r.querySelector('.name')?.textContent || 'tool', arg = r.querySelector('.arg')?.textContent || '';
      push(`- \`${name}\` ${arg.replace(/\s+/g, ' ').slice(0, 200)}${c.contains('err') ? ' (failed)' : ''}`, true);
    } else if (c.contains('result')) push(`_${r.querySelector('.lbl')?.textContent} · ${r.querySelector('.body')?.textContent || ''}_`);
    else if (c.contains('err')) push(fence(r.querySelector('.body')?.textContent || ''));
    else if (c.contains('plan')) push([...r.querySelectorAll('.body > div')].map((d) => `- ${d.textContent}`).join('\n'));
  }
  return out.join('\n\n') + '\n';
}
const slug = (s) => (String(s).toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60) || 'transcript');
async function saveTranscript() {
  const t = activeTab();
  if (!t) return;
  try {
    const path = await invoke('save_text', { name: `${slug(tabTitle(t))}.md`, text: transcriptMd(t) });
    row(t, 'note', 'saved', h('div', { class: 'body' }, 'transcript saved to ', h('a', { href: path, text: path.replace(home.dir, '~') })));
  } catch (e) { err(e, t); }
}

// ---------------------------------------------------------------- render
function render() {
  if (renaming) renaming.end(true);
  const host = $('#panes');
  host.replaceChildren();
  panes.forEach((p, i) => {
    const el = h('div', { class: 'pane' + (i === focusPane ? ' focus' : ''), 'data-pane': i });
    el.addEventListener('mousedown', () => { if (focusPane !== i) { focusPane = i; render(); } }, true);
    const strip = h('div', { class: 'tabs', 'data-pane': i, ondblclick: (e) => { if (e.target === e.currentTarget) openTab(newTab(), i); } });
    // A vertical wheel scrolls the tabs sideways.
    strip.addEventListener('wheel', (e) => { if (Math.abs(e.deltaY) > Math.abs(e.deltaX)) { strip.scrollLeft += e.deltaY; e.preventDefault(); } }, { passive: false });
    el.append(strip);
    for (const id of p.tabs) {
      const t = tabs.get(id);
      el.append(t.ui.view);
      t.ui.view.hidden = id !== p.active;
    }
    p.strip = strip;
    host.append(el);
  });
  renderTabs(); renderSide(); renderStatus();
  // A tab brought back from the last run replays its transcript the first time it is on show.
  for (const p of panes) { const x = tabs.get(p.active); if (x?.pendingReplay) { const s = x.pendingReplay; x.pendingReplay = null; replaySnap(x, s); } }
  const t = activeTab();
  if (t) { t.unread = false; requestAnimationFrame(() => { if (!renaming) t.ui.ta.focus(); }); }
  saveState();
}

// The state dot: a pending permission shows as waiting; unread adds a ring.
const dotClass = (t) => `dot ${t.perms.size ? 'waiting' : t.state}${t.unread ? ' unread' : ''}`;

const dragging = (kinds, id) => !!drag?.started && kinds.includes(drag.kind) && drag.id === id;

function renderTabs() {
  panes.forEach((p, pi) => {
    if (!p.strip) return;
    // While one of its tabs is being renamed the strip is left alone: rebuilding it would drop the text box mid-word.
    if (renaming && p.strip.contains(renaming.input)) return;
    const keep = p.strip.scrollLeft;
    p.strip.replaceChildren(...p.tabs.map((id) => {
      const t = tabs.get(id);
      return h('div', { class: 'tab' + (id === p.active ? ' active' : '') + (t.unread ? ' unread' : '') + (dragging(['tab', 'live'], id) ? ' dragsrc' : ''),
        title: `${backendLabel(t.backend)} · ${t.cwd}`, 'data-tab': id, draggable: 'false',
        onclick: () => {
          // Already shown: keep the element, so a double-click lands on the same tab and renames it.
          if (p.active === id && focusPane === pi) { if (!renaming) t.ui.ta.focus(); return; }
          p.active = id; focusPane = pi; t.unread = false; render();
        },
        ondblclick: (e) => { if (!e.target.closest('.x')) renameTab(t); },
        onauxclick: (e) => { if (e.button === 1) closeTab(id); } },
      h('span', { class: dotClass(t) }), h('span', { class: 't', text: tabTitle(t) }),
      t.bg.size ? h('span', { class: 'n', text: String(t.bg.size), title: `${plural(t.bg.size, 'background task')} running` }) : null,
      t.queue.length ? h('span', { class: 'q', text: `+${t.queue.length}`, title: `${plural(t.queue.length, 'message')} queued` }) : null,
      h('button', { class: 'x', text: '×', title: 'Close (Ctrl+W)', onclick: (e) => { e.stopPropagation(); closeTab(id); } }));
    }), h('button', { class: 'new', text: '+', title: 'New tab (Ctrl+T)', onclick: () => openTab(newTab(), pi) }));
    p.strip.scrollLeft = keep;
    // Bring the shown tab into view when it changes (not on every repaint: that would undo the person's own scrolling).
    if (p.strip._shown !== p.active) { p.strip._shown = p.active; requestAnimationFrame(() => revealX(p.strip.querySelector('.tab.active'))); }
  });
}
/** Scrolls a tab strip sideways, only as far as it takes to show the tab (the sticky + stays clear of it). */
function revealX(el) {
  const box = el?.parentElement;
  if (!box) return;
  const plus = box.querySelector(':scope > .new')?.offsetWidth || 0;
  if (el.offsetLeft < box.scrollLeft) box.scrollLeft = el.offsetLeft;
  else if (el.offsetLeft + el.offsetWidth > box.scrollLeft + box.clientWidth - plus) box.scrollLeft = el.offsetLeft + el.offsetWidth - box.clientWidth + plus;
}

let sideItems = [];
let sideSel = -1;
let sideDirs = [];   // every folder, in the order shown (a folder drag rebuilds cfg.dir_order from it)
const dirOf = (it) => it.cwd || '(unknown folder)';
const shortDir = (dir) => dir.replace(home.dir, '~').split('/').slice(-2).join('/');

function renderSide() {
  const q = $('#filter').value.trim().toLowerCase();
  const list = $('#side-list');
  const out = [];
  sideItems = [];
  const match = (s) => !q || s.toLowerCase().includes(q);
  const histText = (it) => `${histTitle(it)} ${it.title || ''} ${it.cwd || ''}`;
  const live = [...tabs.values()].filter((t) => match(tabTitle(t) + ' ' + t.cwd));
  out.push(h('div', { class: 'heading', 'data-heading': 'open' }, 'Open', h('span', { class: 'n', text: String(live.length) })));
  for (const t of live) {
    const active = activeTab() === t;
    const i = sideItems.push({ open: () => openTab(t), menu: () => sideMenu({ tab: t }) }) - 1;
    out.push(h('div', { class: 'item' + (active ? ' sel' : '') + (dragging(['tab', 'live'], t.id) ? ' dragsrc' : ''), 'data-i': i, 'data-tab': t.id,
      'data-sid': t.nativeId || null, draggable: 'false', title: t.cwd, onclick: () => openTab(t),
      onauxclick: (e) => { if (e.button === 1) closeTab(t.id); } },
      h('span', { class: dotClass(t) }), h('span', { class: 't', text: tabTitle(t) }),
      h('span', { class: 'm', text: backendLabel(t.backend) + (t.bg.size ? ` · ${t.bg.size} bg` : '') })));
    // Its subagents and background tasks, one row each (selectable from the filter too; right-click for Stop).
    for (const x of liveTasks(t)) {
      const j = sideItems.push({ open: () => goTask(t, x), menu: () => taskMenuItems(t, x) }) - 1;
      out.push(h('div', { class: 'item task', 'data-i': j, 'data-t0': x.t0 || null, title: `${x.type}: ${x.desc}${x.bg ? '\nin the background' : ''}`,
        onclick: () => goTask(t, x) },
      h('span', { class: 'dot running' + (x.bg ? ' bg' : '') }), h('span', { class: 't', text: `${x.type}  ${x.desc}` }),
      h('span', { class: 'm', text: x.t0 ? elapsed(x.t0) : x.bg ? 'bg' : '' })));
    }
  }
  const histRow = (it, extra, m) => {
    const i = sideItems.push({ open: () => openHistory(it), menu: () => sideMenu({ item: it }) }) - 1;
    return h('div', { class: 'item' + (dragging(['hist', 'pin'], it.native_id) ? ' dragsrc' : ''), 'data-i': i, 'data-sid': it.native_id,
      'data-dir': dirOf(it), draggable: 'false', ...extra,
      title: `${histTitle(it)}\n${it.cwd || ''}\n${new Date(it.mtime * 1000).toLocaleString()}`, onclick: () => openHistory(it) },
      h('span', { class: 't', text: histTitle(it) }), h('span', { class: 'm', text: m }));
  };
  // Pinned sessions come first; they also stay in their folder.
  const pinned = cfg.side_pins.map((id) => histById.get(id)).filter((it) => it && match(histText(it)));
  if (pinned.length) {
    out.push(h('div', { class: 'heading', 'data-heading': 'pinned' }, 'Pinned', h('span', { class: 'n', text: String(pinned.length) })));
    for (const it of pinned) out.push(histRow(it, { 'data-pin': '' }, shortDir(dirOf(it)).split('/').pop()));
  }
  // Folders: the person's order first (cfg.dir_order), then the rest newest first, as history comes.
  const all = [...new Set(history.map(dirOf))];
  const pos = new Map(cfg.dir_order.map((d, i) => [d, i]));
  sideDirs = all.map((d, i) => [d, pos.has(d) ? pos.get(d) : cfg.dir_order.length + i]).sort((x, y) => x[1] - y[1]).map((x) => x[0]);
  const groups = new Map(sideDirs.map((d) => [d, []]));
  for (const it of history) if (match(histText(it))) groups.get(dirOf(it)).push(it);
  for (const [dir, items] of groups) {
    if (!items.length) continue;
    const closed = q ? false : cfg.side_folds[dir] ?? true;
    out.push(h('div', { class: 'heading fold' + (closed ? ' closed' : '') + (dragging(['dir'], dir) ? ' dragsrc' : ''), title: dir, 'data-dir': dir,
      draggable: 'false', onclick: () => { cfg.side_folds[dir] = !closed; saveCfg(); renderSide(); } },
    h('span', { class: 'hl', text: shortDir(dir) }), h('span', { class: 'n', text: String(items.length) })));
    if (closed) continue;
    for (const it of items.slice(0, q ? 50 : 25)) out.push(histRow(it, {}, ago(it.mtime)));
  }
  list.replaceChildren(...out);
  if (sideSel >= 0) list.querySelector(`[data-i="${sideSel}"]`)?.classList.add('sel');
}

function ago(s) {
  const d = Date.now() / 1000 - s;
  if (d < 3600) return `${Math.max(1, Math.round(d / 60))}m`;
  if (d < 86400) return `${Math.round(d / 3600)}h`;
  if (d < 86400 * 30) return `${Math.round(d / 86400)}d`;
  return new Date(s * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

let mem = null;
function renderStatus() {
  const t = activeTab();
  const left = $('#st-left');
  renderAllTabs();
  if (!t) { left.textContent = ''; return; }
  const bits = [backendLabel(t.backend), t.liveModel || t.model || 'default model', t.cwd.replace(home.dir, '~'), t.state];
  if (t.agent && t.backend === 'claude') bits.push(`agent ${t.agent}`);
  const nl = [...t.lanes.values()].filter((L) => LIVE.has(L.status)).length;
  if (nl) bits.push(`agents ${nl}`);
  if (t.bg.size) bits.push(`bg ${t.bg.size}`);
  if (t.cost) bits.push(`$${t.cost.toFixed(3)}`);
  if (t.tokens.in) bits.push(`${(t.tokens.in / 1000).toFixed(1)}k ctx`);
  if (Array.isArray(t.mcp) && t.mcp.length) bits.push(`mcp ${t.mcp.filter((m) => m.status === 'connected').length}/${t.mcp.length}`);
  left.textContent = bits.join('  ·  ');
  const title = `${tabTitle(t)} — feather-code`;
  if (title !== document.title) { document.title = title; $('#wtitle').textContent = tabTitle(t); win?.setTitle(title).catch(() => {}); }
  const lim = t.limits || [...tabs.values()].find((x) => x.limits)?.limits;
  $('#st-limits').textContent = lim ? Object.entries(lim).map(([k, v]) => `${k.replace('_', ' ')} ${Math.round((v.utilization || 0) * 100)}%`).join('  ') : '';
  if (mem) {
    const mb = (kb) => `${Math.round(kb / 1024)} MB`;
    const s = t.sid && mem.sessions[t.sid] ? ` · this agent ${mb(mem.sessions[t.sid])}` : '';
    const sh = mem.shared_mcp_kb ? ` · shared MCP ${mb(mem.shared_mcp_kb)}` : '';
    $('#st-mem').textContent = `app ${mb(mem.app_kb)} · agents ${mb(mem.total_kb - mem.app_kb)}${sh}${s}`;
    $('#st-mem').title = 'Proportional memory (PSS): the window and its webview; the agents and everything they started; shared MCP servers';
  }
}

// ---------------------------------------------------------------- palette, menus, dialogs
let overlayCleanup = null;   // what the overlay's current content must free when it goes (the viewer's image)
const runOverlayCleanup = () => { const c = overlayCleanup; overlayCleanup = null; c?.(); };
function overlay(el, dim = false) {
  runOverlayCleanup();
  const o = $('#overlay');
  o.className = dim ? 'dim' : '';
  o.replaceChildren(el);
  o.hidden = false;
  o.onmousedown = (e) => { if (e.target === o) closeOverlay(); };
  o.oncontextmenu = null;
  o.onwheel = null;
}
function closeOverlay() { runOverlayCleanup(); const o = $('#overlay'); o.hidden = true; o.replaceChildren(); activeTab()?.ui.ta.focus(); }

/** A filtered list: items = [{t, k?, g?, run, preview?}]. */
function palette(items, { placeholder = 'Type a command', onCancel, initial = 0 } = {}) {
  const input = h('input', { spellcheck: 'false', placeholder });
  const list = h('div', { class: 'list' });
  let shown = [], sel = initial;
  const draw = () => {
    const q = input.value.toLowerCase().trim();
    const words = q.split(/\s+/).filter(Boolean);
    shown = items.filter((i) => words.every((w) => (i.t + ' ' + (i.g || '')).toLowerCase().includes(w)));
    sel = Math.max(0, Math.min(sel, shown.length - 1));
    list.replaceChildren(...shown.slice(0, 200).map((it, i) => h('div', { class: 'opt' + (i === sel ? ' sel' : ''),
      onmousemove: () => { if (sel !== i) { sel = i; draw(); } }, onclick: () => pick(i) },
    it.g ? h('span', { class: 'g', text: it.g }) : null, h('span', { class: 't', text: it.t }), it.k ? h('span', { class: 'k', text: it.k }) : null)));
    reveal(list.querySelector('.sel'));
    shown[sel]?.preview?.();
  };
  const pick = (i) => { const it = shown[i]; if (!it) return; closeOverlay(); it.run(); };
  input.oninput = () => { sel = 0; draw(); };
  input.onkeydown = (e) => {
    if (e.key === 'ArrowDown') { sel = Math.min(sel + 1, shown.length - 1); draw(); e.preventDefault(); }
    else if (e.key === 'ArrowUp') { sel = Math.max(sel - 1, 0); draw(); e.preventDefault(); }
    else if (e.key === 'Enter') { pick(sel); e.preventDefault(); }
    else if (e.key === 'Escape') { closeOverlay(); onCancel?.(); e.preventDefault(); }
  };
  overlay(h('div', { class: 'pal' }, input, list));
  draw();
  input.focus();
}

const key = (k) => isMac ? k.replace('Ctrl', '⌘') : k;
const COMMANDS = [
  { t: 'New tab', k: 'Ctrl+T', g: 'session', run: () => openTab(newTab()) },
  { t: 'New Claude Code tab', g: 'session', run: () => openTab(newTab({ backend: 'claude' })) },
  { t: 'New Codex tab', g: 'session', run: () => openTab(newTab({ backend: 'codex' })) },
  { t: 'New OpenClaw tab', g: 'session', run: () => openTab(newTab({ backend: 'acp' })) },
  { t: 'New tab with agent…', g: 'session', run: () => agentPalette() },
  { t: 'Go to the tab that needs you', k: 'Ctrl+J', g: 'session', run: () => jumpAttention() },
  { t: 'Close tab', k: 'Ctrl+W', g: 'session', run: () => activeTab() && closeTab(activeTab().id) },
  { t: 'Reopen closed tab', k: 'Ctrl+Shift+T', g: 'session', run: () => reopenClosed() },
  { t: 'Recently closed tabs…', g: 'session', run: () => closedPalette() },
  { t: 'Copy last reply', k: 'Ctrl+Shift+C', g: 'session', run: () => copyLastReply() },
  { t: 'Copy last code block', g: 'session', run: () => copyLastCode() },
  { t: 'Edit last message', g: 'session', run: () => editLast() },
  { t: 'Copy transcript as Markdown', g: 'session', run: () => { const t = activeTab(); if (t) copy(transcriptMd(t)); } },
  { t: 'Save transcript as Markdown', g: 'session', run: () => saveTranscript() },
  { t: 'Interrupt the agent', k: 'Esc', g: 'session', run: () => activeTab() && interrupt(activeTab()) },
  { t: 'Restart the agent (keeps the conversation)', g: 'session', run: () => restart(activeTab()) },
  { t: 'Open saved session…', k: 'Ctrl+O', g: 'session', run: () => historyPalette() },
  { t: 'Reload saved sessions', g: 'session', run: () => loadHistory() },
  { t: 'Copy session id', g: 'session', run: () => copy(activeTab()?.nativeId || '') },
  { t: 'Copy folder path', g: 'session', run: () => copy(activeTab()?.cwd || '') },
  { t: 'Reveal folder', g: 'session', run: () => revealPath(activeTab()?.cwd, true) },
  { t: 'Rename tab…', g: 'session', run: () => activeTab() && renameTab(activeTab()) },
  { t: 'Duplicate tab', g: 'session', run: () => { const t = activeTab(); if (t) placeTab(newTab({ backend: t.backend, cwd: t.cwd, model: t.model, effort: t.effort, mode: t.mode }).id, focusPane, panes[focusPane].tabs.indexOf(t.id) + 1); } },
  { t: 'Fork conversation', g: 'session', run: () => { const t = activeTab(); if (t?.backend === 'claude' && t.nativeId) forkTab(t); else toast('only a Claude tab with a conversation can fork'); } },
  { t: 'Close other tabs', g: 'session', run: () => { const t = activeTab(); if (t) closeMany(panes[focusPane].tabs.filter((x) => x !== t.id)); } },
  { t: 'Close tabs to the right', g: 'session', run: () => { const t = activeTab(); const ids = panes[focusPane].tabs; if (t) closeMany(ids.slice(ids.indexOf(t.id) + 1)); } },
  { t: 'Tab actions…', k: 'Ctrl+Shift+F10', g: 'session', run: () => tabActions() },
  { t: 'Attach files…', k: 'Ctrl+Shift+A', g: 'session', run: () => pickFiles(activeTab()) },
  { t: 'Clear attachments', g: 'session', run: () => { const t = activeTab(); if (t) { const a = t.atts; t.atts = []; renderAtts(t); for (const x of a) forgetThumb(t, x.path); } } },
  { t: 'View images in this tab', g: 'view', run: () => { const t = activeTab(); const els = t ? [...t.ui.log.querySelectorAll('.thumb')] : []; if (els.length) viewImage(t, els.map((b) => b._img), els.length - 1); else toast('no images in this tab'); } },
  { t: 'Find in session', k: 'Ctrl+Shift+F', g: 'view', run: () => openFind(activeTab()) },
  { t: 'Split view', k: 'Ctrl+\\', g: 'view', run: () => toggleSplit() },
  { t: 'Move tab to the other pane', k: 'Ctrl+Shift+M', g: 'view', run: () => moveTab() },
  { t: 'Next tab', k: 'Ctrl+Tab', g: 'view', run: () => cycle(1) },
  { t: 'Previous tab', k: 'Ctrl+Shift+Tab', g: 'view', run: () => cycle(-1) },
  { t: 'Toggle sidebar', k: 'Ctrl+B', g: 'view', run: () => toggleSide() },
  { t: 'Theme…', k: 'Ctrl+Shift+Y', g: 'view', run: () => themePicker() },
  { t: 'Switch light and dark', k: 'Ctrl+Shift+L', g: 'view', run: () => flipAppearance() },
  { t: 'Bigger text', k: 'Ctrl+=', g: 'view', run: () => zoom(1) },
  { t: 'Smaller text', k: 'Ctrl+-', g: 'view', run: () => zoom(-1) },
  { t: 'Expand all tool output', g: 'view', run: () => { const t = activeTab(); if (!t) return; t.ui.log.querySelectorAll('.tool:not(.agent), .bubble').forEach((r) => r.classList.add('open')); for (const L of t.lanes.values()) openLane(t, L); } },
  { t: 'Collapse all tool output', g: 'view', run: () => activeTab()?.ui.log.querySelectorAll('.tool, .bubble, .lane').forEach((r) => r.classList.remove('open')) },
  { t: 'Use the system title bar', g: 'view', run: () => { cfg.own_titlebar = !cfg.own_titlebar; saveCfg(); applyTitlebar(); } },
  { t: 'Settings…', k: 'Ctrl+,', g: 'agent', run: () => settings() },
  { t: 'MCP servers…', g: 'agent', run: () => settings('mcp') },
  { t: 'Switch model…', g: 'agent', run: () => modelPicker() },
  { t: 'Go to a running agent or task…', g: 'agent', run: () => tasksPalette() },
  { t: 'Send running work to the background', g: 'agent', run: () => { const t = activeTab(); if (t?.backend === 'claude' && busy(t)) backgroundWork(t); else toast('only a working Claude tab can'); } },
  { t: 'Turn on notifications', g: 'agent', run: () => Notification.requestPermission() },
];

function commandPalette(t) {
  const items = [...COMMANDS.map((c) => ({ ...c, k: c.k && key(c.k) }))];
  if (t?.commands?.length) for (const c of t.commands) {
    const name = c.name?.startsWith('/') ? c.name : `/${c.name}`;
    items.push({ t: name, k: (c.description || '').slice(0, 60), g: 'slash', run: () => { t.ui.ta.value = name + ' '; t.ui.ta.focus(); } });
  }
  for (const x of tabs.values()) items.push({ t: tabTitle(x), k: x.cwd.replace(home.dir, '~'), g: 'tab', run: () => openTab(x) });
  palette(items, { placeholder: t?.ui.ta.value === '' && t?.commands?.length ? 'Command or /slash command' : 'Type a command' });
}

function historyPalette() {
  palette(history.map((it) => ({ t: it.title || it.native_id, k: `${(it.cwd || '').replace(home.dir, '~')}  ${ago(it.mtime)}`, g: backendLabel(it.backend), run: () => openHistory(it) })),
    { placeholder: 'Open a saved session' });
}

function themeOptions(side) {
  return allThemes().filter((id) => themeById(id)?.appearance === side)
    .map((id) => [id, themeById(id).name || id]);
}

function themePicker() {
  const side = currentSide();
  const before = side === 'dark' ? cfg.theme_dark : cfg.theme_light;
  const ids = allThemes();
  palette(ids.map((id) => {
    const t = themeById(id);
    return { t: t?.name || id, k: t?.appearance || '', g: userThemes.some((u) => u.id === id) ? 'yours' : '', preview: () => applyTheme(id),
      run: () => { cfg[t?.appearance === 'light' ? 'theme_light' : 'theme_dark'] = id; if (cfg.appearance !== 'system' || (t?.appearance || 'dark') !== side) cfg.appearance = t?.appearance || 'dark'; saveCfg(); applyTheme(); } };
  }), { placeholder: 'Theme: arrows preview, Enter keeps, Esc restores', initial: Math.max(0, ids.indexOf(before)), onCancel: () => applyTheme() });
}

function modelPicker(t = activeTab()) {
  if (!t) return;
  if (t.backend === 'acp') return toast('The ACP agent manages its model');
  const claude = (Array.isArray(t.models) ? t.models : []).map((m) => typeof m === 'string' ? m : m.value).filter(Boolean);
  const names = t.backend === 'codex' ? detected.codex_models || [] : claude.length ? claude : ['opus', 'sonnet', 'haiku', 'fable'];
  const choices = [...new Set(['', ...names, t.model])];
  const items = choices.map((m) => ({ t: m || 'Default model', run: () => {
    t.ui.model.value = m;
    t.ui.model.onchange();
    t.ui.ta.focus();
  } }));
  items.push({ t: 'Type a model ID…', run: () => { t.ui.model.focus(); t.ui.model.select(); } });
  palette(items, { placeholder: 'Filter ' + backendLabel(t.backend) + ' models', initial: choices.indexOf(t.model) });
}

function flipAppearance() { cfg.appearance = currentSide() === 'dark' ? 'light' : 'dark'; saveCfg(); applyTheme(); }
function zoom(d) { cfg.font_size = Math.max(10, Math.min(20, cfg.font_size + d)); saveCfg(); applyTheme(); }
function showSidebar(visible) {
  $('#main').classList.toggle('noside', !visible);
  $('#sidebar-toggle').setAttribute('aria-expanded', String(visible));
}
function toggleSide() { showSidebar($('#main').classList.contains('noside')); }
function toggleSplit() {
  if (panes.length === 1) {
    panes.push({ tabs: [], active: null });
    const t = activeTab();
    if (t && panes[0].tabs.length > 1) { moveTab(); } else openTab(newTab(), 1);
    focusPane = 1;
  } else {
    panes[0].tabs.push(...panes[1].tabs);
    panes.splice(1, 1);
    focusPane = 0;
  }
  render();
}
function moveTab() {
  const t = activeTab();
  if (t) placeTab(t.id, otherPane(paneOf(t.id)));
}

const paneOf = (id) => panes.findIndex((p) => p.tabs.includes(id));
/** The pane a "move to the other pane" goes to; one past the last pane means a new one (a split). */
const otherPane = (i) => panes.length < 2 ? panes.length : (i + 1) % panes.length;
const MAX_PANES = 2;

/** Puts a tab at `index` of pane `toPane` and shows it there. `index` counts in the pane's list as it is before the
 *  move (a drop before the tab now at `index`). `toPane === panes.length` opens a new pane. Empty panes close. */
function placeTab(id, toPane, index = Infinity) {
  if (!tabs.has(id)) return;
  const fromI = paneOf(id);
  if (fromI >= 0) {
    const from = panes[fromI];
    const i = from.tabs.indexOf(id);
    from.tabs.splice(i, 1);
    if (fromI === toPane && i < index) index--;
    if (from.active === id) from.active = from.tabs[Math.min(i, from.tabs.length - 1)] || null;
  }
  if (toPane >= panes.length) {
    if (panes.length < MAX_PANES) panes.push({ tabs: [], active: null });
    toPane = panes.length - 1;
  }
  const to = panes[toPane];
  to.tabs.splice(Math.max(0, Math.min(index, to.tabs.length)), 0, id);
  to.active = id;
  for (let k = panes.length - 1; k >= 0 && panes.length > 1; k--) if (!panes[k].tabs.length) panes.splice(k, 1);
  focusPane = paneOf(id);
  render();
}
function cycle(d) {
  const p = panes[focusPane];
  if (!p.tabs.length) return;
  const i = (p.tabs.indexOf(p.active) + d + p.tabs.length) % p.tabs.length;
  p.active = p.tabs[i];
  render();
}
async function restart(t) {
  if (!t?.sid) return;
  unqueue(t);
  t.state = 'stopping';
  await invoke('stop_session', { id: t.sid }).catch(() => {});
  bySid.delete(t.sid);
  t.sid = null; t.resume = t.nativeId;
  resetLive(t);
  row(t, 'note', '·', h('div', { class: 'body', text: 'stopped: the next message starts it again in the same conversation' }));
  setState(t, 'idle');
}

const MENUS = {
  session: ['New tab', 'New Claude Code tab', 'New Codex tab', 'New OpenClaw tab', 'New tab with agent…', 'Duplicate tab', 'Fork conversation', '-',
    'Go to the tab that needs you', '-',
    'Open saved session…', 'Reload saved sessions', '-', 'Interrupt the agent', 'Restart the agent (keeps the conversation)', 'Rename tab…', '-',
    'Attach files…', 'Clear attachments', '-',
    'Copy last reply', 'Copy last code block', 'Copy transcript as Markdown', 'Save transcript as Markdown', '-',
    'Copy session id', 'Copy folder path', 'Reveal folder', '-', 'Close tab', 'Close other tabs', 'Close tabs to the right', 'Reopen closed tab', 'Recently closed tabs…'],
  view: ['Find in session', '-', 'Split view', 'Move tab to the other pane', 'Toggle sidebar', '-', 'Theme…', 'Switch light and dark', 'Bigger text', 'Smaller text', '-',
    'Expand all tool output', 'Collapse all tool output', 'View images in this tab', '-', 'Use the system title bar'],
  agent: ['Switch model…', 'MCP servers…', '-', 'Go to a running agent or task…', 'Send running work to the background', '-', 'Turn on notifications', '-', 'Settings…'],
};
function openMenu(btn) {
  const items = MENUS[btn.dataset.menu].map((name) => {
    if (name === '-') return '-';
    const c = COMMANDS.find((x) => x.t === name);
    if (!c) return { t: name, disabled: true };
    const label = name === 'Use the system title bar' && !cfg.own_titlebar ? 'Use feather-code’s title bar' : name;
    return { t: label, k: c.k, run: c.run };
  });
  btn.classList.add('open');
  ctxMenu(items, btn, { onClose: () => btn.classList.remove('open') });
}

/** The one menu: menubar menus, context menus, keyboard-opened menus.
 *  items: [{t, k?, run, disabled?, check?: bool, danger?: bool, sub?: items}] | '-'.
 *  at: {x, y} in client pixels, or an Element (the menu opens under it). Returns the close function. */
function ctxMenu(items, at, { onClose } = {}) {
  let done = false;
  const o = $('#overlay');
  const close = () => {
    if (done) return;
    done = true;
    removeEventListener('blur', close);
    removeEventListener('resize', close);
    if (root.el.isConnected) closeOverlay();
    onClose?.();
  };
  // Close first, then run, so focus the entry sets (a rename box) is not taken back by closeOverlay().
  const pick = (it) => { close(); it.run?.(); };
  // At (x, y); past the right edge it ends at xAlt (or the edge), past the bottom it ends at yAlt (or y).
  const place = (el, x, y, xAlt, yAlt) => {
    const r = el.getBoundingClientRect();
    const left = x + r.width > innerWidth - 4 ? (xAlt != null ? xAlt - r.width : innerWidth - r.width - 4) : x;
    const top = y + r.height > innerHeight - 4 ? (yAlt ?? y) - r.height : y;
    el.style.left = `${Math.max(4, left)}px`;
    el.style.top = `${Math.max(4, top)}px`;
  };
  const box = (list, back) => {
    const el = h('div', { class: 'dropdown ctx', tabindex: '-1', role: 'menu' });
    const ents = [];
    let sel = -1, child = null;
    const select = (i) => { sel = i; ents.forEach((e, j) => e.el.classList.toggle('sel', j === i)); if (i >= 0) reveal(ents[i].el); };
    const closeChild = () => { child?.el.remove(); child = null; };
    const openChild = (i, kb) => {
      if (child?.owner === i) { if (kb) { child.el.focus(); child.move(1); } return; }
      closeChild();
      child = box(ents[i].it.sub, () => { closeChild(); el.focus(); });
      child.owner = i;
      o.append(child.el);
      const r = ents[i].el.getBoundingClientRect();
      place(child.el, r.right - 2, r.top - 4, r.left + 2, r.bottom + 4);
      if (kb) { child.el.focus(); child.move(1); }
    };
    const move = (d) => {
      const n = ents.length;
      const start = sel < 0 && d < 0 ? 0 : sel;
      for (let s = 1; s <= n; s++) { const j = (((start + d * s) % n) + n) % n; if (!ents[j].it.disabled) { select(j); return; } }
    };
    const activate = (i, kb) => {
      const it = ents[i]?.it;
      if (!it || it.disabled) return;
      if (it.sub) openChild(i, kb); else pick(it);
    };
    for (const it of list) {
      if (it === '-') { el.append(h('div', { class: 'sep' })); continue; }
      const i = ents.length;
      const opt = h('div', { class: 'opt' + (it.disabled ? ' disabled' : '') + (it.danger ? ' danger' : '') + (it.sub ? ' has-sub' : ''),
        role: 'menuitem', 'data-i': i,
        onmousemove: () => {
          if (sel === i) return;
          select(it.disabled ? -1 : i);
          if (child && child.owner !== i) closeChild();
          if (it.sub && !it.disabled) openChild(i, false);
        },
        onclick: (e) => { e.stopPropagation(); activate(i, false); } },
      it.check != null ? h('span', { class: 'ck', text: it.check ? '✓' : '' }) : null,
      h('span', { class: 't', text: it.t }), it.k ? h('span', { class: 'k', text: key(it.k) }) : null);
      ents.push({ it, el: opt });
      el.append(opt);
    }
    el.onkeydown = (e) => {
      e.stopPropagation();
      const k = e.key;
      if (k === 'ArrowDown' || k === 'ArrowUp') move(k === 'ArrowDown' ? 1 : -1);
      else if (k === 'Home') { sel = -1; move(1); }
      else if (k === 'End') { sel = ents.length; move(-1); }
      else if (k === 'Enter' || k === ' ') activate(sel, true);
      else if (k === 'ArrowRight') { if (ents[sel]?.it.sub) activate(sel, true); }
      else if (k === 'ArrowLeft') { if (back) back(); }
      else if (k === 'Escape') { if (back) back(); else close(); }
      else if (k === 'Tab') { /* stay in the menu */ }
      else if (k.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey && k.trim()) {
        const n = ents.length, c = k.toLowerCase();
        for (let s = 1; s <= n; s++) {
          const j = (Math.max(sel, -1) + s + n) % n;
          if (!ents[j].it.disabled && ents[j].it.t.toLowerCase().startsWith(c)) { select(j); break; }
        }
      } else return;
      e.preventDefault();
    };
    return { el, move };
  };
  const root = box(items, null);
  overlay(root.el);
  if (at instanceof Element) { const r = at.getBoundingClientRect(); place(root.el, r.left, r.bottom + 2, null, r.top - 2); }
  else place(root.el, at.x, at.y);
  o.onmousedown = (e) => { if (e.target === o && e.button !== 2) close(); };
  // A right-click elsewhere moves the menu there, as native menus do.
  o.oncontextmenu = (e) => {
    e.preventDefault();
    if (e.target !== o) return;
    close();
    document.elementFromPoint(e.clientX, e.clientY)?.dispatchEvent(new MouseEvent('contextmenu',
      { clientX: e.clientX, clientY: e.clientY, bubbles: true, cancelable: true }));
  };
  o.onwheel = (e) => { if (e.target === o) close(); };
  addEventListener('blur', close);
  addEventListener('resize', close);
  root.el.focus();
  return close;
}

// ---------------------------------------------------------------- context menus: tabs, sidebar rows, folders
const busy = (t) => t && (t.state === 'running' || t.state === 'waiting');
const shq = (s) => `'${String(s).replace(/'/g, `'\\''`)}'`;

/** Shows a file selected in the file manager, or opens a folder. A folder falls back to plain xdg-open. */
function revealPath(path, isDir = false) {
  if (!path) return;
  invoke('reveal_path', { path }).catch((e) => {
    if (isDir) invoke('open_external', { target: path }).catch((x) => toast(String(x), 3000));
    else toast(String(e), 3000);
  });
}

/** The transcript file of a tab: the one it was opened from, the sidebar's, or Claude's own lookup by id. */
async function transcriptOf(t) {
  if (t.historyPath) return t.historyPath;
  const it = histById.get(t.nativeId);
  if (it) return it.path;
  if (t.backend !== 'claude' || !t.nativeId) return '';
  return (await invoke('find_transcript', { nativeId: t.nativeId }).catch(() => null)) || '';
}

/** A new tab that continues a tab's conversation under a new id, next to it. Claude only. */
async function forkTab(t) {
  if (t.backend !== 'claude' || !t.nativeId) return;
  const path = await transcriptOf(t);
  const it = histById.get(t.nativeId) || { backend: t.backend, cwd: t.cwd, native_id: t.nativeId, path, title: tabTitle(t) };
  const pi = paneOf(t.id);
  const f = await openHistory({ ...it, path, title: tabTitle(t) }, pi < 0 ? focusPane : pi, { fork: true, index: pi < 0 ? undefined : panes[pi].tabs.indexOf(t.id) + 1 });
  f.model = t.model; f.ui.model.value = t.model;
  f.effort = t.effort; fillEfforts(f);
}

/** Closes several tabs, asking first when any of their agents is still working. */
async function closeMany(ids) {
  ids = [...ids];
  if (!ids.length) return;
  const n = ids.filter((id) => busy(tabs.get(id))).length;
  if (n && !(await confirmBox(`${n === 1 ? 'An agent is' : `${n} agents are`} still working`,
    `Close ${plural(ids.length, 'tab')}? Their agents stop; the conversations stay saved.`, 'Close', { danger: true }))) return;
  for (const id of ids) closeTab(id);
}

function setTitle(t, v) {
  t.title = v;
  if (t.nativeId) { if (v) cfg.side_titles[t.nativeId] = v; else delete cfg.side_titles[t.nativeId]; saveCfg(); }
}

let renaming = null;  // { id, input, end(keep) } while a tab's title is a text box
/** Turns a tab's title into a text box: Enter or leaving it keeps the text, Esc puts the old title back. */
function renameTab(t) {
  const pi = paneOf(t.id);
  if (pi < 0) return;
  if (panes[pi].active !== t.id || focusPane !== pi) { panes[pi].active = t.id; focusPane = pi; render(); }
  else if (renaming) renaming.end(true);
  const span = panes[pi].strip?.querySelector(`.tab[data-tab="${t.id}"] .t`);
  if (!span) return;
  const input = h('input', { class: 'field tabedit', spellcheck: 'false', value: tabTitle(t) });
  const r = { id: t.id, input };
  r.end = (keep, refocus = false) => {
    if (renaming !== r) return;
    renaming = null;
    if (keep) { const v = input.value.trim(); if (v !== tabTitle(t)) setTitle(t, v); }
    renderTabs(); renderSide(); renderStatus();
    if (refocus) t.ui.ta.focus();
  };
  input.onkeydown = (e) => {
    e.stopPropagation();
    if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); r.end(true, true); }
    else if (e.key === 'Escape') { e.preventDefault(); r.end(false, true); }
  };
  input.onblur = () => r.end(true);
  for (const ev of ['click', 'dblclick', 'auxclick', 'pointerdown', 'mousedown']) input.addEventListener(ev, (e) => e.stopPropagation());
  span.replaceWith(input);
  renaming = r;
  input.focus();
  input.select();
}

/** The actions on a tab (tab strip, its sidebar row, Shift+F10). `side` leaves out what the sidebar row has itself. */
function tabMenu(t, { side = false } = {}) {
  const pi = paneOf(t.id);
  const ids = pi >= 0 ? panes[pi].tabs : [t.id];
  const idx = ids.indexOf(t.id);
  const lone = panes.length === 1 && panes[0].tabs.length === 1;
  return [
    { t: 'Rename…', run: () => renameTab(t) },
    { t: 'Duplicate', run: () => placeTab(newTab({ backend: t.backend, cwd: t.cwd, model: t.model, effort: t.effort, mode: t.mode }).id, pi < 0 ? focusPane : pi, idx + 1) },
    t.backend === 'claude' ? { t: 'Fork conversation', disabled: !t.nativeId, run: () => forkTab(t) } : null,
    side ? null : { t: panes.length === 1 ? 'Split right' : 'Move to the other pane', k: 'Ctrl+Shift+M', disabled: lone, run: () => placeTab(t.id, otherPane(pi)) },
    '-',
    { t: 'Interrupt', k: 'Esc', disabled: !busy(t), run: () => interrupt(t) },
    { t: 'Restart the agent', disabled: !t.sid, run: () => restart(t) },
    { t: 'Attach files…', k: 'Ctrl+Shift+A', run: () => { if (activeTab() !== t) openTab(t); pickFiles(t); } },
    '-',
    { t: 'Copy session id', disabled: !t.nativeId, run: () => copy(t.nativeId) },
    { t: 'Copy folder path', disabled: !t.cwd, run: () => copy(t.cwd) },
    { t: 'Reveal folder', disabled: !t.cwd, run: () => revealPath(t.cwd, true) },
    { t: 'Reveal transcript', disabled: !t.historyPath && !t.nativeId, run: async () => { const p = await transcriptOf(t); if (p) revealPath(p); else toast('no transcript found'); } },
    '-',
    { t: 'Close', k: 'Ctrl+W', run: () => closeTab(t.id) },
    side ? null : { t: 'Close others', disabled: ids.length < 2, run: () => closeMany(ids.filter((x) => x !== t.id)) },
    side ? null : { t: 'Close to the right', disabled: idx < 0 || idx === ids.length - 1, run: () => closeMany(ids.slice(idx + 1)) },
  ].filter(Boolean);
}

/** The empty part of a tab strip. */
function stripMenu(pi) {
  const t = tabs.get(panes[pi]?.active);
  return [
    { t: 'New tab', k: 'Ctrl+T', run: () => openTab(newTab(), pi) },
    { t: 'New tab in this folder', disabled: !t, run: () => placeTab(newTab({ backend: t.backend, cwd: t.cwd, model: t.model, mode: t.mode }).id, pi) },
    { t: panes.length === 1 ? 'Split view' : 'Unsplit', k: 'Ctrl+\\', run: () => toggleSplit() },
    '-',
    { t: 'Close all in this pane', disabled: !panes[pi]?.tabs.length, run: () => closeMany(panes[pi].tabs) },
  ];
}

async function renameSession(it) {
  const v = await askText('Rename session (empty: the original name)', histTitle(it));
  if (v == null) return;
  const name = v.trim();
  if (name) cfg.side_titles[it.native_id] = name; else delete cfg.side_titles[it.native_id];
  for (const t of tabs.values()) if (t.nativeId === it.native_id) t.title = name || it.title || '';
  saveCfg();
  renderTabs(); renderSide(); renderStatus();
}

function togglePin(id) {
  const i = cfg.side_pins.indexOf(id);
  if (i >= 0) cfg.side_pins.splice(i, 1); else cfg.side_pins.push(id);
  saveCfg();
  renderSide();
}

async function trashSession(it) {
  if ([...tabs.values()].some((t) => t.nativeId === it.native_id && t.sid)) { toast('close its tab first'); return; }
  const recent = Date.now() / 1000 - it.mtime < 60 ? '\n\nThis session was active in the last minute.' : '';
  if (!(await confirmBox('Move this session to the Trash?', `${histTitle(it)}\n${it.path}${recent}`, 'Move to Trash', { danger: true }))) return;
  try { await invoke('trash_session', { path: it.path }); } catch (e) { toast(String(e), 4000); return; }
  history = history.filter((x) => x.native_id !== it.native_id);
  histById.delete(it.native_id);
  cfg.side_pins = cfg.side_pins.filter((x) => x !== it.native_id);
  delete cfg.side_titles[it.native_id];
  for (const t of tabs.values()) if (t.nativeId === it.native_id && t.historyPath === it.path) t.historyPath = '';
  saveCfg();
  renderSide();
  toast('moved to the Trash');
}

/** Context menu of a sidebar row: { tab } for an open tab, { item } for a saved session. */
function sideMenu({ tab, item }) {
  if (tab) return [
    { t: 'Open', run: () => openTab(tab) },
    { t: panes.length === 1 ? 'Open in a split' : 'Open in the other pane',
      disabled: panes.length === 1 && panes[0].tabs.length === 1, run: () => placeTab(tab.id, otherPane(paneOf(tab.id))) },
    '-',
    ...tabMenu(tab, { side: true }),
  ];
  const live = [...tabs.values()].some((t) => t.nativeId === item.native_id && t.sid);
  const resume = item.backend === 'claude' ? `claude --resume ${item.native_id}` : item.backend === 'codex' ? `codex resume ${item.native_id}` : '';
  return [
    { t: 'Open', run: () => openHistory(item) },
    { t: panes.length === 1 ? 'Open in a split' : 'Open in the other pane', run: () => openHistory(item, otherPane(focusPane)) },
    item.backend === 'claude' ? { t: 'Fork conversation', run: () => openHistory(item, focusPane, { fork: true }) } : null,
    { t: 'Rename…', run: () => renameSession(item) },
    { t: cfg.side_pins.includes(item.native_id) ? 'Unpin' : 'Pin to the top', run: () => togglePin(item.native_id) },
    '-',
    { t: 'Copy session id', run: () => copy(item.native_id) },
    { t: 'Copy folder path', disabled: !item.cwd, run: () => copy(item.cwd) },
    { t: 'Copy resume command', disabled: !resume || !item.cwd, run: () => copy(`cd ${shq(item.cwd)} && ${resume}`) },
    { t: 'Reveal transcript', disabled: !item.path, run: () => revealPath(item.path) },
    '-',
    { t: live ? 'Move to Trash (close its tab first)' : 'Move to Trash…', danger: true, disabled: live || item.backend !== 'claude',
      run: () => trashSession(item) },
  ].filter(Boolean);
}

function moveDir(dir, before) {
  const order = sideDirs.filter((d) => d !== dir);
  const i = before == null ? -1 : order.indexOf(before);
  order.splice(i < 0 ? order.length : i, 0, dir);
  cfg.dir_order = order;
  saveCfg();
  renderSide();
}

/** Context menu of a folder heading. */
function dirMenu(dir) {
  const items = history.filter((it) => dirOf(it) === dir);
  const known = dir !== '(unknown folder)';
  const i = sideDirs.indexOf(dir);
  return [
    { t: 'New session here', disabled: !known, run: () => openTab(newTab({ cwd: dir })) },
    { t: panes.length === 1 ? 'New session here in a split' : 'New session here in the other pane', disabled: !known,
      run: () => placeTab(newTab({ cwd: dir }).id, otherPane(focusPane)) },
    { t: 'Open the latest session', disabled: !items.length, run: () => openHistory(items[0]) },
    '-',
    { t: 'Collapse all folders', run: () => { for (const d of sideDirs) cfg.side_folds[d] = true; saveCfg(); renderSide(); } },
    { t: 'Expand all folders', run: () => { for (const d of sideDirs) cfg.side_folds[d] = false; saveCfg(); renderSide(); } },
    { t: 'Move up', disabled: i <= 0, run: () => moveDir(dir, sideDirs[i - 1]) },
    { t: 'Move down', disabled: i < 0 || i >= sideDirs.length - 1, run: () => moveDir(dir, sideDirs[i + 2] ?? null) },
    { t: 'Reset folder order', disabled: !cfg.dir_order.length, run: () => { cfg.dir_order = []; saveCfg(); renderSide(); } },
    '-',
    { t: 'Copy folder path', disabled: !known, run: () => copy(dir) },
    { t: 'Reveal folder', disabled: !known, run: () => revealPath(dir, true) },
  ];
}

/** The "Open" and "Pinned" headings. */
function headingMenu(which) {
  if (which === 'pinned') return [{ t: 'Unpin all', run: () => { cfg.side_pins = []; saveCfg(); renderSide(); } }];
  return [
    { t: 'New tab', k: 'Ctrl+T', run: () => openTab(newTab()) },
    { t: 'Close all tabs', run: () => closeMany([...tabs.keys()]) },
  ];
}

/** The menu for whatever was right-clicked, or null to leave the webview's own menu (text, fields). */
function menuAt(el) {
  const tab = el.closest('.tabs .tab[data-tab]');
  if (tab) { const t = tabs.get(tab.dataset.tab); return t && tabMenu(t); }
  const strip = el.closest('.tabs[data-pane]');
  if (strip) return stripMenu(+strip.dataset.pane);
  const row = el.closest('#side-list .item[data-i]');
  if (row) return sideItems[+row.dataset.i]?.menu() || null;
  const dir = el.closest('#side-list .heading[data-dir]');
  if (dir) return dirMenu(dir.dataset.dir);
  const hd = el.closest('#side-list .heading[data-heading]');
  if (hd) return headingMenu(hd.dataset.heading);
  const lh = el.closest('.lane > .lh');
  if (lh) {
    const t = [...tabs.values()].find((x) => x.ui.log.contains(lh));
    const L = t?.lanes.get(lh.parentElement.dataset.lane);
    return L ? laneMenuItems(t, L) : null;
  }
  return null;
}

/** Shift+F10 / the Menu key: the selected sidebar row's menu while the filter has focus, else the shown tab's. */
function keyMenu() {
  if (document.activeElement === $('#filter') && sideSel >= 0) {
    const it = sideItems[sideSel];
    if (it?.menu) ctxMenu(it.menu(), $(`#side-list [data-i="${sideSel}"]`) || $('#filter'));
    return;
  }
  const t = activeTab();
  if (!t) return;
  const el = panes[focusPane].strip?.querySelector(`.tab[data-tab="${t.id}"]`);
  ctxMenu(tabMenu(t), el || { x: 40, y: 40 });
}

/** The tab menu as a palette (Ctrl+Shift+F10), so its entries can be searched. */
function tabActions() {
  const t = activeTab();
  if (!t) return;
  palette(tabMenu(t).filter((i) => i !== '-' && !i.disabled).map((i) => ({ t: i.t, k: i.k && key(i.k), run: i.run })), { placeholder: `Actions for ${tabTitle(t)}` });
}

// ---------------------------------------------------------------- pointer drags: tabs, sidebar rows, folders
// Pointer events, not HTML5 drag and drop: on WebKitGTK a native drag goes through GTK, where the file-drop handler
// swallows it. Drags hold ids, never elements, since the strips and the sidebar are rebuilt on every state change.
let drag = null;     // { kind: 'tab'|'live'|'hist'|'pin'|'dir', id, label, x0, y0, x, y, started, ghost, raf }
let suppressClick = false;

function dragArm(e) {
  if (e.button !== 0 || drag || !$('#overlay').hidden) return;
  if (e.target.closest('.x, input, button')) return;
  const tab = e.target.closest('.tabs .tab[data-tab]');
  const row = !tab && e.target.closest('#side-list .item');
  const hd = !tab && !row && e.target.closest('#side-list .heading.fold[data-dir]');
  let kind, id;
  if (tab) { kind = 'tab'; id = tab.dataset.tab; }
  else if (row?.dataset.tab) { kind = 'live'; id = row.dataset.tab; }
  else if (row?.dataset.sid) { kind = row.hasAttribute('data-pin') ? 'pin' : 'hist'; id = row.dataset.sid; }
  else if (hd) { kind = 'dir'; id = hd.dataset.dir; }
  else return;
  const label = (tab || row || hd).querySelector('.t, .hl')?.textContent || id;
  drag = { kind, id, label, x0: e.clientX, y0: e.clientY, x: e.clientX, y: e.clientY, started: false, ghost: null, raf: 0 };
  addEventListener('pointermove', dragMove);
  addEventListener('pointerup', dragEnd);
  addEventListener('pointercancel', dragStop);
  addEventListener('blur', dragStop);
}

function dragMove(e) {
  const d = drag;
  if (!d) return;
  if (!(e.buttons & 1)) { dragStop(); return; }  // released outside the window
  d.x = e.clientX; d.y = e.clientY;
  if (!d.started) {
    if (Math.hypot(d.x - d.x0, d.y - d.y0) < 5) return;
    d.started = true;
    d.ghost = h('div', { class: 'dragghost', text: d.label });
    document.body.append(d.ghost);
    document.body.classList.add('dragging');
    getSelection()?.removeAllRanges();
    if (d.kind === 'dir') renderSide(); else { renderTabs(); renderSide(); }
    d.raf = requestAnimationFrame(dragScroll);
  }
  d.ghost.style.transform = `translate(${d.x + 12}px, ${d.y + 8}px)`;
  showMark(dropTarget(d.x, d.y, d.kind));
}

// Near an edge of the sidebar list or a tab strip, scroll it while the pointer is held there.
function dragScroll() {
  const d = drag;
  if (!d?.started) return;
  const edge = 24, step = 8;
  let moved = false;
  const list = $('#side-list');
  const lr = list.getBoundingClientRect();
  if (d.x >= lr.left && d.x <= lr.right) {
    if (d.y < lr.top + edge && d.y > lr.top - edge && list.scrollTop > 0) { list.scrollTop -= step; moved = true; }
    else if (d.y > lr.bottom - edge && d.y < lr.bottom + edge) { const b = list.scrollTop; list.scrollTop += step; moved = list.scrollTop !== b; }
  }
  for (const p of panes) {
    const s = p.strip;
    if (!s) continue;
    const r = s.getBoundingClientRect();
    if (d.y < r.top || d.y > r.bottom) continue;
    if (d.x < r.left + edge && s.scrollLeft > 0) { s.scrollLeft -= step; moved = true; }
    else if (d.x > r.right - edge) { const b = s.scrollLeft; s.scrollLeft += step; moved = moved || s.scrollLeft !== b; }
  }
  if (moved) showMark(dropTarget(d.x, d.y, d.kind));
  d.raf = requestAnimationFrame(dragScroll);
}

function dragEnd(e) {
  const d = drag;
  if (!d) return;
  const tgt = d.started ? dropTarget(e.clientX, e.clientY, d.kind) : null;
  dragStop();
  if (!d.started) return;
  // The click that follows the pointerup must not activate the tab or fold the folder it lands on.
  suppressClick = true;
  setTimeout(() => { suppressClick = false; }, 0);
  if (tgt) applyDrop(d, tgt);
}

function dragStop() {
  const d = drag;
  if (!d) return;
  drag = null;
  removeEventListener('pointermove', dragMove);
  removeEventListener('pointerup', dragEnd);
  removeEventListener('pointercancel', dragStop);
  removeEventListener('blur', dragStop);
  if (!d.started) return;
  cancelAnimationFrame(d.raf);
  d.ghost?.remove();
  showMark(null);
  document.body.classList.remove('dragging');
  renderTabs(); renderSide();
}

/** What is under (x, y) for a drag of `kind` ('tab', 'live', 'hist', 'pin', 'dir', or 'file' for files from the
 *  desktop). Returns null (nothing, or a no-op) or { type: 'strip', pane, index } | { type: 'pane', pane, side }
 *  | { type: 'dir', before } | { type: 'pin', before } | { type: 'side' }, each with mark ('bar'|'zone'), rect and
 *  maybe a label for showMark. A pane index of panes.length means "split into a new pane". */
function dropTarget(x, y, kind) {
  const el = document.elementFromPoint(x, y);
  if (!el) return null;
  const list = $('#side-list');
  if (el.closest('#sidebar')) {
    if (kind === 'file') return { type: 'side', mark: 'zone', rect: list.getBoundingClientRect() };
    if (kind === 'dir') return dirTarget(list, y);
    if (kind === 'hist' || kind === 'pin') return pinTarget(list, y, kind);
    return null;
  }
  if (kind === 'dir') return null;
  const paneEl = el.closest('.pane[data-pane]');
  if (!paneEl) return null;
  const pi = +paneEl.dataset.pane;
  if (!panes[pi]) return null;
  const pr = paneEl.getBoundingClientRect();
  if (kind === 'file') return { type: 'pane', pane: pi, side: 'center', mark: 'zone', rect: pr };
  const isTab = kind === 'tab' || kind === 'live';
  const from = isTab ? paneOf(drag?.id) : -1;
  const strip = el.closest('.tabs[data-pane]');
  if (strip) {
    const ts = [...strip.querySelectorAll('.tab[data-tab]')];
    const rs = ts.map((tb) => tb.getBoundingClientRect());
    let index = rs.findIndex((r) => x < r.left + r.width / 2);
    if (index < 0) index = ts.length;
    if (isTab && from === pi) { const i = panes[pi].tabs.indexOf(drag.id); if (index === i || index === i + 1) return null; }
    const sr = strip.getBoundingClientRect();
    const bx = index < rs.length ? rs[index].left : rs.length ? rs[rs.length - 1].right : sr.left;
    return { type: 'strip', pane: pi, index, mark: 'bar',
      rect: { left: Math.max(sr.left, Math.min(bx - 1, sr.right - 2)), top: sr.top, width: 2, height: sr.height } };
  }
  const canSplit = panes.length < MAX_PANES && !(isTab && from === pi && panes[pi].tabs.length === 1);
  if (canSplit && x > pr.left + pr.width * 0.65) return { type: 'pane', pane: panes.length, side: 'right', mark: 'zone', label: 'Split',
    rect: { left: pr.left + pr.width / 2, top: pr.top, width: pr.width / 2, height: pr.height } };
  if (isTab && from === pi && kind === 'tab') return null;
  return { type: 'pane', pane: pi, side: 'center', mark: 'zone', label: isTab ? 'Move here' : 'Open here', rect: pr };
}

// A folder drag: the gap between two folder headings.
function dirTarget(list, y) {
  const heads = [...list.querySelectorAll('.heading.fold[data-dir]')];
  if (!heads.length) return null;
  const dirs = heads.map((x) => x.dataset.dir);
  let k = heads.findIndex((x) => { const r = x.getBoundingClientRect(); return y < r.top + r.height / 2; });
  if (k < 0) k = heads.length;
  const i = dirs.indexOf(drag?.id);
  if (i >= 0 && (k === i || k === i + 1)) return null;
  const lr = list.getBoundingClientRect();
  const by = k < heads.length ? heads[k].getBoundingClientRect().top - 4 : list.lastElementChild.getBoundingClientRect().bottom + 2;
  return { type: 'dir', before: k < heads.length ? dirs[k] : null, mark: 'bar',
    rect: { left: lr.left + 4, top: Math.max(lr.top, Math.min(by - 1, lr.bottom - 2)), width: lr.width - 8, height: 2 } };
}

// A saved-session drag over the Pinned block: reorder, or pin it there.
function pinTarget(list, y, kind) {
  const pins = [...list.querySelectorAll('.item[data-pin]')];
  const head = list.querySelector('.heading[data-heading="pinned"]');
  if (!pins.length || !head) return null;
  const last = pins[pins.length - 1].getBoundingClientRect();
  if (y < head.getBoundingClientRect().top || y > last.bottom + last.height / 2) return null;
  const ids = pins.map((p) => p.dataset.sid);
  let k = pins.findIndex((p) => { const r = p.getBoundingClientRect(); return y < r.top + r.height / 2; });
  if (k < 0) k = pins.length;
  const i = ids.indexOf(drag?.id);
  if (i >= 0 && (k === i || k === i + 1)) return null;
  const lr = list.getBoundingClientRect();
  const by = k < pins.length ? pins[k].getBoundingClientRect().top : last.bottom;
  return { type: 'pin', before: k < pins.length ? ids[k] : null, mark: 'bar', rect: { left: lr.left + 4, top: by - 1, width: lr.width - 8, height: 2 } };
}

/** Draws a drop target (or hides the mark for null). One fixed element, outside everything that gets rebuilt. */
function showMark(tgt) {
  const m = $('#dropmark');
  if (!tgt) { m.className = ''; m.removeAttribute('data-label'); return; }
  const r = tgt.rect;
  m.className = tgt.mark;
  Object.assign(m.style, { left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px` });
  if (tgt.label) m.dataset.label = tgt.label; else m.removeAttribute('data-label');
}

function applyDrop(d, tgt) {
  if (d.kind === 'dir') { if (tgt.type === 'dir') moveDir(d.id, tgt.before); return; }
  if (tgt.type === 'pin') {
    const pins = cfg.side_pins.filter((x) => x !== d.id);
    const i = tgt.before == null ? -1 : pins.indexOf(tgt.before);
    pins.splice(i < 0 ? pins.length : i, 0, d.id);
    cfg.side_pins = pins;
    saveCfg();
    renderSide();
    return;
  }
  const index = tgt.type === 'strip' ? tgt.index : undefined;
  if (d.kind === 'tab' || d.kind === 'live') {
    if (!tabs.has(d.id)) return;
    if (tgt.type === 'pane' && tgt.side === 'center' && paneOf(d.id) === tgt.pane) openTab(tabs.get(d.id));  // a sidebar row onto its own pane
    else placeTab(d.id, tgt.pane, index ?? Infinity);
    return;
  }
  const it = histById.get(d.id);
  if (it) openHistory(it, tgt.pane, { index });
}

document.addEventListener('pointerdown', dragArm, true);
document.addEventListener('click', (e) => { if (suppressClick) { suppressClick = false; e.stopPropagation(); e.preventDefault(); } }, true);
document.addEventListener('keydown', (e) => { if (drag?.started && e.key === 'Escape') { e.stopPropagation(); e.preventDefault(); dragStop(); } }, true);

async function settings(focus) {
  const f = (label, k, attrs = {}) => {
    const inp = h('input', { class: 'field', spellcheck: 'false', value: cfg[k] ?? '', ...attrs });
    inp.onchange = () => { cfg[k] = attrs.type === 'number' ? +inp.value : inp.value; saveCfg(); if (k.includes('font')) applyTheme(); };
    return [h('label', { text: label }), inp];
  };
  const sel = (label, k, opts) => {
    const s = h('select', { class: 'field' }, opts.map(([v, l]) => h('option', { value: v, text: l })));
    s.value = cfg[k];
    s.onchange = () => { cfg[k] = s.value; saveCfg(); applyTheme(); };
    return [h('label', { text: label }), s];
  };
  const mcpBox = h('div', { class: 'sect' }, h('div', { class: 'dim', text: 'Looking for MCP servers…' }));
  const dlg = h('div', { class: 'dialog' },
    h('h2', {}, h('span', { class: 'grow', text: 'Settings' }), h('button', { class: 'btn', text: 'Close', onclick: () => { closeOverlay(); refreshAllEmpty(); } })),
    h('div', { class: 'sect' }, h('div', { class: 'heading', text: 'Agents' }), h('div', { class: 'form' },
      sel('New tabs use', 'backend', [['claude', 'Claude Code'], ['codex', 'Codex'], ['acp', 'OpenClaw (ACP)']]),
      f('Claude Code program', 'claude_path', { placeholder: detected.claude || 'not found' }),
      f('Claude Code extra arguments', 'claude_args', { placeholder: 'e.g. --add-dir ~/notes' }),
      f('Codex program', 'codex_path', { placeholder: detected.codex || 'not found: npm i -g @openai/codex' }),
      f('Codex extra arguments', 'codex_args', { placeholder: 'e.g. -c model_reasoning_effort=high' }),
      f('ACP agent command', 'acp_command', { placeholder: detected.openclaw ? `${detected.openclaw} acp` : 'openclaw acp' }),
      f('Default folder', 'cwd', { placeholder: '~' }),
      f('Claude default model', 'claude_model', { placeholder: 'the CLI default', list: 'claude-models' }),
      f('Codex default model', 'codex_model', { placeholder: 'the CLI default', list: 'codex-models' }),
      sel('Claude permission mode', 'permission_mode', [['default', 'ask first'], ['acceptEdits', 'accept edits'], ['auto', 'auto'], ['plan', 'plan'], ['bypassPermissions', 'bypass']]),
      sel('Codex sandbox', 'sandbox', [['read-only', 'read-only'], ['workspace-write', 'workspace write'], ['danger-full-access', 'full access']]))),
    h('div', { class: 'sect' }, h('div', { class: 'heading', text: 'Look' }), h('div', { class: 'form' },
      sel('Light or dark', 'appearance', [['system', 'follow the system'], ['dark', 'dark'], ['light', 'light']]),
      sel('Dark theme', 'theme_dark', themeOptions('dark')),
      sel('Light theme', 'theme_light', themeOptions('light')),
      sel('On start', 'restore_tabs', [['yes', 'reopen the last tabs'], ['no', 'one new tab']]),
      titlebarSel(),
      f('Text size (px)', 'font_size', { type: 'number', min: 10, max: 20 }),
      f('Interface font', 'ui_font', { placeholder: 'from the theme' }),
      f('Code font', 'mono_font', { placeholder: 'from the theme' }),
      h('label', { text: 'Themes' }), h('span', { class: 'dim', text: `${detected.config_dir || '~/.config/feather-code'}/themes/*.theme, and feather-fm's own themes folder` }))),
    mcpBox);
  overlay(dlg, true);
  if (focus === 'mcp') dlg.scrollTop = mcpBox.offsetTop;
  drawMcp(mcpBox);
}

function titlebarSel() {
  const s = h('select', { class: 'field' }, h('option', { value: 'own', text: 'feather-code draws it' }), h('option', { value: 'system', text: 'the system’s' }));
  s.value = cfg.own_titlebar ? 'own' : 'system';
  s.onchange = () => { cfg.own_titlebar = s.value === 'own'; saveCfg(); applyTitlebar(); };
  return [h('label', { text: 'Title bar' }), s];
}

// ---------------------------------------------------------------- window frame
const win = T?.window?.getCurrentWindow?.();
function applyTitlebar() {
  const own = !!win && cfg.own_titlebar;
  $('#wctl').hidden = !own;
  document.body.classList.toggle('ownbar', own);
  win?.setDecorations(!own).catch(() => {});
}
$('#w-min').addEventListener('click', () => win?.minimize());
$('#w-max').addEventListener('click', () => win?.toggleMaximize());
$('#w-close').addEventListener('click', () => win?.close());

async function drawMcp(box) {
  let found = {};
  try { found = await invoke('mcp_scan'); } catch (e) { box.replaceChildren(h('div', { class: 'bad', text: String(e) })); return; }
  for (const [name, s] of Object.entries(found)) {
    if (!cfg.mcp[name]) cfg.mcp[name] = { enabled: !s.local ? false : true, shared: s.local && !s.native, native: !!s.native, config: s.config, source: s.source, local: s.local };
    else Object.assign(cfg.mcp[name], { config: s.config, source: s.source, local: s.local });
    cfg.mcp[name].nativePath = s.native || null;
  }
  const on = h('input', { type: 'checkbox' }); on.checked = cfg.mcp_enabled;
  on.onchange = () => { cfg.mcp_enabled = on.checked; saveCfg(); };
  const strict = h('input', { type: 'checkbox' }); strict.checked = cfg.mcp_strict;
  strict.onchange = () => { cfg.mcp_strict = strict.checked; saveCfg(); };
  const rows = Object.entries(cfg.mcp).sort(([a], [b]) => a.localeCompare(b)).map(([name, s]) => {
    const en = h('input', { type: 'checkbox' }); en.checked = !!s.enabled; en.onchange = () => { s.enabled = en.checked; saveCfg(); };
    const sh = h('input', { type: 'checkbox', disabled: !s.local || !detected.mcp_share }); sh.checked = !!s.shared && s.local;
    sh.onchange = () => { s.shared = sh.checked; saveCfg(); };
    const nv = h('input', { type: 'checkbox', disabled: !s.nativePath, title: s.nativePath || 'no native version' });
    nv.checked = !!s.native && !!s.nativePath;
    nv.onchange = () => { s.native = nv.checked; saveCfg(); };
    const c = s.config || {};
    return h('tr', {}, h('td', {}, en), h('td', {}, sh), h('td', {}, nv), h('td', { text: name }), h('td', { class: 'dim', text: s.source || '' }),
      h('td', { class: 'cmd', title: c.url || [c.command, ...(c.args || [])].join(' '), text: c.url || [c.command, ...(c.args || [])].join(' ') }));
  });
  box.replaceChildren(
    h('div', { class: 'heading', text: 'MCP servers (Claude Code)' }),
    h('div', { class: 'dim', style: 'margin-bottom:6px', html:
      `Claude Code starts its own copy of every local server for every session. <b>Shared</b> runs one copy behind
       <code>mcp-share</code> for all sessions. <b>Native</b> swaps in the Rust rewrite (pdf-mcp: ~3 MB instead of ~190 MB). ${detected.mcp_share ? `Using ${escH(detected.mcp_share)}.` : '<span class="bad">mcp-share not built: see mcp/README.md.</span>'}
       Remote (URL) servers use no memory here; Claude still has to sign in to them itself.` }),
    h('label', {}, on, ' Give new Claude sessions these servers'), h('br'),
    h('label', {}, strict, ' …and only these (ignore the CLI’s own MCP settings)'),
    h('table', { class: 'mcp' }, h('tr', {}, h('th', { text: 'on' }), h('th', { text: 'shared' }), h('th', { text: 'native' }), h('th', { text: 'name' }), h('th', { text: 'from' }), h('th', { text: 'runs' })), rows));
  saveCfg();
}

function refreshAllEmpty() { for (const t of tabs.values()) if (!t.sid) { fillModes(t); refreshEmpty(t); } }

// ---------------------------------------------------------------- keys
document.addEventListener('keydown', (e) => {
  const mod = e.ctrlKey || e.metaKey;
  const inOverlay = !$('#overlay').hidden;
  if (inOverlay) { if (e.key === 'Escape' && $('#overlay .dialog, #overlay .viewer')) { const dlg = !!$('#overlay .dialog'); closeOverlay(); if (dlg) refreshAllEmpty(); } return; }
  const t = activeTab();
  const k = e.key.toLowerCase();
  // Answer a waiting permission with y / a / n when the message box is empty.
  if (t && t.perms.size && !mod && !e.altKey && ['y', 'a', 'n'].includes(k) && (document.activeElement === t.ui.ta && !t.ui.ta.value)) {
    const decide = [...t.perms.values()][0];
    decide(k === 'y' ? 'allow' : k === 'a' ? 'always' : 'deny');
    e.preventDefault();
    return;
  }
  if (!mod) {
    if (e.key === 'F3' && t && !t.ui.find.hidden) { doFind(t, e.shiftKey ? -1 : 1); e.preventDefault(); }
    else if (e.key === 'F3' && t && !e.shiftKey) { openFind(t); e.preventDefault(); }
    else if (e.key === 'Escape' && t && (t.state === 'running' || t.state === 'waiting')) { interrupt(t); e.preventDefault(); }
    // Shift+F10 / the Menu key: the tab's menu, unless a text field with text in it wants its own (copy, paste).
    else if (e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey && !e.altKey)) {
      const ae = document.activeElement;
      if (ae?.matches?.('input, textarea') && ae.value && ae !== $('#filter')) return;
      keyMenu(); e.preventDefault();
    }
    return;
  }
  const map = {
    k: () => commandPalette(t), t: () => openTab(newTab()), w: () => t && closeTab(t.id), b: toggleSide, o: historyPalette,
    ',': () => settings(), '\\': toggleSplit, '=': () => zoom(1), '+': () => zoom(1), '-': () => zoom(-1),
    f: () => { showSidebar(true); $('#filter').focus(); $('#filter').select(); },
    j: jumpAttention,
  };
  const shiftMap = { p: () => commandPalette(t), y: themePicker, l: flipAppearance, m: moveTab, f10: tabActions, a: () => pickFiles(t),
    t: reopenClosed, c: copyLastReply, f: () => openFind(t) };
  if (e.key === 'Tab') { cycle(e.shiftKey ? -1 : 1); e.preventDefault(); return; }
  if (/^[1-9]$/.test(e.key)) { const p = panes[focusPane]; const id = p.tabs[+e.key - 1]; if (id) { p.active = id; render(); } e.preventDefault(); return; }
  const fn = e.shiftKey ? shiftMap[k] : map[k] || map[e.key];
  if (fn) { fn(); e.preventDefault(); }
});

$('#filter').addEventListener('input', () => { sideSel = -1; renderSide(); });
$('#filter').addEventListener('keydown', (e) => {
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    sideSel = Math.max(0, Math.min(sideItems.length - 1, sideSel + (e.key === 'ArrowDown' ? 1 : -1)));
    renderSide(); reveal($('#side-list .sel')); e.preventDefault();
  } else if (e.key === 'Enter') { (sideItems[Math.max(0, sideSel)])?.open(); e.preventDefault(); }
  else if ((e.key === 'ContextMenu' || (e.key === 'F10' && e.shiftKey)) && sideSel >= 0) { keyMenu(); e.preventDefault(); e.stopPropagation(); }
  else if (e.key === 'Escape') { $('#filter').value = ''; sideSel = -1; renderSide(); activeTab()?.ui.ta.focus(); }
});
document.querySelectorAll('#menubar .menu[data-menu]').forEach((b) => b.addEventListener('click', () => openMenu(b)));
$('#sidebar-toggle').title = 'Toggle sidebar (' + key('Ctrl+B') + ')';
$('#sidebar-toggle').addEventListener('click', toggleSide);
$('#palette-btn').addEventListener('click', () => commandPalette(activeTab()));
$('#st-tabs').addEventListener('click', () => jumpAttention());
$('#palette-btn').textContent = key('Ctrl+K');
// Copy buttons (registered before the link handler: a button never follows a link).
document.addEventListener('click', (e) => {
  const b = e.target.closest?.('.cp');
  if (!b) return;
  e.stopPropagation(); e.preventDefault();
  copyBtn(b);
});
document.addEventListener('click', (e) => {
  const a = e.target.closest('a[href]');
  if (!a) return;
  e.preventDefault();
  let target = a.getAttribute('href');
  const t = [...tabs.values()].find((x) => x.ui.log.contains(a));
  if (target.startsWith('~')) target = expand(target);
  else if (!/^(https?:|mailto:|\/)/.test(target) && t?.cwd) target = expand(t.cwd).replace(/\/$/, '') + '/' + target.replace(/^\.\//, '');
  invoke('open_external', { target }).catch((x) => err(x, t));
});
// Internal drags are pointer drags; a native drag of an app element would come back as a bogus file drop.
document.addEventListener('dragstart', (e) => { if (e.target.closest?.('.tab, .item, .heading, .thumb, .att, .viewer img')) e.preventDefault(); });
// Context menus for tabs, tab strips, sidebar rows and headings; text and fields keep the webview's own.
document.addEventListener('contextmenu', (e) => {
  if (drag?.started) { e.preventDefault(); return; }
  const items = e.target.closest && menuAt(e.target);
  if (!items) return;
  e.preventDefault();
  ctxMenu(items, { x: e.clientX, y: e.clientY });
});
// Coming back to the window: the tabs on show count as read.
addEventListener('focus', () => {
  let any = false;
  for (const p of panes) { const t = tabs.get(p.active); if (t?.unread) { t.unread = false; any = true; } }
  if (any) { renderTabs(); renderSide(); }
});
// Sidebar width: drag the splitter.
$('#splitter').addEventListener('mousedown', (e) => {
  const move = (m) => { cfg.side_width = Math.max(150, Math.min(520, m.clientX)); $('#main').style.setProperty('--side', cfg.side_width + 'px'); };
  const up = () => { removeEventListener('mousemove', move); removeEventListener('mouseup', up); saveCfg(); };
  addEventListener('mousemove', move); addEventListener('mouseup', up); e.preventDefault();
});
matchMedia('(prefers-color-scheme: light)').addEventListener('change', () => applyTheme());

// ---------------------------------------------------------------- start
async function loadHistory() {
  try { history = await invoke('list_history', { limit: 400 }); } catch { history = []; }
  histById = new Map(history.map((i) => [i.native_id, i]));
  renderSide();
}

async function main() {
  try { cfg = { ...DEFAULTS, ...JSON.parse(await invoke('read_config')) }; } catch { /* first run */ }
  if (cfg.model) {
    const key = /^(gpt-|o[0-9]|codex)/i.test(cfg.model) ? 'codex_model' : /^claude|^(opus|sonnet|haiku|fable)/i.test(cfg.model) ? 'claude_model' : cfg.backend + '_model';
    if (!cfg[key]) cfg[key] = cfg.model;
    delete cfg.model;
  }
  // An old or hand-edited config may hold null or the wrong type here.
  if (!cfg.side_folds || typeof cfg.side_folds !== 'object') cfg.side_folds = {};
  if (!cfg.side_titles || typeof cfg.side_titles !== 'object') cfg.side_titles = {};
  if (!Array.isArray(cfg.side_pins)) cfg.side_pins = [];
  if (!Array.isArray(cfg.dir_order)) cfg.dir_order = [];
  if (!cfg.agent_cache || typeof cfg.agent_cache !== 'object' || Array.isArray(cfg.agent_cache)) cfg.agent_cache = {};
  try { userThemes = await invoke('user_themes'); } catch { userThemes = []; }
  try { detected = await invoke('detect'); home.dir = detected.home || ''; } catch { /* browser preview */ }
  applyTheme();
  applyTitlebar();
  $('#main').style.setProperty('--side', cfg.side_width + 'px');
  if (T) {
    await T.event.listen('agent', (e) => onEvent(e.payload));
    // Files dragged in from the desktop (enter/over/drop/leave); paths only, the bytes are read when needed.
    try { T.webview?.getCurrentWebview?.().onDragDropEvent((e) => onFileDrag(e.payload)).catch(() => {}); } catch { /* older bundle */ }
  } else window.__fc = { onEvent, bySid, activeTab, setState, onFileDrag };  // browser preview: lets a test page feed in events
  if (!(await restoreSession())) openTab(newTab());
  stateReady = true;
  saveState();
  addEventListener('beforeunload', () => saveState(true));
  loadHistory();
  const poll = async () => { try { mem = await invoke('mem_stats'); renderStatus(); } catch { /* ignore */ } };
  poll(); setInterval(poll, 3000);
  for (const [id, names] of [['claude-models', ['opus', 'sonnet', 'haiku', 'fable']], ['codex-models', detected.codex_models || []]]) {
    document.body.append(h('datalist', { id }, names.map((value) => h('option', { value }))));
  }
}
main();
