// The device's web page: sign in with the access code, ask questions (answered here, silently),
// record and download, approve MCP servers' tools, edit settings (a form built from /api/schema),
// see status. No build step, no libraries.
'use strict';

const TOKEN_KEY = 'w7c.token';
const $ = (id) => document.getElementById(id);

let token = '';
try { token = localStorage.getItem(TOKEN_KEY) || ''; } catch (e) { /* storage blocked */ }

// The QR code on the device opens /#token=…: keep it, then drop it from the address bar.
{
  const m = location.hash.match(/token=([A-Za-z0-9-]+)/);
  if (m) {
    setToken(m[1]);
    history.replaceState(null, '', location.pathname);
  }
}

function setToken(value) {
  token = value;
  try { value ? localStorage.setItem(TOKEN_KEY, value) : localStorage.removeItem(TOKEN_KEY); } catch (e) { /* ignore */ }
}

function el(tag, attrs = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k.startsWith('on')) node.addEventListener(k.slice(2), v);
    else if (k === 'text') node.textContent = v;
    else if (k in node && typeof v !== 'string') node[k] = v;
    else node.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) if (c != null) node.append(c);
  return node;
}

class SignedOut extends Error {}

async function api(path, { method = 'GET', json } = {}) {
  const headers = { Authorization: 'Bearer ' + token };
  let body;
  if (json !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(json);
  }
  const res = await fetch(path, { method, headers, body });
  if (res.status === 401) {
    signOut("That access code isn't right, or it was replaced. Enter the one on the device.");
    throw new SignedOut();
  }
  const data = await res.json().catch(() => ({}));
  return { status: res.status, ok: res.ok, data };
}

// ---- Sign in and tabs ----

function signOut(message) {
  setToken('');
  for (const s of document.querySelectorAll('.tab')) s.hidden = true;
  $('tabs').hidden = true;
  $('signout').hidden = true;
  $('signin').hidden = false;
  $('signin-error').textContent = message || '';
}

async function signIn() {
  $('signin').hidden = true;
  $('tabs').hidden = false;
  $('signout').hidden = false;
  try {
    const { data } = await api('/api/status');
    $('name').textContent = data.name || 'W7C';
    document.title = data.name || 'W7C';
    show('ask');
  } catch (e) {
    if (!(e instanceof SignedOut)) signOut('The device did not answer: ' + e.message);
  }
}

$('signin-form').addEventListener('submit', (e) => {
  e.preventDefault();
  setToken($('code').value.trim());
  signIn();
});
$('signout').addEventListener('click', () => signOut(''));
for (const b of document.querySelectorAll('#tabs button')) b.addEventListener('click', () => show(b.dataset.tab));

const loaders = { ask: loadAsk, recordings: loadRecordings, tools: loadTools, settings: loadSettings, status: loadStatus };

function show(tab) {
  for (const b of document.querySelectorAll('#tabs button')) b.classList.toggle('on', b.dataset.tab === tab);
  for (const s of document.querySelectorAll('.tab')) s.hidden = s.id !== tab;
  loaders[tab]().catch((e) => { if (!(e instanceof SignedOut)) console.error(e); });
}

// ---- Settings ----

let schema = null;
let doc = null;
/** Self-signed certificates that changed, waiting to be accepted (from the settings document). */
let certificateChanges = [];
let generation = null;
let dirty = false;
/** Fields whose text doesn't parse yet (JSON), by path. */
const pending = new Map();

async function loadSettings() {
  if (!schema) schema = (await api('/api/schema')).data;
  const { data } = await api('/api/settings');
  doc = data.settings;
  generation = data.generation;
  certificateChanges = data.certificate_changes || [];
  dirty = false;
  pending.clear();
  render();
  message('');
}

function message(text, kind) {
  const m = $('save-message');
  m.textContent = text;
  m.className = kind || '';
}

function touched() {
  dirty = true;
  message('Unsaved changes');
}

function render() {
  const form = $('settings-form');
  form.replaceChildren(...certificateChanges.map(certificateNotice), ...schema.sections.map((f) => fieldNode(f, doc, f.key)));
}

/** A provider's server presented a different self-signed certificate: the device refuses it
 *  until it's accepted here. */
function certificateNotice(change) {
  return el('div', { class: 'panel cert-change' },
    el('b', { text: `The server for "${change.provider}" (${change.server}) presented a different certificate` }),
    el('p', { text: 'The device won\'t use it until you accept it. Accept only if you changed or renewed that server\'s certificate; otherwise something else may be answering in its place.' }),
    el('p', { class: 'fingerprint', text: `Trusted: ${change.trusted || 'none'}` }),
    el('p', { class: 'fingerprint', text: `Presented: ${change.presented}` }),
    el('button', {
      type: 'button', text: 'Accept the new certificate',
      onclick: async () => {
        if (dirty) { message('Save or discard your changes first', 'error'); return; }
        const { ok, data } = await api('/api/certificates', { method: 'POST', json: { provider: change.provider } });
        if (!ok) { message(data.error || 'Not accepted', 'error'); return; }
        doc = data.settings;
        generation = data.generation;
        certificateChanges = data.certificate_changes || [];
        render();
        message(`Accepted the new certificate for ${change.provider}`, 'good');
      },
    }));
}

