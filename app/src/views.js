import { $, api, confirmButton, dayName, effortLabel, el, joinEngine, modelsOf, renderText, selectField, showError, splitEngine } from './core.js';
import { dropBack, pushBack, refreshCurrent, screen, showView } from './nav.js';
import { workView } from './work.js';

// ── Activity ──────────────────────────────────────────────────────

const TITLES = {
  'coordinator started': 'Started',
  'coordinator answered': 'Answered you',
  'coordinator failed': 'Could not answer',
  'memory removed': 'Removed from memory',
  'screen looked': 'Looked at your screen',
  'show ready': 'Morning show ready',
  'show failed': 'Morning show failed',
  'user settings': 'You changed the settings',
  'user capture': 'You captured a note',
  'user kept': 'You kept a commitment',
  'user reopened': 'You reopened a commitment',
};
const FAILED = ['failed', 'rollback', 'refused_gate_edit'];
const CHANGED = ['committed', 'undo', 'removed', 'deployed', 'skill_built', 'settings', 'capture', 'kept', 'reopened'];

const WORKED = ['answered', 'failed', 'committed'];

const capital = (text) => text.charAt(0).toUpperCase() + text.slice(1);
const listed = new Intl.ListFormat('en');
const isoDay = (ts) => new Date(ts * 1000).toLocaleDateString('sv');

/** Activity entries on the road, newest first and grouped by day, at most `limit` rows; a change not yet undone gets Undo, which asks twice. */
export function renderActivity(container, entries, limit = Infinity) {
  container.textContent = '';
  const undone = new Set(entries.filter((a) => a.action === 'undo').map((a) => a.detail));
  const by = (action) => new Map(entries.filter((a) => a.action === action && a.detail).map((a) => [a.task_id, a.detail]));
  const files = by('changed');
  const asked = by('started');
  const ended = new Set(entries.filter((a) => a.actor === 'coordinator' && a.action !== 'started').map((a) => a.task_id));
  const request = (a) => {
    const text = asked.get(a.task_id);
    return text && `“${text.length > 60 ? `${text.slice(0, 59)}…` : text}”`;
  };
  const changed = new Map(entries.filter((a) => a.action === 'committed')
    .map((a) => [a.detail, listed.format((files.get(a.task_id) ?? 'memory').split(', ').map((f) => fileName(f)))]));
  // The files are part of their commit's row; a request that ended is told once, by its change or else its answer.
  const rows = entries.filter((a) => a.action !== 'changed' && !(a.action === 'started' && a.task_id && ended.has(a.task_id))).reverse().slice(0, limit);
  const today = isoDay(Date.now() / 1000);
  const yesterday = isoDay(new Date().setDate(new Date().getDate() - 1) / 1000);
  // A request's steps unfold once, from its newest row.
  const told = new Set();
  let day = null;
  let road = null;
  for (const a of rows) {
    const date = isoDay(a.ts);
    if (date !== day) {
      day = date;
      road = el('ul', 'road');
      container.append(el('h3', 'm-caption', date === today ? 'Today' : date === yesterday ? 'Yesterday' : dayName(date)), road);
    }
    const [title, note] = a.action === 'committed' ? [`Changed ${changed.get(a.detail)}`, request(a) && `For ${request(a)}`]
      : a.action === 'undo' ? [`You undid the change to ${changed.get(a.detail) ?? 'memory'}`]
      : [TITLES[`${a.actor} ${a.action}`] ?? capital(`${a.actor} ${a.action.replaceAll('_', ' ')}`), [a.action !== 'started' && !files.has(a.task_id) && request(a), a.detail].filter(Boolean).join(', ')];
    const li = el('li');
    const isUndone = a.action === 'committed' && undone.has(a.detail);
    if (FAILED.includes(a.action)) li.dataset.state = 'failed';
    else if (CHANGED.includes(a.action) && !isUndone) li.dataset.state = 'done';
    const time = el('time', '', new Date(a.ts * 1000).toLocaleTimeString([], { timeStyle: 'short' }));
    const small = el('p', 'm-hint', note ? `${note}, ` : '');
    small.append(time);
    const body = el('div');
    body.append(el('p', 'act', title), small);
    if (a.task_id && WORKED.includes(a.action) && !told.has(a.task_id)) {
      told.add(a.task_id);
      const work = workView(() => a.task_id);
      work.settle('What it did');
      body.append(work.node);
    }
    li.append(body);
    if (isUndone) li.setAttribute('data-undone', '');
    else if (a.action === 'committed') li.append(undoButton(a.detail, li));
    road.append(li);
  }
  if (!rows.length) container.append(el('p', 'm-muted', 'Nothing yet.'));
}

