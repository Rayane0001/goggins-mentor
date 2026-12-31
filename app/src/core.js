// Shared helpers: the daemon bridge, DOM helpers and the Markdown renderer.
export const DEFAULT_URL = 'http://127.0.0.1:7717';
export const URL_KEY = 'goggins.serverUrl';
export const TOKEN_KEY = 'goggins.apiToken';
export const $ = (id) => document.getElementById(id);
export const invoke = (cmd, args) => window.__TAURI__.core.invoke(cmd, args);
export const el = (tag, cls, text) => {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined) node.textContent = text;
  return node;
};

const SVG = 'http://www.w3.org/2000/svg';
/** One of the line icons declared at the top of index.html. */
export function icon(name) {
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('class', 'icon');
  svg.setAttribute('aria-hidden', 'true');
  svg.append(document.createElementNS(SVG, 'use'));
  svg.firstChild.setAttribute('href', `#i-${name}`);
  return svg;
}

// ── Settings and the daemon ───────────────────────────────────────

export const settings = () => ({
  serverUrl: localStorage.getItem(URL_KEY) || DEFAULT_URL,
  token: localStorage.getItem(TOKEN_KEY) || '',
});

/** One call to the daemon through the Rust side, which checks the address. */
export async function api(method, path, body = null, key = null) {
  const { serverUrl, token } = settings();
  // A request sent with an earlier pairing says nothing about the current one.
  const current = () => settings().serverUrl === serverUrl && settings().token === token;
  try {
    const result = await invoke('daemon_request', {
      serverUrl, token, method, path, body,
      idempotencyKey: method === 'POST' ? key || crypto.randomUUID() : null,
    });
    if (current()) pairingFailed(null);
    return result;
  } catch (err) {
    const error = Object.assign(new Error(err?.message || String(err)), { kind: err?.kind, status: err?.status });
    if (current()) pairingFailed(error);
    throw error;
  }
}

// ── Pairing banner ────────────────────────────────────────────────

const NO_KEY = 'This device is not paired yet. Run "goggins token" on your computer and paste its output in Settings.';
// Failures that mean the pairing itself is wrong, not one request.
export const PAIRING_KINDS = ['missing_config', 'unauthorized', 'unreachable', 'invalid_url'];
let pairingError = null;

function pairingFailed(err) {
  if (err && !PAIRING_KINDS.includes(err.kind)) return;
  pairingError = err?.message ?? null;
  showBanner();
}

/** Show the banner while there is no key or the last request failed on the pairing; true when a key is set. */
export function showBanner() {
  const text = !settings().token ? NO_KEY : pairingError;
  $('setup-banner').hidden = !text;
  if (text) $('setup-text').textContent = text;
  $('setup-banner').dataset.state = settings().token ? 'error' : 'empty';
  document.body.toggleAttribute('data-unpaired', !settings().token);
  return Boolean(settings().token);
}

/** The gate before an action the person asked for (Send, Refresh, Mic): when it fails, the banner says why with a stroke. */
export function updateBanner() {
  if (showBanner()) return true;
  setState($('setup-banner'), 'error');
  $('setup-banner').querySelector('button').focus();
  return false;
}

/** Keep a pairing; `error` is why it could not be tried yet. */
export function pair(serverUrl, token, error = null, source = 'manual') {
  localStorage.setItem(URL_KEY, serverUrl);
  localStorage.setItem(TOKEN_KEY, token);
  localStorage.setItem('goggins.source', source);
  pairingError = error;
  showBanner();
}

export function setStatus(state, label) {
  const s = $('agent-status');
  if (state) s.setAttribute('data-state', state);
  else s.removeAttribute('data-state');
  s.textContent = label;
  document.dispatchEvent(new Event('statuschange'));
}