function fieldNode(f, parent, path) {
  if (f.type === 'group') {
    // A heading over fields of the same object (the group has no key of its own).
    const base = path.replace(/\.$/, '');
    return el('fieldset', { class: 'group' }, el('legend', { text: f.label }),
      f.fields.map((c) => fieldNode(c, parent, `${base}.${c.key}`)));
  }
  if (f.type === 'inline') {
    // A nested object shown as part of the surrounding group.
    if (parent[f.key] == null) parent[f.key] = {};
    return el('div', { class: 'inline' },
      f.fields.map((c) => fieldNode(c, parent[f.key], `${path}.${c.key}`)));
  }
  if (f.type === 'object') {
    if (parent[f.key] == null) parent[f.key] = {};
    return el('fieldset', {}, el('legend', { text: f.label }),
      f.fields.map((c) => fieldNode(c, parent[f.key], `${path}.${c.key}`)));
  }
  if (f.type === 'list') return listNode(f, parent, path);
  const control = controlFor(f, parent, path);
  return el('div', { class: 'field', 'data-path': path },
    el('label', { text: f.label }), control,
    f.help ? el('div', { class: 'help', text: f.help }) : null);
}

function listNode(f, parent, path) {
  if (!Array.isArray(parent[f.key])) parent[f.key] = [];
  const items = parent[f.key];
  const box = el('fieldset', {}, el('legend', { text: f.label }),
    f.help ? el('p', { class: 'help', text: f.help }) : null);
  items.forEach((item, i) => {
    box.append(el('div', { class: 'item' },
      el('div', { class: 'item-head' }, el('button', {
        type: 'button', class: 'quiet', text: 'Remove',
        onclick: () => { items.splice(i, 1); touched(); render(); },
      })),
      f.fields.map((c) => fieldNode(c, item, `${path}[${i}].${c.key}`))));
  });
  if (items.length < f.max_items) {
    box.append(el('button', {
      type: 'button', class: 'quiet', text: 'Add',
      onclick: () => {
        const item = {};
        for (const c of f.fields) {
          // A reference starts at the first entry it can name; numbers at their schema's floor
          // when required (a provider's timeout), so a new entry is valid as added.
          if (c.type === 'ref') item[c.key] = c.optional ? null : ((doc[c.source] || [])[0]?.name ?? '');
          else if (c.type === 'int' && !c.optional) item[c.key] = c.key === 'timeout_s' ? 60 : c.min;
          else if (c.type === 'strings') item[c.key] = [];
          else item[c.key] = c.type === 'bool' ? true : c.optional ? null : '';
        }
        items.push(item);
        touched();
        render();
      },
    }));
  }
  if (!items.length) box.append(el('p', { class: 'help', text: 'None.' }));
  return box;
}

function controlFor(f, parent, path) {
  const value = parent[f.key];
  const set = (v) => { parent[f.key] = v; touched(); };
  const blankAs = (s) => (s.trim() === '' && f.optional ? null : s);
  switch (f.type) {
    case 'bool':
      return el('input', { type: 'checkbox', checked: !!value, onchange: (e) => set(e.target.checked) });
    case 'int':
    case 'number':
      return el('div', { class: 'row' },
        el('input', {
          type: 'number', min: f.min, max: f.max, step: f.type === 'int' ? 1 : f.step,
          value: value ?? '', placeholder: f.optional ? 'Not set' : '',
          onchange: (e) => set(e.target.value === '' ? (f.optional ? null : '') : Number(e.target.value)),
        }),
        f.unit ? el('span', { class: 'unit', text: f.unit }) : null);
    case 'readonly':
      // Set by the device (a provider's trusted certificate): shown, posted back as it came.
      return el('div', { class: 'readonly',
        text: value == null ? 'None yet' : value.sha256 ? `${value.sha256} (${value.server})` : JSON.stringify(value) });
    case 'ref': {
      // A name from another list of this document (providers, models): picked from the names
      // there now, so new and renamed entries show up without a reload.
      const select = el('select', { onchange: (e) => set(e.target.value === '' ? null : e.target.value) });
      const fill = () => {
        const names = (doc[f.source] || []).map((entry) => entry.name).filter(Boolean);
        const current = parent[f.key];
        select.replaceChildren(
          f.optional || !names.length ? el('option', { value: '', text: names.length ? 'Not set' : 'Add one below first' }) : null,
          ...names.map((n) => el('option', { value: n, text: n })),
          current && !names.includes(current) ? el('option', { value: current, text: `${current} (not in the list)` }) : null);
        select.value = current ?? '';
      };
      select.addEventListener('focus', fill);
      fill();
      return select;
    }
    case 'choice': {
      const select = el('select', { onchange: (e) => set(e.target.value === '' ? null : e.target.value) },
        f.optional ? el('option', { value: '', text: 'Not set' }) : null,
        f.options.map((o) => el('option', { value: o.value, text: o.label })));
      select.value = value ?? '';
      return select;
    }
    case 'text':
      if (f.suggestions) return suggestedText(f, value, set);
      return el('input', { value: value ?? '', maxlength: f.max, placeholder: f.optional ? 'Not set' : '',
        onchange: (e) => set(blankAs(e.target.value)) });
    case 'textarea':
      return el('textarea', { maxlength: f.max, placeholder: f.optional ? 'Not set' : '', text: value ?? '',
        onchange: (e) => set(blankAs(e.target.value)) });
    case 'secret':
      return secretControl(f, value, set);
    case 'strings':
    case 'json':
      return jsonControl(f, value, set, path);
    default:
      return el('span', { text: JSON.stringify(value) });
  }
}