function undoButton(commit, li) {
  const btn = confirmButton('Undo', 'Confirm undo', async () => {
    btn.disabled = true;
    try {
      await api('POST', `/undo/${encodeURIComponent(commit)}`);
      refreshCurrent();
    } catch (err) {
      btn.disabled = false;
      li.append(el('span', 'm-error', err.message));
    }
  });
  // A new press clears the last refusal.
  btn.addEventListener('click', () => li.querySelector('.m-error')?.remove(), { capture: true });
  return btn;
}

async function loadActivity() {
  try {
    renderActivity($('activity-log'), await api('GET', '/activity'));
  } catch (err) {
    showError($('activity-log'), err);
  }
}

// ── Memory files ──────────────────────────────────────────────────

const words = (text) => capital(text.replace(/[-_]+/g, ' '));

/** A memory path as a name to read; a daily file is its date, named with its folder unless `inFolder`. */
export function fileName(path, inFolder = false) {
  const folders = path.replace(/\.\w+$/, '').split('/');
  const base = folders.pop();
  const [, date, rest] = base.match(/^(\d{4}-\d\d-\d\d)-?(.*)$/) ?? [];
  if (date && !rest) return inFolder || !folders.length ? dayName(date) : `${words(folders.at(-1))} (${dayName(date)})`;
  const name = words(rest || base);
  return folders[0] === 'people' ? name.replace(/(?<= )./g, (c) => c.toUpperCase()) : name;
}

// ── Memory files as text ──────────────────────────────────────────

/** A memory file as Markdown; `[[path]]` and `[[path|label]]` become links that open that file in Memory. */
export async function loadFile(container, path, { title = false } = {}) {
  try {
    let text = await api('GET', `/memory/${path}`);
    // The card already names the file: a leading title would say it twice.
    if (!title) text = text.replace(/^\s*#\s[^\n]*\n?/, '');
    renderText(container, text);
    linkWiki(container);
  } catch (err) {
    showError(container, err);
  }
}

export function linkWiki(container) {
  const walker = document.createTreeWalker(container, NodeFilter.SHOW_TEXT);
  const nodes = [];
  while (walker.nextNode()) if (!walker.currentNode.parentElement.closest('code, pre')) nodes.push(walker.currentNode);
  for (const node of nodes) {
    const parts = node.data.split(/\[\[([^\]|]+)(?:\|([^\]]+))?\]\]/);
    if (parts.length === 1) continue;
    const frag = document.createDocumentFragment();
    for (let i = 0; i < parts.length; i += 3) {
      if (parts[i]) frag.append(parts[i]);
      if (i + 1 >= parts.length) break;
      const target = parts[i + 1].trim();
      const a = el('a', 'wiki', (parts[i + 2] ?? target).trim());
      a.href = '#';
      a.addEventListener('click', (e) => { e.preventDefault(); openWiki(target); });
      frag.append(a);
    }
    node.replaceWith(frag);
  }
}

/** Open the memory file a wiki-link names: its path, with or without .md, or its bare name. */
export async function openWiki(target) {
  await showView('memory');
  const name = target.split('#')[0].trim().toLowerCase().replace(/\.md$/, '');
  const buttons = [...$('memory-list').querySelectorAll('button[data-path]')];
  const hit = buttons.find((b) => b.dataset.path.toLowerCase().replace(/\.md$/, '') === name)
    || buttons.find((b) => b.dataset.path.toLowerCase().replace(/\.md$/, '').split('/').pop() === name.split('/').pop());
  if (hit) return openMemoryFile(hit.dataset.path, hit);
  showFile(target);
  showError($('memory-file').lastChild, new Error(`No memory file is called ${target} yet.`));
}

// ── Memory ────────────────────────────────────────────────────────

/** Show a file's box; on a phone it replaces the list, and Back (or All files) returns to it. */
function showFile(path) {
  const box = $('memory-file');
  const back = el('button', 'm-btn m-btn--small memory-back', 'All files');
  back.type = 'button';
  back.addEventListener('click', () => history.back());
  const body = el('div', 'm-prose');
  box.replaceChildren(back, el('h2', '', fileName(path)), el('p', 'm-hint', path), body);
  if (!$('view-memory').querySelector('.memory').hasAttribute('data-reading')) pushBack(closeMemoryFile);
  $('view-memory').querySelector('.memory').setAttribute('data-reading', '');
  box.scrollTop = 0;
  return body;
}

/** Back to the list of files, on a phone the only thing left on screen. */
function closeMemoryFile() {
  const memory = $('view-memory').querySelector('.memory');
  if (!memory.hasAttribute('data-reading')) return;
  memory.removeAttribute('data-reading');
  dropBack(closeMemoryFile);
  for (const b of $('memory-list').querySelectorAll('button')) b.removeAttribute('aria-current');
  $('memory-file').replaceChildren(hint());
}