/** Set a block's state; a settled one lands as a stroke of its rule. */
export function setState(node, state) {
  if (state) node.dataset.state = state; else delete node.dataset.state;
  delete node.dataset.fresh;
  if (['thinking', 'empty'].includes(state)) return;
  void node.offsetWidth;
  node.dataset.fresh = '';
  node.addEventListener('animationend', function end(e) {
    if (e.target !== node || e.animationName !== 'm-stroke') return;
    delete node.dataset.fresh; node.removeEventListener('animationend', end);
  });
}

// ── Rendering untrusted text ──────────────────────────────────────

/** A web address opens in the browser, never inside the app. */
function link(text, href) {
  const a = el('a', '', text);
  a.href = href;
  a.rel = 'noreferrer';
  a.addEventListener('click', (event) => {
    event.preventDefault();
    if (window.GogginsAndroid?.openUrl) window.GogginsAndroid.openUrl(href);
    else invoke('open_url', { url: href }).catch((err) => setStatus('error', `Could not open the link: ${err}`));
  });
  return a;
}

const LINK = /^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)$/;

/** Inline **bold**, *emphasis*, `code` and web links, built as DOM nodes so nothing is parsed as HTML. */
export function inline(parent, text) {
  for (const part of text.split(/(`[^`]+`|\[[^\]]+\]\(https?:\/\/[^\s)]+\)|https?:\/\/[^\s<>)\]*`]*[^\s<>)\]*`.,;:!?'"]|\*\*[^*]+\*\*|\*[^*\s](?:[^*]*[^*\s])?\*)/)) {
    const named = part.match(LINK);
    if (named || /^https?:\/\//.test(part)) {
      parent.append(named ? link(named[1], named[2]) : link(part, part));
      continue;
    }
    if (part.startsWith('**') && part.endsWith('**') && part.length > 4) parent.append(el('strong', '', part.slice(2, -2)));
    else if (part.startsWith('`') && part.endsWith('`') && part.length > 2) parent.append(el('code', '', part.slice(1, -1)));
    else if (part.startsWith('*') && part.endsWith('*') && part.length > 2) parent.append(el('em', '', part.slice(1, -1)));
    else if (part) parent.append(part);
  }
}

const cells = (row) => row.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());

/** Code in a box that scrolls, with a button to copy it. */
function codeBlock(text) {
  const box = el('div', 'code');
  const pre = el('pre');
  pre.append(el('code', '', text));
  const copy = el('button', 'm-btn m-btn--quiet m-btn--small code-copy', 'Copy');
  copy.type = 'button';
  copy.setAttribute('aria-label', 'Copy code');
  copy.addEventListener('click', async () => {
    const ok = await navigator.clipboard.writeText(text).then(() => true, () => false);
    copy.textContent = ok ? 'Copied' : 'Copy failed';
    setTimeout(() => (copy.textContent = 'Copy'), 1500);
  });
  box.append(pre, copy);
  return box;
}

/** Markdown (headings, lists, tables, quotes, rules, fenced code, paragraphs), after learn-app's renderer, as text nodes. */
export function renderText(container, text) {
  container.textContent = '';
  let block = null;
  // The lists open around the current line, outermost first, with their indents.
  let lists = [];
  const lines = String(text ?? '').replace(/\r\n?/g, '\n').split('\n');
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = line.match(/^\s*(`{3,}|~{3,})/);
    const heading = line.match(/^(#{1,6})\s+(.*)$/);
    const item = line.match(/^(\s*)(?:([-*+])|\d+[.)])\s+(.*)$/);
    if (line.trim() && !item) lists = [];
    if (fence) {
      const body = [];
      for (i++; i < lines.length && !lines[i].trim().startsWith(fence[1]); i++) body.push(lines[i]);
      container.append(codeBlock(body.join('\n')));
      block = null;
    } else if (!line.trim()) {
      block = null;
    } else if (heading) {
      const h = el(heading[1].length === 1 ? 'h3' : 'h4');
      inline(h, heading[2]);
      container.append(h);
      block = null;
    } else if (line.includes('|') && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)+\|?\s*$/.test(lines[i + 1] ?? '')) {
      const table = el('table');
      const addRow = (text, tag) => {
        const tr = el('tr');
        for (const c of cells(text)) inline(tr.appendChild(el(tag)), c);
        table.append(tr);
      };
      addRow(line, 'th');
      for (i += 2; i < lines.length && lines[i].includes('|'); i++) addRow(lines[i], 'td');
      i -= 1;
      // The scroller keeps a wide table from widening the thread.
      const scroller = el('div', 'table-scroll');
      scroller.append(table);
      container.append(scroller);
      block = null;
    } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      container.append(el('hr'));
      block = null;
    } else if (item) {
      const tag = item[2] ? 'UL' : 'OL';
      const indent = item[1].length;
      while (lists.length > 1 && indent < lists.at(-1).indent) lists.pop();
      if (!lists.length || indent > lists.at(-1).indent + 1 || lists.at(-1).list.tagName !== tag) {
        const deeper = lists.length && indent > lists.at(-1).indent + 1;
        if (!deeper) lists.pop();
        const list = el(tag.toLowerCase());
        (lists.at(-1)?.list.lastElementChild ?? container).append(list);
        lists.push({ list, indent });
      }
      const li = el('li');
      inline(li, item[3]);
      lists.at(-1).list.append(li);
      block = null;
    } else if (line.startsWith('>')) {
      if (block?.tagName !== 'BLOCKQUOTE') container.append((block = el('blockquote')));
      else block.append(el('br'));
      inline(block, line.replace(/^>\s?/, ''));
    } else {
      if (block?.tagName !== 'P') container.append((block = el('p')));
      else block.append(el('br'));
      inline(block, line);
    }
  }
  if (!container.childNodes.length) container.append(el('p', 'm-muted', 'Empty.'));
}