/** A choice of named values (time zones) or anything typed. */
function suggestedText(f, value, set) {
  const known = f.suggestions.some((s) => s.value === value);
  const input = el('input', { value: value ?? '', maxlength: f.max, hidden: known,
    onchange: (e) => set(e.target.value) });
  const select = el('select', {
    onchange: (e) => {
      if (e.target.value === '\u0000') { input.hidden = false; input.focus(); }
      else { input.hidden = true; input.value = e.target.value; set(e.target.value); }
    },
  }, f.suggestions.map((s) => el('option', { value: s.value, text: s.label })),
  el('option', { value: '\u0000', text: 'Other…' }));
  select.value = known ? value : '\u0000';
  return el('div', {}, select, input);
}

/** Secrets come masked: blank keeps the saved value; "Remove" clears it. */
function secretControl(f, value, set) {
  const saved = value === schema.mask;
  const input = el('input', {
    type: 'password', autocomplete: 'new-password',
    placeholder: saved ? 'Saved; leave blank to keep' : 'Not set',
    onchange: (e) => set(e.target.value === '' ? value : e.target.value),
  });
  if (!saved) return input;
  const remove = el('input', {
    type: 'checkbox',
    onchange: (e) => {
      input.disabled = e.target.checked;
      set(e.target.checked ? '' : (input.value || value));
    },
  });
  return el('div', { class: 'row' }, input, el('label', { class: 'unit' }, remove, ' Remove'));
}

function jsonControl(f, value, set, path) {
  const text = value == null ? '' : JSON.stringify(value, null, 2);
  return el('textarea', {
    text, placeholder: f.type === 'strings' ? '["…"]' : '{ }',
    // Tall enough to show what's in it (up to a point) without scrolling.
    rows: Math.min(Math.max(text.split('\n').length, 2), 12),
    onchange: (e) => {
      const t = e.target.value.trim();
      const field = e.target.closest('.field');
      if (t === '') {
        pending.delete(path);
        field.classList.remove('bad');
        set(f.type === 'strings' ? [] : null);
        return;
      }
      try {
        set(JSON.parse(t));
        pending.delete(path);
        field.classList.remove('bad');
      } catch (err) {
        pending.set(path, 'not valid JSON');
        field.classList.add('bad');
        touched();
      }
    },
  });
}

$('save').addEventListener('click', async () => {
  for (const node of document.querySelectorAll('.field.bad')) node.classList.remove('bad');
  if (pending.size) {
    const [path, why] = pending.entries().next().value;
    mark(path);
    message(`${path}: ${why}`, 'error');
    return;
  }
  $('save').disabled = true;
  try {
    const { ok, status, data } = await api('/api/settings', { method: 'POST', json: { generation, settings: doc } });
    if (ok) {
      doc = data.settings;
      generation = data.generation;
      certificateChanges = data.certificate_changes || [];
      dirty = false;
      render();
      message('Saved', 'good');
    } else {
      if (status === 400 && data.error) mark(data.error.split(':')[0]);
      message(data.error || `Not saved (${status})`, 'error');
    }
  } catch (e) {
    if (!(e instanceof SignedOut)) message('The device did not answer: ' + e.message, 'error');
  } finally {
    $('save').disabled = false;
  }
});

$('reload').addEventListener('click', () => loadSettings());

function mark(path) {
  const node = document.querySelector(`[data-path="${CSS.escape(path)}"]`);
  if (node) {
    node.classList.add('bad');
    node.scrollIntoView({ block: 'center', behavior: 'smooth' });
  }
}

window.addEventListener('beforeunload', (e) => { if (dirty) e.preventDefault(); });

// ---- Ask ----

let conversation = null;
let asking = null; // { job, from, node, text }

/** The Ask picker's last option, which loads the next page of sessions in its place. */
const OLDER = '__older';
/** Where the picker's next page of sessions starts (null: it has them all). */
let askOlder = null;

/** Options for a page of sessions with notes (the device sends only those, newest first). */
const sessionOptions = (list) => list.recordings.map((r) => {
  const m = r.meta || {};
  return el('option', { value: r.id, text: `${m.title || 'Notes'} (${m.started || r.id})` });
});

/** The picker's "Older sessions…" option, while there are more. */
function setAskOlder(select, older) {
  askOlder = older || null;
  const last = select.options[select.options.length - 1];
  if (last && last.value === OLDER) last.remove();
  if (askOlder) select.append(el('option', { value: OLDER, text: 'Older sessions…' }));
}

async function loadAsk() {
  const [{ data: list }, { data: status }] = await Promise.all([api('/api/recordings?notes=1&limit=30'), api('/api/status')]);
  const select = $('ask-context');
  const previous = select.value;
  const live = status.capture && status.capture.meta.kind === 'notes';
  const options = [];
  if (live) options.push(el('option', { value: 'live', text: `The notes being taken now (${status.capture.meta.title || 'untitled'})` }));
  options.push(el('option', { value: 'none', text: 'Nothing in particular' }));
  options.push(...sessionOptions(list));
  select.replaceChildren(...options);
  setAskOlder(select, list.older);
  if ([...select.options].some((o) => o.value === previous && o.value !== OLDER)) select.value = previous;
  select.dataset.chosen = select.value;
}

