// feather-code UI. Plain modules, no framework: the webview is the heavy part, so the page itself stays small.
import { BUILTIN } from './themes.js';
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
  backend: 'claude', model: '', permission_mode: 'default', sandbox: 'workspace-write', cwd: '',
  claude_path: '', codex_path: '', acp_command: '', claude_args: '', codex_args: '',
  mcp: {}, mcp_enabled: false, mcp_strict: true, side_width: 250, side_folds: {}, own_titlebar: true,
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
let detected = {};

function newTab(o = {}) {
  const id = `t${++seq}`;
  const t = {
    id, sid: null, backend: o.backend || cfg.backend, cwd: o.cwd || cfg.cwd || home.dir, model: o.model ?? cfg.model,
    mode: o.mode || cfg.permission_mode, resume: o.resume || '', title: o.title || '', state: 'new', nativeId: o.resume || '',
    cost: 0, tokens: { in: 0, out: 0 }, blocks: new Map(), tools: new Map(), perms: new Map(), commands: [], historyPath: o.historyPath || '',
    unread: false, programPath: '',
  };
  buildView(t);
  tabs.set(id, t);
  return t;
}

function backendLabel(b) { return { claude: 'claude', codex: 'codex', acp: 'claw' }[b] || b; }
function tabTitle(t) { return t.title || (t.cwd ? t.cwd.replace(home.dir, '~').split('/').filter(Boolean).pop() || '~' : 'new'); }

function openTab(t, pane = focusPane) {
  for (const p of panes) if (p.tabs.includes(t.id)) { focusPane = panes.indexOf(p); p.active = t.id; render(); return; }
  panes[pane].tabs.push(t.id);
  panes[pane].active = t.id;
  focusPane = pane;
  render();
}

async function closeTab(id) {
  const t = tabs.get(id);
  if (!t) return;
  if (t.sid) invoke('stop_session', { id: t.sid }).catch(() => {});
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
}

const activeTab = () => tabs.get(panes[focusPane]?.active);

// ---------------------------------------------------------------- views
function buildView(t) {
  const log = h('div', { class: 'log', tabindex: '-1' });
  const ta = h('textarea', { rows: 1, spellcheck: 'false', placeholder: 'Message  (Enter sends · Shift+Enter new line · / commands)' });
  const backend = h('select', { class: 'field', title: 'Agent' },
    h('option', { value: 'claude', text: 'Claude Code' }), h('option', { value: 'codex', text: 'Codex' }),
    h('option', { value: 'acp', text: 'OpenClaw (ACP)' }));
  backend.value = t.backend;
  const path = h('input', { class: 'field path', spellcheck: 'false', title: 'Folder: Tab completes', value: t.cwd.replace(home.dir, '~') });
  const model = h('input', { class: 'field model', spellcheck: 'false', placeholder: 'model', list: 'models', value: t.model });
  const mode = h('select', { class: 'field', title: 'Permission mode' });
  const hint = h('span', { class: 'hint' });
  t.ui = { log, ta, backend, path, model, mode, hint,
    view: h('div', { class: 'view' }, log, h('div', { class: 'composer' }, ta, h('div', { class: 'opts' }, backend, path, model, mode, hint))) };
  fillModes(t);
  backend.onchange = () => { t.backend = backend.value; fillModes(t); refreshEmpty(t); renderStatus(); };
  mode.onchange = () => { t.mode = mode.value; if (t.sid) invoke('set_option', { id: t.sid, key: t.backend === 'acp' ? 'mode' : 'permission_mode', value: mode.value }).catch(err); };
  model.onchange = () => { t.model = model.value.trim(); if (t.sid && t.backend === 'claude') invoke('set_option', { id: t.sid, key: 'model', value: t.model || 'default' }).catch(err); };
  path.onchange = () => { t.cwd = expand(path.value.trim()); render(); };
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
  ta.oninput = () => { ta.style.height = 'auto'; ta.style.height = Math.min(ta.scrollHeight + 2, innerHeight * 0.4) + 'px'; };
  ta.onkeydown = (e) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(t); }
    else if (e.key === 'Escape' && (t.state === 'running' || t.state === 'waiting')) { e.preventDefault(); interrupt(t); }
    else if (e.key === 'ArrowUp' && !ta.value && t.lastSent) { e.preventDefault(); ta.value = t.lastSent; }
    else if (e.key === '/' && !ta.value) { setTimeout(() => commandPalette(t), 0); }
  };
  refreshEmpty(t);
}