export const showError = (container, err) => {
  container.textContent = '';
  const block = el('div', 'm-block');
  block.dataset.state = 'error';
  block.append(el('p', '', err.message));
  container.append(block);
};

export const when = (ts) => new Date(ts * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });

/** 28 December, with the year when it is not this one; `iso` is YYYY-MM-DD. */
export const dayName = (iso) => new Date(`${iso}T00:00`).toLocaleDateString([], { day: 'numeric', month: 'long', ...(iso.slice(0, 4) === String(new Date().getFullYear()) ? {} : { year: 'numeric' }) });

/** A labelled select; `options` are [value, text] or [group label, [[value, text]…]]. A saved value the options
 * no longer list stays visible so it is never silently swapped. */
export function selectField(id, label, value, options, onChange) {
  const field = el('div', 'm-field');
  const select = el('select', 'm-input');
  select.id = id;
  const add = (parent, [v, text]) => parent.append(Object.assign(el('option', '', text), { value: v, selected: v === value }));
  if (!options.flatMap(([v, t]) => (Array.isArray(t) ? t : [[v]])).some(([v]) => v === value)) add(select, [value, value]);
  for (const [v, text] of options) {
    if (!Array.isArray(text)) {
      add(select, [v, text]);
      continue;
    }
    const group = Object.assign(el('optgroup'), { label: v });
    text.forEach((o) => add(group, o));
    select.append(group);
  }
  select.addEventListener('change', () => onChange(select.value));
  const caption = el('label', '', label);
  caption.htmlFor = id;
  field.append(caption, select);
  return field;
}

// ── Engines ───────────────────────────────────────────────────────

// Sort order for known effort names; any new CLI effort name stays supported and sorts after known ones.
const EFFORT_ORDER = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
const EFFORT_RANK = (e) => { const i = EFFORT_ORDER.indexOf(e); return i < 0 ? EFFORT_ORDER.length : i; };
const LABEL_TAG = /\s*\(([^()]+)\)$/;
const KNOWN_VARIANT = new RegExp(`^(.+)-(${EFFORT_ORDER.join('|')})$`);