const hint = () => {
  const block = el('div', 'm-block');
  block.dataset.state = 'empty';
  block.append(el('p', 'm-prose', 'Pick a file to read it here.'));
  return block;
};

async function openMemoryFile(path, button) {
  for (const b of $('memory-list').querySelectorAll('button')) b.removeAttribute('aria-current');
  button.setAttribute('aria-current', 'true');
  const body = showFile(path);
  await loadFile(body, path, { title: true });
  // The heading above already says it.
  if (body.firstElementChild?.tagName === 'H3' && body.firstElementChild.textContent.toLowerCase() === fileName(path).toLowerCase()) body.firstElementChild.remove();
}

let searching = 0;
/** The sections of memory that match what is typed, in place of the list of files. */
async function searchMemory() {
  const query = $('memory-search').value.trim();
  const turn = (searching += 1);
  $('memory-list').hidden = Boolean(query);
  $('memory-found').hidden = !query;
  if (!query) return;
  try {
    const cards = await api('GET', `/search?q=${encodeURIComponent(query)}`);
    if (turn !== searching) return;
    $('memory-found').replaceChildren(...cards.map((card) => {
      const btn = el('button', 'found');
      btn.type = 'button';
      btn.append(el('b', '', card.title || fileName(card.path)), el('span', 'm-hint', fileName(card.path)), el('span', 'found-text', card.snippet));
      btn.addEventListener('click', () => openWiki(card.path));
      return btn;
    }));
    if (!cards.length) $('memory-found').append(el('p', 'm-muted', 'Nothing in memory matches.'));
  } catch (err) {
    if (turn === searching) showError($('memory-found'), err);
  }
}

let typing = 0;
$('memory-search').addEventListener('input', () => { clearTimeout(typing); typing = setTimeout(searchMemory, 150); });
$('memory-search').addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || !event.target.value) return;
  event.preventDefault();
  event.stopPropagation();
  event.target.value = '';
  searchMemory();
});

async function loadMemory() {
  const list = $('memory-list');
  try {
    const files = await api('GET', '/memory');
    list.textContent = '';
    const folders = new Map([['', []]]);
    for (const path of files) {
      const dir = path.slice(0, Math.max(0, path.lastIndexOf('/')));
      if (!folders.has(dir)) folders.set(dir, []);
      folders.get(dir).push(path);
    }
    const dated = (path) => path.match(/(?:^|\/)(\d{4}-\d\d-\d\d)[^/]*$/)?.[1] ?? '';
    for (const [dir, paths] of folders) {
      if (dir) list.append(el('h3', 'm-caption', dir.split('/').map(words).join(' / ')));
      // What it always reads comes first, then the newest day.
      paths.sort((a, b) => (b === 'core.md') - (a === 'core.md') || dated(b).localeCompare(dated(a)) || a.localeCompare(b));
      for (const path of paths) {
        const btn = el('button', 'file-btn');
        const name = fileName(path, true);
        const date = dated(path) && dayName(dated(path));
        btn.type = 'button';
        btn.dataset.path = path;
        btn.append(el('span', '', name), el('span', 'm-hint', path === 'core.md' ? 'Read first, every time' : date === name ? '' : date));
        btn.addEventListener('click', () => openMemoryFile(path, btn));
        list.append(btn);
      }
    }
  } catch (err) {
    showError(list, err);
  }
}

// ── Agents ────────────────────────────────────────────────────────

let catalog = null;
let draft = [];

const subscription = (id) => catalog.subscriptions.find((s) => s.id === id);

const newEngine = (id) => joinEngine(subscription(id), modelsOf(subscription(id))[0]?.id ?? '');

/** Align the saved settings with the catalog's roles; a role without a chain starts with one engine. */
function adopt(saved) {
  draft = catalog.roles.map((role) => ({
    role: role.role,
    chain: structuredClone(saved.roles.find((r) => r.role === role.role)?.chain ?? [newEngine(role.subscriptions[0])]),
  }));
}

function pick(key, label, name, value, options, onChange) {
  const field = selectField(`pick-${key}`, label, value, options, onChange);
  field.lastChild.dataset.key = key;
  field.lastChild.setAttribute('aria-label', `${label}, ${name}`);
  return field;
}

function actionButton(key, text, name, onClick, disabled = false) {
  const btn = el('button', 'm-btn m-btn--small', text);
  btn.type = 'button';
  btn.dataset.key = key;
  btn.disabled = disabled;
  btn.setAttribute('aria-label', `${text}, ${name}`);
  btn.addEventListener('click', onClick);
  return btn;
}