function fillModes(t) {
  const m = t.ui.mode;
  const opts = t.backend === 'claude'
    ? [['default', 'ask first'], ['acceptEdits', 'accept edits'], ['auto', 'auto'], ['plan', 'plan'], ['bypassPermissions', 'bypass']]
    : t.backend === 'codex'
      ? [['read-only', 'read-only'], ['workspace-write', 'workspace write'], ['danger-full-access', 'full access']]
      : [['', 'agent default']];
  m.replaceChildren(...opts.map(([v, l]) => h('option', { value: v, text: l })));
  const want = t.backend === 'codex' ? (cfg.sandbox || 'workspace-write') : t.mode;
  m.value = opts.some(([v]) => v === want) ? want : opts[0][0];
  t.mode = m.value;
  t.ui.model.disabled = t.backend === 'acp' && !!t.sid;
}

function refreshEmpty(t) {
  if (t.ui.log.childElementCount && !t.ui.log.querySelector('.empty')) return;
  const p = { claude: detected.claude, codex: detected.codex, acp: cfg.acp_command || detected.openclaw }[t.backend];
  t.ui.log.replaceChildren(h('div', { class: 'empty', html:
    `<div>${p ? `<span class="good">●</span> ${escH(p)}` : `<span class="bad">●</span> ${backendLabel(t.backend)} not found: set its path in Settings (<kbd>Ctrl+,</kbd>)`}</div>
     <div>Nothing runs until you send the first message.</div>
     <div><kbd>Ctrl+K</kbd> commands · <kbd>Ctrl+T</kbd> new tab · <kbd>Ctrl+\\</kbd> split · <kbd>Ctrl+B</kbd> sidebar ·
     <kbd>Esc</kbd> interrupt · <kbd>Ctrl+Shift+Y</kbd> theme</div>` }));
}