/** "Older sessions…" picked: the next page goes in before it, and the choice stays as it was. */
async function loadOlderAsk() {
  const select = $('ask-context');
  const keep = select.dataset.chosen || 'none';
  select.value = keep;
  if (!askOlder) return;
  const { data: list } = await api(`/api/recordings?notes=1&limit=30&older_than=${encodeURIComponent(askOlder)}`);
  const last = select.options[select.options.length - 1];
  for (const option of sessionOptions(list)) select.insertBefore(option, last);
  setAskOlder(select, list.older);
  select.value = keep;
}

/** `code`, **bold**, *italic* and [links](https://…) as elements. */
function inline(text) {
  const span = /(`[^`]+`|\*\*[^*]+\*\*|\*[^*\s](?:[^*]*[^*\s])?\*|\[[^\]]+\]\(https?:\/\/[^\s)]+\))/;
  return text.split(span).filter(Boolean).map((part) => {
    if (!span.test(part) || part.match(span)[0] !== part) return part;
    if (part[0] === '`') return el('code', { text: part.slice(1, -1) });
    if (part.startsWith('**')) return el('b', { text: part.slice(2, -2) });
    if (part[0] === '*') return el('i', { text: part.slice(1, -1) });
    const [, label, href] = part.match(/^\[([^\]]+)\]\((.+)\)$/);
    return el('a', { href, target: '_blank', rel: 'noopener noreferrer', text: label });
  });
}

/** A table row's cells: "| a | b |" as ["a", "b"]. */
const cells = (line) => line.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());

/** The assistant's Markdown as elements (never HTML): headings, nested and numbered lists,
 *  fenced code, tables, rules, and paragraphs, with `inline` spans. */
function formatted(text) {
  const blocks = [];
  const item = /^(\s*)(?:[-*+•]|(\d+)[.)])\s+(.*)$/;
  const width = (space) => space.replace(/\t/g, '    ').length;
  let lists = []; // The open lists, outermost first: { indent, ordered, node, last }.
  let p = null;
  let code = null;
  const lines = text.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (code) {
      if (/^\s*```/.test(line)) code = null;
      else code.append((code.textContent ? '\n' : '') + line);
      continue;
    }
    if (!line.trim()) { p = null; continue; }
    const bullet = line.match(item);
    if (bullet) {
      const indent = width(bullet[1]);
      const ordered = bullet[2] !== undefined;
      while (lists.length && lists.at(-1).indent > indent) lists.pop();
      if (lists.length && lists.at(-1).indent === indent && lists.at(-1).ordered !== ordered) lists.pop();
      if (!lists.length || lists.at(-1).indent < indent) {
        const node = el(ordered ? 'ol' : 'ul', ordered && bullet[2] !== '1' ? { start: bullet[2] } : {});
        if (lists.length) lists.at(-1).last.append(node); else blocks.push(node);
        lists.push({ indent, ordered, node, last: null });
      }
      const list = lists.at(-1);
      list.last = el('li', {}, inline(bullet[3]));
      list.node.append(list.last);
      p = null;
      continue;
    }
    // More of the item above: text indented under it.
    if (lists.length && /^\s/.test(line) && width(line.match(/^\s*/)[0]) > lists[0].indent) {
      lists.at(-1).last.append(el('br'), ...inline(line.trim()));
      continue;
    }
    lists = [];
    const heading = line.match(/^\s{0,3}(#{1,6})\s+(.*?)\s*#*\s*$/);
    if (heading) {
      blocks.push(el(`h${Math.min(heading[1].length + 2, 5)}`, {}, inline(heading[2])));
      p = null;
    } else if (/^\s*```/.test(line)) {
      code = el('code');
      blocks.push(el('pre', {}, code));
      p = null;
    } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      blocks.push(el('hr'));
      p = null;
    } else if (/^\s*\|.*\|\s*$/.test(line) && /^\s*\|?[\s:|-]*-[\s:|-]*$/.test(lines[i + 1] || '')) {
      const body = el('tbody');
      blocks.push(el('table', {}, el('thead', {}, el('tr', {}, cells(line).map((c) => el('th', {}, inline(c))))), body));
      for (i += 2; i < lines.length && /^\s*\|/.test(lines[i]); i++) {
        body.append(el('tr', {}, cells(lines[i]).map((c) => el('td', {}, inline(c)))));
      }
      i--;
      p = null;
    } else {
      if (!p) { p = el('p'); blocks.push(p); } else p.append(el('br'));
      p.append(...inline(line.trim()));
    }
  }
  return blocks;
}

function bubble(kind, text) {
  const node = el('div', { class: `bubble ${kind}` }, formatted(text));
  $('ask-log').append(node);
  node.scrollIntoView({ block: 'end', behavior: 'smooth' });
  return node;
}

$('ask-new').addEventListener('click', () => { conversation = null; $('ask-log').replaceChildren(); });
$('ask-context').addEventListener('change', () => {
  const select = $('ask-context');
  if (select.value === OLDER) {
    loadOlderAsk().catch((e) => { if (!(e instanceof SignedOut)) console.error(e); });
    return;
  }
  select.dataset.chosen = select.value;
  conversation = null;
});
$('ask-question').addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); $('ask-form').requestSubmit(); }
});