function renderAgents(focusKey) {
  $('agents-saved').hidden = true;
  const root = $('agents-roles');
  // The engine being edited stays open: a key starts with its role and place.
  const opened = focusKey?.split('.').slice(0, 2).join('.');
  root.textContent = '';
  catalog.roles.forEach((role, r) => {
    const chain = draft[r].chain;
    const change = (key, edit) => { edit(); renderAgents(key); };
    const section = el('section', 'role');
    const title = el('h2', '', role.label);
    title.id = `role-${role.role}`;
    section.setAttribute('aria-labelledby', title.id);
    const list = el('ol', 'road');
    chain.forEach((engine, i) => {
      const where = i ? `fallback ${i}` : 'first choice';
      const name = `${role.label}, ${where}`;
      const key = `${r}.${i}`;
      const sub = subscription(engine.subscription);
      const models = modelsOf(sub);
      const { model, effort } = splitEngine(engine, sub);
      const row = el('li');
      if (!i) row.dataset.state = 'done';
      const box = el('details');
      box.open = key === opened;
      const head = el('summary');
      const label = models.find((m) => m.id === model)?.label ?? model;
      const next = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      next.setAttribute('class', 'icon');
      next.setAttribute('aria-hidden', 'true');
      next.append(document.createElementNS('http://www.w3.org/2000/svg', 'use'));
      next.firstChild.setAttribute('href', '#i-next');
      const text = el('span', 'set-text');
      text.append(el('b', '', effort ? `${label}, ${effortLabel(effort).toLowerCase()} effort` : label),
        el('span', 'm-hint', `${sub.label}. ${i ? `Fallback ${i}` : 'First choice'}`));
      head.append(text, next);
      const fields = el('div', 'engine-fields');
      fields.append(
        pick(`${key}.sub`, 'Subscription', name, engine.subscription,
          role.subscriptions.map((id) => [id, subscription(id).label]),
          (v) => change(`${key}.sub`, () => { chain[i] = newEngine(v); })),
        pick(`${key}.model`, 'Model', name, model, models.map((m) => [m.id, m.label]),
          (v) => change(`${key}.model`, () => { chain[i] = joinEngine(sub, v, effort); })),
      );
      const efforts = models.find((m) => m.id === model)?.efforts ?? (effort ? [effort] : []);
      if (efforts.length) {
        fields.append(pick(`${key}.effort`, 'Effort', name, effort, efforts.map((e) => [e, effortLabel(e)]),
          (v) => change(`${key}.effort`, () => { chain[i] = joinEngine(sub, model, v); })));
      }
      const tools = el('div', 'engine-tools');
      tools.append(
        actionButton(`${key}.up`, 'Move up', name, () => change(`${r}.${i - 1}.sub`, () => chain.splice(i - 1, 2, chain[i], chain[i - 1])), i === 0),
        actionButton(`${key}.down`, 'Move down', name, () => change(`${r}.${i + 1}.sub`, () => chain.splice(i, 2, chain[i + 1], chain[i])), i === chain.length - 1),
        actionButton(`${key}.remove`, 'Remove', name, () => change(`${r}.add`, () => chain.splice(i, 1)), chain.length === 1),
      );
      box.append(head, fields, tools);
      row.append(box);
      list.append(row);
    });
    section.append(title, list, actionButton(`${r}.add`, 'Add a fallback', role.label,
      () => change(`${r}.${chain.length}.sub`, () => chain.push(newEngine(role.subscriptions[0]))), chain.length >= role.max_chain));
    root.append(section);
  });
  if (focusKey) root.querySelector(`[data-key="${focusKey}"]`)?.focus();
}

async function loadAgents() {
  const root = $('agents-roles');
  $('agents-save').disabled = true;
  $('agents-error').hidden = true;
  try {
    let saved;
    [catalog, saved] = await Promise.all([api('GET', '/catalog'), api('GET', '/settings')]);
    adopt(saved);
    renderAgents();
    $('agents-save').disabled = false;
  } catch (err) {
    showError(root, err);
  }
}

$('agents-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const save = $('agents-save');
  save.disabled = true;
  save.setAttribute('aria-busy', 'true');
  save.textContent = 'Saving…';
  $('agents-error').hidden = true;
  try {
    adopt(await api('PUT', '/settings', { roles: draft }));
    renderAgents();
    $('agents-saved').hidden = false;
  } catch (err) {
    $('agents-error').textContent = err.message;
    $('agents-error').hidden = false;
  }
  save.removeAttribute('aria-busy');
  save.textContent = 'Save agents';
  save.disabled = false;
});

screen('memory', { load: loadMemory, leave: closeMemoryFile });
screen('activity', { load: loadActivity });
screen('agents', { load: loadAgents });