const escH = (s) => String(s ?? '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
const expand = (p) => p === '~' ? home.dir : p.startsWith('~/') ? home.dir + p.slice(1) : p;

// Thinking and tool calls go into a "work" bubble: one line while folded, saying what is running or what ran.
const WORK = /^(tool|thinking)\b/;
function row(t, cls, label, body, parent) {
  const log = t.ui.log;
  log.querySelector('.empty')?.remove();
  const stick = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
  const r = h('div', { class: `row ${cls}${parent ? ' sub' : ''}` }, h('div', { class: 'lbl', text: label }), body);
  if (WORK.test(cls)) { const g = workGroup(t); g.bb.append(r); r._g = g; updWork(g); } else log.append(r);
  if (stick) log.scrollTop = log.scrollHeight;
  return r;
}

function workGroup(t) {
  const log = t.ui.log;
  if (t.work && log.lastElementChild === t.work.r) return t.work;
  const bb = h('div', { class: 'bb' });
  const g = { bb, verb: h('span', { class: 'verb' }), spin: h('span', { class: 'spin' }), live: h('span', { class: 'live' }), chips: h('span', { class: 'chips' }) };
  const bh = h('div', { class: 'bh', title: 'Show or hide the steps' }, g.verb, g.spin, g.live, g.chips);
  g.bubble = h('div', { class: 'bubble' }, bh, bb);
  bh.onclick = () => g.bubble.classList.toggle('open');
  g.r = h('div', { class: 'row work' }, h('div', { class: 'lbl', text: 'work' }), h('div', { class: 'body' }, g.bubble));
  g.r._g = g;
  log.append(g.r);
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
  g.live.textContent = now ? now.querySelector('.head').textContent.trim()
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
  for (const r of t.ui.log.querySelectorAll('.row.tool.pending')) r.classList.remove('pending');
  for (const r of t.ui.log.querySelectorAll(':scope > .row.work')) { r._g.live.dataset.streaming = ''; updWork(r._g); }
}

// Streaming text: append to the raw text, re-render the block's Markdown at most once a frame.
function textBlock(t, key, kind, text, parent, whole) {
  let b = t.blocks.get(key);
  if (!b) {
    const body = h('div', { class: kind === 'text' ? 'body md' : 'body' });
    const r = row(t, kind, kind === 'text' ? backendLabel(t.backend) : 'think', body, parent);
    if (kind === 'thinking') r.onclick = () => r.classList.toggle('open');
    b = { body, text: '', raf: 0, g: r._g };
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
  switch (ev.kind) {
    case 'init':
      if (ev.native_id) t.nativeId = ev.native_id;
      if (ev.model) t.liveModel = ev.model;
      if (Array.isArray(ev.mcp)) t.mcp = ev.mcp;
      if (Array.isArray(ev.modes?.availableModes) && t.backend === 'acp') {
        t.ui.mode.replaceChildren(...ev.modes.availableModes.map((m) => h('option', { value: m.id, text: m.name || m.id })));
        t.ui.mode.value = ev.modes.currentModeId || '';
      }
      break;
    case 'delta': textBlock(t, ev.key, ev.block, ev.text || '', parent, false); break;
    case 'block': textBlock(t, ev.key, ev.block, ev.text || '', parent, true); break;
    case 'user':
      if (ev.text) row(t, 'user', 'you', h('div', { class: 'body', text: ev.text }));
      if (!t.title && ev.text) t.title = ev.text.slice(0, 60);
      break;
    case 'tool': {
      const name = String(ev.name || 'tool');
      const out = h('div', { class: 'out' });
      const inp = typeof ev.input === 'object' ? JSON.stringify(ev.input, null, 2) : String(ev.input ?? '');
      out.textContent = inp;
      const head = h('div', { class: 'head' }, h('span', { class: 'name', text: name.replace(/^mcp__/, '').replace(/__/g, ':') }), '  ',
        h('span', { class: 'arg', text: toolSummary(name, ev.input) }));
      const r = row(t, 'tool pending', name.startsWith('mcp') ? 'mcp' : 'tool', h('div', {}, head, out), parent);
      head.onclick = () => r.classList.toggle('open');
      t.tools.set(ev.id, { r, out, inp });
      break;
    }
    case 'tool_result': {
      const x = t.tools.get(ev.id);
      if (!x) break;
      x.r.classList.remove('pending');
      if (ev.is_error) x.r.classList.add('err');
      if (x.r._g) updWork(x.r._g);
      const c = String(ev.content ?? '');
      x.out.textContent = x.inp + (c ? '\n────────\n' + (c.length > 60000 ? c.slice(0, 60000) + '\n… (cut)' : c) : '');
      break;
    }
    case 'permission': {
      if (ev.replay) break;
      const what = h('div', { class: 'what', text: `${ev.tool}  ${toolSummary(ev.tool, ev.input)}` });
      const decide = (d) => {
        invoke('respond_permission', { id: t.sid, requestId: ev.request_id, decision: d }).catch(err);
        r.classList.add('done');
        r.querySelector('.lbl').textContent = d === 'deny' ? 'denied' : 'allowed';
        t.perms.delete(ev.request_id);
        setState(t, 'running');
      };
      const acts = h('div', { class: 'acts' },
        h('button', { class: 'btn primary', onclick: () => decide('allow') }, 'Allow', h('kbd', { text: 'y' })),
        h('button', { class: 'btn', onclick: () => decide('always') }, 'Always allow', h('kbd', { text: 'a' })),
        h('button', { class: 'btn', onclick: () => decide('deny') }, 'Deny', h('kbd', { text: 'n' })));
      if (ev.input && typeof ev.input === 'object' && Object.keys(ev.input).length > 1) {
        what.title = JSON.stringify(ev.input, null, 2);
      }
      const r = row(t, 'perm', 'allow?', h('div', {}, what, acts));
      t.perms.set(ev.request_id, decide);
      setState(t, 'waiting');
      notify(t, `${backendLabel(t.backend)} wants to use ${ev.tool}`);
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
    case 'commands': t.commands = ev.commands || []; break;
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
      }
      setState(t, ev.state);
      break;
  }
}

function setState(t, s) {
  t.state = s;
  if (s !== 'running' && s !== 'waiting') settleWork(t);
  if (t !== activeTab() && (s === 'idle' || s === 'waiting')) t.unread = true;
  renderTabs(); renderSide(); renderStatus();
}

function notify(t, msg) {
  if (document.hasFocus() && t === activeTab()) return;
  if ('Notification' in window && Notification.permission === 'granted') new Notification('feather-code', { body: `${tabTitle(t)}: ${msg}` });
}

const err = (e) => { const t = activeTab(); if (t) row(t, 'err', 'error', h('div', { class: 'body', text: String(e) })); };

async function ensureStarted(t) {
  if (t.sid) return true;
  const opts = {
    backend: t.backend, cwd: t.cwd, model: t.backend === 'acp' ? '' : t.model,
    permissionMode: t.backend === 'claude' ? t.mode : '', resume: t.resume || '',
    program: t.backend === 'claude' ? cfg.claude_path : t.backend === 'codex' ? cfg.codex_path : cfg.acp_command,
    extraArgs: splitArgs(t.backend === 'claude' ? cfg.claude_args : t.backend === 'codex' ? cfg.codex_args : ''),
    sandbox: t.backend === 'codex' ? t.mode : '',
    mcpConfig: '', strictMcp: false,
  };
  if (t.backend === 'claude' && cfg.mcp_enabled) {
    try { opts.mcpConfig = await invoke('mcp_write', { servers: cfg.mcp }); opts.strictMcp = !!cfg.mcp_strict; } catch (e) { err(e); }
  }
  // Fields Rust expects in snake_case.
  const o = { backend: opts.backend, cwd: opts.cwd, model: opts.model, permission_mode: opts.permissionMode, resume: opts.resume,
    program: opts.program, extra_args: opts.extraArgs, mcp_config: opts.mcpConfig, strict_mcp: opts.strictMcp, sandbox: opts.sandbox };
  try {
    t.sid = await invoke('start_session', { opts: o });
  } catch (e) { err(e); return false; }
  bySid.set(t.sid, t);
  t.ui.backend.disabled = true;
  t.ui.path.disabled = true;
  fillModes(t);
  return true;
}

const splitArgs = (s) => (s || '').match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g)?.map((a) => a.replace(/^["']|["']$/g, '')) || [];

async function send(t, text) {
  text = (text ?? t.ui.ta.value).trim();
  if (!text) return;
  if (t.backend === 'codex' && t.state === 'running') { err('Codex is still working; wait or press Esc'); return; }
  t.ui.ta.value = ''; t.ui.ta.oninput();
  t.lastSent = text;
  row(t, 'user', 'you', h('div', { class: 'body', text }));
  if (!t.title) t.title = text.slice(0, 60);
  if (!(await ensureStarted(t))) return;
  setState(t, 'running');
  try { await invoke('send_message', { id: t.sid, text }); } catch (e) { err(e); }
  t.ui.log.scrollTop = t.ui.log.scrollHeight;
}

function interrupt(t) {
  if (!t.sid) return;
  invoke('interrupt', { id: t.sid }).catch(err);
  row(t, 'note', '·', h('div', { class: 'body', text: 'interrupted' }));
}

async function openHistory(item) {
  for (const t of tabs.values()) if (t.nativeId === item.native_id) return openTab(t);
  const t = newTab({ backend: item.backend, cwd: item.cwd, resume: item.native_id, title: item.title, historyPath: item.path });
  t.state = 'saved';
  openTab(t);
  const rid = `h${t.id}`;
  bySid.set(rid, t);
  try { await invoke('load_history', { path: item.path, sid: rid }); } catch (e) { err(e); }
  // Replayed events arrive after the call returns; note the end once they are in.
  setTimeout(() => {
    bySid.delete(rid);
    settleWork(t);
    row(t, 'note', '·', h('div', { class: 'body', text: 'saved session: your next message resumes it' }));
    t.ui.log.scrollTop = t.ui.log.scrollHeight;
  }, 400);
}

// ---------------------------------------------------------------- render
function render() {
  const host = $('#panes');
  host.replaceChildren();
  panes.forEach((p, i) => {
    const el = h('div', { class: 'pane' + (i === focusPane ? ' focus' : '') });
    el.addEventListener('mousedown', () => { if (focusPane !== i) { focusPane = i; render(); } }, true);
    const strip = h('div', { class: 'tabs' });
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
  const t = activeTab();
  if (t) { t.unread = false; requestAnimationFrame(() => t.ui.ta.focus()); }
}

function renderTabs() {
  panes.forEach((p, pi) => {
    if (!p.strip) return;
    p.strip.replaceChildren(...p.tabs.map((id) => {
      const t = tabs.get(id);
      return h('div', { class: 'tab' + (id === p.active ? ' active' : ''), title: `${backendLabel(t.backend)} · ${t.cwd}`,
        onclick: () => { p.active = id; focusPane = pi; t.unread = false; render(); },
        onauxclick: (e) => { if (e.button === 1) closeTab(id); } },
      h('span', { class: `dot ${t.unread ? 'waiting' : t.state}` }), h('span', { class: 't', text: tabTitle(t) }),
      h('button', { class: 'x', text: '×', title: 'Close (Ctrl+W)', onclick: (e) => { e.stopPropagation(); closeTab(id); } }));
    }), h('button', { class: 'new', text: '+', title: 'New tab (Ctrl+T)', onclick: () => openTab(newTab(), pi) }));
  });
}

let sideItems = [];
let sideSel = -1;
function renderSide() {
  const q = $('#filter').value.trim().toLowerCase();
  const list = $('#side-list');
  const out = [];
  sideItems = [];
  const match = (s) => !q || s.toLowerCase().includes(q);
  const live = [...tabs.values()].filter((t) => match(tabTitle(t) + ' ' + t.cwd));
  out.push(h('div', { class: 'heading' }, 'Open', h('span', { class: 'n', text: String(live.length) })));
  for (const t of live) {
    const active = activeTab() === t;
    const i = sideItems.push({ open: () => openTab(t) }) - 1;
    out.push(h('div', { class: 'item' + (active ? ' sel' : ''), 'data-i': i, title: t.cwd, onclick: () => openTab(t) },
      h('span', { class: `dot ${t.state}` }), h('span', { class: 't', text: tabTitle(t) }), h('span', { class: 'm', text: backendLabel(t.backend) })));
  }
  const groups = new Map();
  for (const it of history) {
    if (!match((it.title || '') + ' ' + (it.cwd || ''))) continue;
    const k = it.cwd || '(unknown folder)';
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k).push(it);
  }
  for (const [dir, items] of groups) {
    const closed = q ? false : cfg.side_folds[dir] ?? true;
    out.push(h('div', { class: 'heading fold' + (closed ? ' closed' : ''), title: dir,
      onclick: () => { cfg.side_folds[dir] = !closed; saveCfg(); renderSide(); } },
    dir.replace(home.dir, '~').split('/').slice(-2).join('/'), h('span', { class: 'n', text: String(items.length) })));
    if (closed) continue;
    for (const it of items.slice(0, q ? 50 : 25)) {
      const i = sideItems.push({ open: () => openHistory(it) }) - 1;
      out.push(h('div', { class: 'item', 'data-i': i, title: `${it.title}\n${new Date(it.mtime * 1000).toLocaleString()}`, onclick: () => openHistory(it) },
        h('span', { class: 't', text: it.title || it.native_id }), h('span', { class: 'm', text: ago(it.mtime) })));
    }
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
  if (!t) { left.textContent = ''; return; }
  const bits = [backendLabel(t.backend), t.liveModel || t.model || 'default model', t.cwd.replace(home.dir, '~'), t.state];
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
function overlay(el, dim = false) {
  const o = $('#overlay');
  o.className = dim ? 'dim' : '';
  o.replaceChildren(el);
  o.hidden = false;
  o.onmousedown = (e) => { if (e.target === o) closeOverlay(); };
}
function closeOverlay() { const o = $('#overlay'); o.hidden = true; o.replaceChildren(); activeTab()?.ui.ta.focus(); }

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
    list.querySelector('.sel')?.scrollIntoView({ block: 'nearest' });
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
  { t: 'Close tab', k: 'Ctrl+W', g: 'session', run: () => activeTab() && closeTab(activeTab().id) },
  { t: 'Interrupt the agent', k: 'Esc', g: 'session', run: () => activeTab() && interrupt(activeTab()) },
  { t: 'Restart the agent (keeps the conversation)', g: 'session', run: () => restart(activeTab()) },
  { t: 'Open saved session…', k: 'Ctrl+O', g: 'session', run: () => historyPalette() },
  { t: 'Reload saved sessions', g: 'session', run: () => loadHistory() },
  { t: 'Copy session id', g: 'session', run: () => navigator.clipboard.writeText(activeTab()?.nativeId || '') },
  { t: 'Split view', k: 'Ctrl+\\', g: 'view', run: () => toggleSplit() },
  { t: 'Move tab to the other pane', k: 'Ctrl+Shift+M', g: 'view', run: () => moveTab() },
  { t: 'Next tab', k: 'Ctrl+Tab', g: 'view', run: () => cycle(1) },
  { t: 'Previous tab', k: 'Ctrl+Shift+Tab', g: 'view', run: () => cycle(-1) },
  { t: 'Toggle sidebar', k: 'Ctrl+B', g: 'view', run: () => toggleSide() },
  { t: 'Theme…', k: 'Ctrl+Shift+Y', g: 'view', run: () => themePicker() },
  { t: 'Switch light and dark', k: 'Ctrl+Shift+L', g: 'view', run: () => flipAppearance() },
  { t: 'Bigger text', k: 'Ctrl+=', g: 'view', run: () => zoom(1) },
  { t: 'Smaller text', k: 'Ctrl+-', g: 'view', run: () => zoom(-1) },
  { t: 'Expand all tool output', g: 'view', run: () => activeTab()?.ui.log.querySelectorAll('.tool, .bubble').forEach((r) => r.classList.add('open')) },
  { t: 'Collapse all tool output', g: 'view', run: () => activeTab()?.ui.log.querySelectorAll('.tool, .bubble').forEach((r) => r.classList.remove('open')) },
  { t: 'Use the system title bar', g: 'view', run: () => { cfg.own_titlebar = !cfg.own_titlebar; saveCfg(); applyTitlebar(); } },
  { t: 'Settings…', k: 'Ctrl+,', g: 'agent', run: () => settings() },
  { t: 'MCP servers…', g: 'agent', run: () => settings('mcp') },
  { t: 'Switch model…', g: 'agent', run: () => modelPicker() },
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

function modelPicker() {
  const t = activeTab();
  if (!t) return;
  const names = t.backend === 'claude' ? ['default', 'opus', 'sonnet', 'haiku', 'fable', 'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2'] : [];
  palette(names.map((m) => ({ t: m, run: () => { t.ui.model.value = m === 'default' ? '' : m; t.ui.model.onchange(); } })), { placeholder: 'Model' });
}

function flipAppearance() { cfg.appearance = currentSide() === 'dark' ? 'light' : 'dark'; saveCfg(); applyTheme(); }
function zoom(d) { cfg.font_size = Math.max(10, Math.min(20, cfg.font_size + d)); saveCfg(); applyTheme(); }
function toggleSide() { $('#main').classList.toggle('noside'); }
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
  if (!t) return;
  if (panes.length === 1) panes.push({ tabs: [], active: null });
  const from = panes[focusPane], to = panes[1 - focusPane];
  from.tabs.splice(from.tabs.indexOf(t.id), 1);
  from.active = from.tabs[from.tabs.length - 1] || null;
  to.tabs.push(t.id); to.active = t.id;
  focusPane = 1 - focusPane;
  if (!from.tabs.length) { panes.splice(panes.indexOf(from), 1); focusPane = 0; }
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
  t.state = 'stopping';
  await invoke('stop_session', { id: t.sid }).catch(() => {});
  bySid.delete(t.sid);
  t.sid = null; t.resume = t.nativeId;
  row(t, 'note', '·', h('div', { class: 'body', text: 'stopped: the next message starts it again in the same conversation' }));
  setState(t, 'idle');
}

const MENUS = {
  session: ['New tab', 'New Claude Code tab', 'New Codex tab', 'New OpenClaw tab', '-', 'Open saved session…', 'Reload saved sessions', '-',
    'Interrupt the agent', 'Restart the agent (keeps the conversation)', 'Copy session id', '-', 'Close tab'],
  view: ['Split view', 'Move tab to the other pane', 'Toggle sidebar', '-', 'Theme…', 'Switch light and dark', 'Bigger text', 'Smaller text', '-',
    'Expand all tool output', 'Collapse all tool output', '-', 'Use the system title bar'],
  agent: ['Switch model…', 'MCP servers…', 'Turn on notifications', '-', 'Settings…'],
};
function openMenu(btn) {
  const r = btn.getBoundingClientRect();
  const dd = h('div', { class: 'dropdown', style: `left:${r.left}px;top:${r.bottom + 2}px` },
    MENUS[btn.dataset.menu].map((name) => {
      if (name === '-') return h('div', { class: 'sep' });
      const c = COMMANDS.find((x) => x.t === name);
      const label = name === 'Use the system title bar' && !cfg.own_titlebar ? 'Use feather-code’s title bar' : name;
      return h('div', { class: 'opt', onclick: () => { closeOverlay(); btn.classList.remove('open'); c.run(); } },
        h('span', { class: 't', text: label }), c.k ? h('span', { class: 'k', text: key(c.k) }) : null);
    }));
  btn.classList.add('open');
  overlay(dd);
  $('#overlay').onmousedown = (e) => { if (e.target.id === 'overlay') { btn.classList.remove('open'); closeOverlay(); } };
}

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
      f('Default model', 'model', { placeholder: 'the CLI default' }),
      sel('Claude permission mode', 'permission_mode', [['default', 'ask first'], ['acceptEdits', 'accept edits'], ['auto', 'auto'], ['plan', 'plan'], ['bypassPermissions', 'bypass']]),
      sel('Codex sandbox', 'sandbox', [['read-only', 'read-only'], ['workspace-write', 'workspace write'], ['danger-full-access', 'full access']]))),
    h('div', { class: 'sect' }, h('div', { class: 'heading', text: 'Look' }), h('div', { class: 'form' },
      sel('Light or dark', 'appearance', [['system', 'follow the system'], ['dark', 'dark'], ['light', 'light']]),
      titlebarSel(),
      f('Text size (px)', 'font_size', { type: 'number', min: 10, max: 20 }),
      f('Interface font', 'ui_font', { placeholder: 'from the theme' }),
      f('Code font', 'mono_font', { placeholder: 'from the theme' }),
      h('label', { text: 'Themes' }), h('span', { class: 'dim', text: `${detected.config_dir || '~/.config/feather-code'}/themes/*.theme, and feather-fm's own themes folder` }))),
    mcpBox);
  overlay(dlg, true);
  if (focus === 'mcp') mcpBox.scrollIntoView();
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
  if (inOverlay) { if (e.key === 'Escape' && $('#overlay .dialog')) { closeOverlay(); refreshAllEmpty(); } return; }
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
    if (e.key === 'Escape' && t && (t.state === 'running' || t.state === 'waiting')) { interrupt(t); e.preventDefault(); }
    return;
  }
  const map = {
    k: () => commandPalette(t), t: () => openTab(newTab()), w: () => t && closeTab(t.id), b: toggleSide, o: historyPalette,
    ',': () => settings(), '\\': toggleSplit, '=': () => zoom(1), '+': () => zoom(1), '-': () => zoom(-1),
    f: () => { $('#main').classList.remove('noside'); $('#filter').focus(); $('#filter').select(); },
  };
  const shiftMap = { p: () => commandPalette(t), y: themePicker, l: flipAppearance, m: moveTab };
  if (e.key === 'Tab') { cycle(e.shiftKey ? -1 : 1); e.preventDefault(); return; }
  if (/^[1-9]$/.test(e.key)) { const p = panes[focusPane]; const id = p.tabs[+e.key - 1]; if (id) { p.active = id; render(); } e.preventDefault(); return; }
  const fn = e.shiftKey ? shiftMap[k] : map[k] || map[e.key];
  if (fn) { fn(); e.preventDefault(); }
});