$('ask-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const question = $('ask-question').value.trim();
  if (!question || asking) return;
  bubble('user', question);
  $('ask-question').value = '';
  const { ok, data } = await api('/api/ask', { method: 'POST', json: {
    question, conversation, context: $('ask-context').value, show_on_device: $('ask-device').checked,
  } });
  if (!ok) { bubble('assistant error', data.error || 'The device did not take the question.'); return; }
  conversation = data.conversation;
  asking = { job: data.job, from: 0, text: '', node: bubble('assistant', '…') };
  $('ask-send').disabled = true;
  $('ask-stop').hidden = false;
  poll();
});

$('ask-stop').addEventListener('click', () => { if (asking) api(`/api/ask/${asking.job}`, { method: 'DELETE' }); });

async function poll() {
  if (!asking) return;
  try {
    const { ok, status, data } = await api(`/api/ask/${asking.job}?from=${asking.from}`);
    if (!ok && status === 404) {
      // Replaced by a question from another browser.
      asking.node.append(el('p', { class: 'error', text: data.error || 'The answer is gone.' }));
      asking = null;
      $('ask-send').disabled = false;
      $('ask-stop').hidden = true;
      return;
    }
    if (ok) {
      asking.text += data.text;
      asking.from += [...data.text].length;
      if (asking.text) asking.node.replaceChildren(...formatted(asking.text));
      if (data.error) asking.node.append(el('p', { class: 'error', text: data.error }));
      if (data.done) {
        if (!asking.text && !data.error) asking.node.replaceChildren(el('p', { text: '(No answer.)' }));
        asking = null;
        $('ask-send').disabled = false;
        $('ask-stop').hidden = true;
        return;
      }
    }
  } catch (e) {
    if (e instanceof SignedOut) { asking = null; return; }
  }
  setTimeout(poll, 300);
}

// ---- Recordings ----

let refreshTimer = null;

const size = (n) => (n >= 1 << 30 ? `${(n / (1 << 30)).toFixed(1)} GB`
  : n >= 1 << 20 ? `${(n / (1 << 20)).toFixed(1)} MB` : `${Math.ceil(n / 1024)} KB`);
const duration = (ms) => {
  const s = Math.round(ms / 1000), h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return h ? `${h} h ${m} min` : m ? `${m} min ${s % 60} s` : `${s} s`;
};
const KIND = { recording: 'Recording', notes: 'Note taking' };
const FILES = [['audio.wav', 'Audio'], ['transcript.txt', 'Transcript'], ['notes.md', 'Notes'], ['notes.json', 'Notes (JSON)']];

/** One recording on the Recordings tab. */
function recordingItem(r) {
  const m = r.meta || {};
  const facts = [m.started || 'Time unknown', m.duration_ms != null && !r.active ? duration(m.duration_ms) : null,
    r.files['audio.wav'] ? size(r.files['audio.wav']) : null,
    m.dropped_ms ? `${Math.round(m.dropped_ms / 1000)} s lost` : null,
    r.active ? 'running' : m.finished === false ? 'interrupted' : null].filter(Boolean);
  return el('div', { class: 'recording' },
    el('h3', { text: m.title || KIND[m.kind] || r.id }),
    el('div', { class: 'meta', text: facts.join(' · ') }),
    el('div', { class: 'actions' },
      FILES.filter(([f]) => r.files[f] != null && !(r.active && f === 'audio.wav')).map(([f, label]) =>
        el('button', { type: 'button', class: 'quiet', text: label, onclick: () => download(r.id, f) })),
      r.active ? null : el('button', {
        type: 'button', class: 'quiet danger', text: 'Delete',
        onclick: async () => {
          if (!confirm(`Delete "${m.title || r.id}" from the card?`)) return;
          const res = await api(`/api/recordings/${r.id}`, { method: 'DELETE' });
          if (!res.ok) alert(res.data.error || 'Not deleted');
          loadRecordings();
        },
      })));
}

/** The button under the list that loads the next page of recordings, while there are more. */
function olderButton(older) {
  if (!older) return [];
  const button = el('button', { type: 'button', class: 'quiet', text: 'Older recordings' });
  button.onclick = async () => {
    button.disabled = true;
    const { data: list } = await api(`/api/recordings?older_than=${encodeURIComponent(older)}`);
    button.replaceWith(...(list.error ? [el('p', { class: 'error', text: `Some recordings may be missing: ${list.error}` })] : []),
      ...list.recordings.map(recordingItem), ...olderButton(list.older));
  };
  return [button];
}