function parseSuffixVariant(id, label) {
  const m = label.match(LABEL_TAG);
  if (m) {
    const tag = m[1].trim().toLowerCase();
    const suffix = `-${tag}`;
    if (id.toLowerCase().endsWith(suffix) && id.length > suffix.length) {
      return { base: id.slice(0, -suffix.length), tag, baseLabel: label.replace(LABEL_TAG, '').trim() };
    }
  }
  const kv = id.match(KNOWN_VARIANT);
  if (kv) return { base: kv[1], tag: kv[2], baseLabel: label.replace(LABEL_TAG, '').trim() };
  return null;
}

/** A subscription's models as {id, label, efforts, variantIds}; folds effort-suffix variants dynamically. */
export function modelsOf(sub) {
  const hasPerModel = sub.model_efforts && Object.keys(sub.model_efforts).length > 0;
  if (hasPerModel || sub.efforts?.length) {
    return sub.models.map((id) => {
      const rawEfforts = hasPerModel && Object.hasOwn(sub.model_efforts, id)
        ? sub.model_efforts[id]
        : (sub.efforts ?? []);
      const efforts = [...rawEfforts].sort((a, b) => EFFORT_RANK(a) - EFFORT_RANK(b));
      return { id, label: sub.labels?.[id] ?? id, efforts, variantIds: null };
    });
  }
  const parsed = sub.models.map((id) => {
    const label = sub.labels?.[id] ?? id;
    return { id, label, v: parseSuffixVariant(id, label) };
  });
  const effortBases = new Set(
    parsed.filter((p) => p.v && EFFORT_ORDER.includes(p.v.tag)).map((p) => p.v.base),
  );
  const models = new Map();
  for (const p of parsed) {
    if (p.v && effortBases.has(p.v.base)) {
      const { base, tag, baseLabel } = p.v;
      if (!models.has(base)) models.set(base, { id: base, label: baseLabel || base, efforts: [], variantIds: {} });
      const entry = models.get(base);
      if (!entry.efforts.includes(tag)) entry.efforts.push(tag);
      entry.variantIds[tag] = p.id;
    } else {
      models.set(p.id, { id: p.id, label: p.label, efforts: [], variantIds: null });
    }
  }
  for (const m of models.values()) m.efforts.sort((a, b) => EFFORT_RANK(a) - EFFORT_RANK(b));
  return [...models.values()];
}

export const effortLabel = (e) => (e === 'xhigh' ? 'Extra high' : e[0].toUpperCase() + e.slice(1));

/** An engine's model and effort, however its subscription spells them. */
export function splitEngine({ model, effort }, sub = null) {
  if (!effort && sub) {
    for (const m of modelsOf(sub)) {
      if (!m.variantIds) continue;
      const hit = Object.entries(m.variantIds).find(([, rawId]) => rawId === model);
      if (hit) return { model: m.id, effort: hit[0] };
    }
  }
  const variant = !effort && model.match(KNOWN_VARIANT);
  return variant ? { model: variant[1], effort: variant[2] } : { model, effort };
}

/** The engine the daemon stores for a model and effort; `effort` falls back to high, else the model's first. */
export function joinEngine(sub, model, effort) {
  const entry = modelsOf(sub).find((m) => m.id === model);
  const efforts = entry?.efforts ?? [];
  const e = efforts.includes(effort) ? effort : efforts.includes('high') ? 'high' : efforts[0];
  if (entry?.variantIds) return { subscription: sub.id, model: (e && entry.variantIds[e]) || model };
  if (e) return { subscription: sub.id, model, effort: e };
  return { subscription: sub.id, model };
}

/** A small button that asks once more before `onConfirm`: the first press arms it for four seconds. */
export function confirmButton(text, confirmText, onConfirm) {
  const btn = el('button', 'm-btn m-btn--quiet m-btn--small', text);
  btn.type = 'button';
  let timer = 0;
  const reset = () => { clearTimeout(timer); btn.textContent = text; btn.classList.remove('m-btn--danger'); };
  btn.addEventListener('click', () => {
    if (btn.textContent === text) {
      btn.textContent = confirmText;
      btn.classList.add('m-btn--danger');
      timer = setTimeout(reset, 4000);
      return;
    }
    reset();
    onConfirm(btn);
  });
  return btn;
}