$('#filter').addEventListener('input', () => { sideSel = -1; renderSide(); });
$('#filter').addEventListener('keydown', (e) => {
  if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
    sideSel = Math.max(0, Math.min(sideItems.length - 1, sideSel + (e.key === 'ArrowDown' ? 1 : -1)));
    renderSide(); $('#side-list .sel')?.scrollIntoView({ block: 'nearest' }); e.preventDefault();
  } else if (e.key === 'Enter') { (sideItems[Math.max(0, sideSel)])?.open(); e.preventDefault(); }
  else if (e.key === 'Escape') { $('#filter').value = ''; sideSel = -1; renderSide(); activeTab()?.ui.ta.focus(); }
});
document.querySelectorAll('#menubar .menu[data-menu]').forEach((b) => b.addEventListener('click', () => openMenu(b)));
$('#palette-btn').addEventListener('click', () => commandPalette(activeTab()));
$('#palette-btn').textContent = key('Ctrl+K');
document.addEventListener('click', (e) => {
  const a = e.target.closest('a[href]');
  if (!a) return;
  e.preventDefault();
  invoke('open_external', { target: a.getAttribute('href') }).catch(err);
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
  renderSide();
}

async function main() {
  try { cfg = { ...DEFAULTS, ...JSON.parse(await invoke('read_config')) }; } catch { /* first run */ }
  try { userThemes = await invoke('user_themes'); } catch { userThemes = []; }
  try { detected = await invoke('detect'); home.dir = detected.home || ''; } catch { /* browser preview */ }
  applyTheme();
  applyTitlebar();
  $('#main').style.setProperty('--side', cfg.side_width + 'px');
  if (T) await T.event.listen('agent', (e) => onEvent(e.payload));
  else window.__fc = { onEvent, bySid, activeTab, setState };  // browser preview: lets a test page feed in events
  openTab(newTab());
  loadHistory();
  const poll = async () => { try { mem = await invoke('mem_stats'); renderStatus(); } catch { /* ignore */ } };
  poll(); setInterval(poll, 3000);
  const dl = h('datalist', { id: 'models' }, ['opus', 'sonnet', 'haiku', 'fable', 'claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2', 'gpt-5.2-codex'].map((m) => h('option', { value: m })));
  document.body.append(dl);
}
main();