async function loadRecordings() {
  clearTimeout(refreshTimer);
  // The newest page; older ones load from the button under it (and go when this reloads).
  const [{ data: list }, { data: status }] = await Promise.all([api('/api/recordings'), api('/api/status')]);
  const running = status.capture;
  $('capture-running').hidden = !running;
  $('capture-start').hidden = !!running || !list.card;
  if (running) {
    $('capture-what').textContent = `${KIND[running.meta.kind]}${running.meta.title ? ': ' + running.meta.title : ''}`;
    $('capture-time').textContent = `for ${duration(running.running_s * 1000)}` +
      (running.dropped_s ? ` (${running.dropped_s} s lost)` : '');
  }
  $('card').textContent = list.card
    ? `Memory card: ${size(list.free_bytes)} free of ${size(list.total_bytes)} (about ${Math.floor(list.free_bytes / 115e6)} hours of audio).`
    : 'No memory card. Insert a FAT32-formatted microSD card and restart the device.';
  const items = list.recordings.map(recordingItem);
  if (list.error) items.unshift(el('p', { class: 'error', text: `Some recordings may be missing: ${list.error}` }));
  items.push(...olderButton(list.older));
  $('recording-list').replaceChildren(...(items.length ? items : [el('p', { class: 'help', text: 'No recordings yet.' })]));
  if (running && !$('recordings').hidden) refreshTimer = setTimeout(() => loadRecordings().catch(() => {}), 5000);
}

async function download(id, file) {
  const { ok, data } = await api(`/api/recordings/${id}/ticket`, { method: 'POST' });
  if (!ok) { alert(data.error || 'Not available'); return; }
  // A plain link: the browser shows its own progress and can resume.
  const a = el('a', { href: `/dl/${data.ticket}/${file}`, download: `${id}-${file}` });
  document.body.append(a);
  a.click();
  a.remove();
}

$('capture-start').addEventListener('submit', async (e) => {
  e.preventDefault();
  const kind = e.submitter?.dataset.kind || 'recording';
  const { ok, data } = await api('/api/capture', { method: 'POST', json: { action: 'start', kind, title: $('capture-title').value } });
  $('capture-message').textContent = ok ? '' : data.error;
  $('capture-title').value = '';
  loadRecordings();
});

$('capture-stop').addEventListener('click', async () => {
  $('capture-stop').disabled = true;
  const { ok, data } = await api('/api/capture', { method: 'POST', json: { action: 'stop' } });
  $('capture-stop').disabled = false;
  $('capture-message').textContent = ok ? '' : data.error;
  loadRecordings();
});

// ---- Tools (MCP approvals) ----

async function loadTools() {
  loadLive().catch((e) => { if (!(e instanceof SignedOut)) console.error(e); });
  const { data } = await api('/api/mcp');
  const list = $('tools-list');
  if (!data.servers.length) {
    list.replaceChildren(el('p', { class: 'help', text: 'No MCP servers yet. Add one under Settings → MCP servers.' }));
    return;
  }
  list.replaceChildren(...data.servers.map(serverPanel));
}

async function loadLive() {
  const { data } = await api('/api/live');
  const list = $('live-list');
  if (!data.programs.length) {
    list.replaceChildren(el('p', { class: 'help', text: 'None yet.' }));
    return;
  }
  const act = async (p, action) => {
    if (action === 'delete' && !confirm(`Delete the live program "${p.name}"?`)) return;
    const res = await api(`/api/live/${encodeURIComponent(p.id)}`, { method: 'POST', json: { action } });
    if (!res.ok) alert(res.data.error || 'Not done');
    loadLive();
  };
  list.replaceChildren(...data.programs.map((p) => {
    const attention = { chime: 'may play a sound', speak: 'may speak aloud' }[p.attention];
    const facts = [p.schedule, p.placement === 'home' ? 'as the home screen' : 'as a card',
      p.level, attention, p.enabled ? null : 'paused'].filter(Boolean).join(' · ');
    return el('div', { class: 'panel' },
      el('div', { class: 'row' }, el('h3', { text: p.name }), el('span', { class: 'unit', text: facts })),
      el('p', { text: p.purpose }),
      el('p', { class: 'help', text: `Tools: ${p.tools.join(', ') || 'none'} · Hosts: ${p.hosts.join(', ') || 'none'}` }),
      el('p', { class: p.last && p.last.startsWith('failed') ? 'error' : 'help', text: `Last run: ${p.last || 'not yet'}` }),
      el('p', { class: 'help', text: p.usage ? `Tokens today: ${p.usage.today.text} · last 31 days: ${p.usage.kept.text}` : 'Tokens: none counted' }),
      p.needs_permission ? el('p', { class: 'error', text: `Needs permission to use ${p.needs_permission}: ask the assistant to change the program.` }) : null,
      p.log ? el('details', {}, el('summary', { text: 'Run log' }), el('pre', { class: 'log', text: p.log })) : null,
      p.script ? el('details', {}, el('summary', { text: 'Program' }), el('pre', { class: 'log', text: p.script })) : null,
      el('div', { class: 'row tool-actions' },
        el('button', { type: 'button', class: 'quiet', text: 'Run now', onclick: () => act(p, 'run') }),
        el('button', { type: 'button', class: 'quiet', text: p.enabled ? 'Pause' : 'Resume', onclick: () => act(p, p.enabled ? 'pause' : 'resume') }),
        el('button', { type: 'button', class: 'quiet danger', text: 'Delete', onclick: () => act(p, 'delete') })));
  }));
}

/** Signing in to a server that uses OAuth: a device code, or a browser sign-in pasted back. */
function signInBox(server, signedIn) {
  const box = el('div', { class: 'signin-box' });
  const path = `/api/mcp/${encodeURIComponent(server.name)}/oauth`;
  const render = (status) => {
    const pending = status.pending;
    if (status.signed_in && !pending) {
      box.replaceChildren(el('div', { class: 'row' },
        el('span', { class: 'good', text: status.renews ? 'Signed in' : 'Signed in (until the token expires)' }),
        el('button', { type: 'button', class: 'quiet', text: 'Sign out', onclick: async () => {
          await api(path, { method: 'POST', json: { action: 'sign_out' } });
          refresh();
        } })));
      return;
    }
    if (pending && pending.kind === 'device') {
      box.replaceChildren(
        el('p', {}, 'On your phone or computer, open ', el('a', { href: pending.complete || pending.verification_uri, target: '_blank', rel: 'noopener', text: pending.verification_uri }),
          ' and enter ', el('b', { class: 'code', text: pending.user_code }), '.'),
        pending.error ? el('p', { class: 'error', text: pending.error }) : el('p', { class: 'help', text: 'Waiting for you to finish there…' }));
      if (!pending.error) setTimeout(refresh, 3000);
      return;
    }
    box.replaceChildren(el('div', { class: 'row' },
      el('span', { class: 'help', text: 'Not signed in.' }),
      el('button', { type: 'button', text: 'Sign in', onclick: start })));
  };
  const refresh = async () => {
    const { data } = await api(path);
    render(data);
    if (data.signed_in && !data.pending) signedIn();
  };
  const start = async () => {
    box.replaceChildren(el('p', { class: 'help', text: 'Asking the server where to sign in…' }));
    const { ok, data } = await api(path, { method: 'POST', json: { action: 'start' } });
    if (!ok) { box.replaceChildren(el('p', { class: 'error', text: data.error })); return; }
    if (data.kind === 'device') { refresh(); return; }
    const pasted = el('input', { placeholder: 'http://localhost:8765/?state=…&code=…' });
    const message = el('p', { class: 'help' });
    box.replaceChildren(
      el('p', {}, '1. ', el('a', { href: data.url, target: '_blank', rel: 'noopener', text: 'Open the sign-in page' }), ' and allow access.'),
      el('p', { class: 'help', text: `2. Your browser then fails to open ${data.redirect_uri}… — that's expected (register that address with the provider). Copy the whole address from the address bar:` }),
      el('div', { class: 'row' }, pasted, el('button', { type: 'button', text: 'Finish', onclick: async () => {
        const res = await api(path, { method: 'POST', json: { action: 'finish', pasted: pasted.value } });
        if (res.ok) refresh(); else message.textContent = res.data.error;
      } })),
      message);
  };
  render(server.oauth || {});
  return box;
}

function serverPanel(server) {
  const count = el('span', { class: 'unit' });
  const body = el('div');
  const panel = el('div', { class: 'panel' },
    el('div', { class: 'row' }, el('h3', { text: server.name }), count,
      el('button', { type: 'button', class: 'quiet', text: 'Refresh', onclick: () => fill(true) })),
    body);
  const counted = (n) => { count.textContent = `${n} approved${server.enabled ? '' : ' · server disabled'}`; };
  counted(server.approved);
  if (server.auth === 'oauth') panel.insertBefore(signInBox(server, () => fill(true)), body);

  async function fill(refresh) {
    body.replaceChildren(el('p', { class: 'help', text: 'Asking the server for its tools…' }));
    const { ok, data } = await api(`/api/mcp/${encodeURIComponent(server.name)}${refresh ? '?refresh=1' : ''}`);
    if (!ok) {
      body.replaceChildren(el('p', { class: 'error', text: data.error || 'The server did not answer.' }));
      return;
    }
    counted(data.tools.filter((t) => t.state === 'approved').length);
    const boxes = new Map();
    const rows = data.tools.map((t) => {
      const box = el('input', { type: 'checkbox', checked: t.state === 'approved', disabled: !t.usable });
      boxes.set(t.name, box);
      const badges = [
        t.access === 'read' ? 'reads' : 'changes things',
        t.destructive ? 'asks on screen first' : null,
        t.state === 'changed' ? 'changed since you approved it' : null,
        t.state === 'new' ? 'new' : null,
        t.usable ? null : 'name the assistant can’t use',
      ].filter(Boolean);
      return el('label', { class: 'tool' + (t.state === 'changed' ? ' changed' : '') }, box,
        el('div', {},
          el('b', { text: t.title || t.name }), el('span', { class: 'badges', text: ' ' + badges.join(' · ') }),
          t.title ? el('div', { class: 'help', text: t.name }) : null,
          el('div', { class: 'help', text: t.description })));
    });
    const message = el('span', { class: 'help' });
    const done = (res) => {
      message.textContent = res.ok ? 'Saved.' : (res.data.error || 'Not saved');
      if (res.ok) fill(false);
    };
    const save = el('button', {
      type: 'button', text: 'Save approvals',
      onclick: async () => {
        const approve = [], revoke = [];
        for (const t of data.tools) {
          const on = boxes.get(t.name).checked;
          if (on && t.state !== 'approved') approve.push(t.name);
          if (!on && t.state !== 'new') revoke.push(t.name);
        }
        done(await api(`/api/mcp/${encodeURIComponent(server.name)}`, { method: 'POST', json: { approve, revoke } }));
      },
    });
    const all = el('button', {
      type: 'button', class: 'quiet', text: 'Approve all…',
      onclick: async () => {
        const n = data.tools.length, writes = data.tools.filter((t) => t.access === 'write').length;
        if (!confirm(`Approve all ${n} tools of ${server.name}?\n\nThe assistant could then use every one of them; ` +
          `${writes} of them can change things (those that may delete or overwrite still ask on the device's screen).`)) return;
        done(await api(`/api/mcp/${encodeURIComponent(server.name)}`, { method: 'POST', json: { all: true, confirm: n } }));
      },
    });
    const limit = data.tools.length > data.limit
      ? el('p', { class: 'help', text: `At most ${data.limit} tools (from all servers) are offered to the assistant at once; approve the ones you need.` })
      : null;
    body.replaceChildren(...rows, limit, el('div', { class: 'row tool-actions' }, message, all, save));
  }
  fill(false);
  return panel;
}

// ---- Status ----

async function loadStatus() {
  const { data } = await api('/api/status');
  const mb = (n) => `${(n / 1024 / 1024).toFixed(1)} MB`;
  const uptime = (s) => {
    const d = Math.floor(s / 86400), h = Math.floor(s / 3600) % 24, m = Math.floor(s / 60) % 60;
    return (d ? `${d} d ` : '') + `${h} h ${m} min`;
  };
  const rows = [
    ['Name', data.name],
    ['Firmware', data.firmware],
    ['Running for', uptime(data.uptime_s)],
    ['Time', data.time || 'Not set yet'],
    ['Wi-Fi', data.wifi],
    ['Battery', data.battery ? `${data.battery.percent}%${data.battery.charging ? ', charging' : ''}` : 'None'],
    ['Volume', `${data.volume}%`],
    ['Brightness', `${data.brightness}%`],
    ['Free memory', `${Math.round(data.memory.internal_free / 1024)} KB internal, ${mb(data.memory.psram_free)} PSRAM`],
  ];
  for (const problem of data.problems || []) rows.unshift(['Problem', problem]);
  const a = data.audio;
  if (a) {
    const m = a.last_minute;
    rows.push(['Microphone (last minute)', m ? `peak ${m.mic_peak}, rms ${m.mic_rms}, noise floor ${m.noise_floor}, lost audio ${m.overflows}` : 'measuring…']);
    rows.push(['Wake word', `${a.wake_words} since start${a.s_since_wake_word != null ? `, last ${a.s_since_wake_word} s ago` : ''}`]);
    rows.push(['Speech processing', `${a.ms_since_afe_fetch > 2000 ? `STALLED for ${a.ms_since_afe_fetch} ms` : 'running'} · ${a.capture} · echo cancel ${a.aec ? 'on' : 'off'} · voice detect ${a.vad ? 'on' : 'off'}`]);
  }
  if (data.usage && !data.usage.models.length) rows.push(['Tokens used', 'None counted yet: each language model gets a row here after its first answer']);
  for (const m of (data.usage ? data.usage.models : [])) {
    rows.push([`Tokens: ${m.model}, today`, m.today.text]);
    rows.push([`Tokens: ${m.model}, since ${data.usage.since}`, m.kept.text]);
  }
  $('status-table').replaceChildren(...rows.map(([k, v]) => el('tr', {}, el('td', { text: k }), el('td', { text: String(v) }))));
  await loadChats();
}

// Saved chats (Settings → Debugging): every request to the language models and its answer.
async function loadChats() {
  const { data } = await api('/api/chats');
  const files = data.files || [];
  $('chats-help').textContent = data.error ? data.error
    : (data.saving ? 'Saving chats to the memory card.' : 'Not saving chats; turn it on under Settings → Debugging.') +
      ' Each file is JSON lines: what was heard, every request as sent, the replies and the tools\' results.';
  const items = files.map((f) => el('div', { class: 'recording' },
    el('h3', { text: f.name }),
    el('div', { class: 'meta', text: size(f.bytes) }),
    el('div', { class: 'actions' },
      el('button', { type: 'button', class: 'quiet', text: 'Download', onclick: () => downloadChat(f.name) }),
      el('button', {
        type: 'button', class: 'quiet danger', text: 'Delete',
        onclick: async () => {
          if (!confirm(`Delete ${f.name} from the card?`)) return;
          const res = await api(`/api/chats/${f.name}`, { method: 'DELETE' });
          if (!res.ok) alert(res.data.error || 'Not deleted');
          loadChats();
        },
      }))));
  if (files.length > 1) {
    items.push(el('button', {
      type: 'button', class: 'quiet danger', text: `Delete all ${files.length}`,
      onclick: async () => {
        if (!confirm(`Delete all ${files.length} saved chats from the card?`)) return;
        const res = await api('/api/chats', { method: 'DELETE' });
        if (!res.ok) alert(res.data.error || 'Not deleted');
        loadChats();
      },
    }));
  }
  $('chat-list').replaceChildren(...(items.length ? items : [el('p', { class: 'help', text: 'No saved chats.' })]));
}

async function downloadChat(name) {
  // Small files: fetched with the token, then saved from memory.
  const res = await fetch(`/api/chats/${name}`, { headers: { Authorization: 'Bearer ' + token } });
  if (!res.ok) { alert('Not available'); return; }
  const url = URL.createObjectURL(await res.blob());
  const a = el('a', { href: url, download: name });
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10000);
}

// ---- Start ----

if (token) signIn(); else signOut('');
