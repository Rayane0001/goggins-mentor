// Ctrl+K from anywhere: go to a screen, a chat or a place in memory by typing a few letters.
import { $, api, el, icon } from './core.js';
import { showView } from './nav.js';
import { chats } from './store.js';
import { search } from './chatlist.js';
import { newChat, openChat } from './chat.js';
import { fileName, openWiki } from './views.js';

const SHOWN = 6;
const box = $('palette');
const input = $('palette-input');
const list = $('palette-list');
let options = [];
let at = 0;
let turn = 0;

const screens = () => [...document.querySelectorAll('.nav [data-view]')].map((b) => ({
  symbol: b.querySelector('use').getAttribute('href').slice(3),
  text: $(`view-${b.dataset.view}`).dataset.title,
  run: () => showView(b.dataset.view),
}));

function found(query) {
  const q = query.toLowerCase();
  const go = [{ symbol: 'plus', text: 'New chat', run: () => newChat() }, ...screens()].filter((o) => o.text.toLowerCase().includes(q));
  const hits = query ? search(query) : [...chats].sort((a, b) => b.updated - a.updated).map((c) => ({ c }));
  const talks = hits.slice(0, SHOWN).map(({ c, snippet }) => ({ symbol: 'chat', text: c.title || 'New chat', note: snippet, run: () => openChat(c) }));
  return query ? [['Chats', talks], ['Go to', go]] : [['Go to', go], ['Recent chats', talks]];
}

function select(to) {
  at = options.length ? (to + options.length) % options.length : 0;
  options.forEach((o, i) => o.node.setAttribute('aria-selected', String(i === at)));
  input.setAttribute('aria-activedescendant', options[at]?.node.id ?? '');
  options[at]?.node.scrollIntoView({ block: 'nearest' });
}

function draw(groups) {
  options = [];
  list.replaceChildren(...groups.filter(([, rows]) => rows.length).map(([name, rows]) => {
    const group = el('div', 'palette-group');
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', name);
    group.append(el('p', 'm-caption', name), ...rows.map((o) => {
      const node = el('div', 'palette-row');
      node.id = `palette-${options.length}`;
      node.setAttribute('role', 'option');
      const text = el('span', 'palette-text');
      text.append(el('span', '', o.text));
      if (o.note) text.append(el('span', 'm-hint', o.note));
      node.append(icon(o.symbol), text);
      node.addEventListener('click', () => choose(o));
      options.push({ ...o, node });
      return node;
    }));
    return group;
  }));
  if (!options.length) list.append(el('p', 'm-muted', 'Nothing matches.'));
}

function choose(o) {
  box.close();
  o?.run();
}

async function refresh() {
  const query = input.value.trim();
  const mine = (turn += 1);
  const groups = found(query);
  draw(groups);
  select(0);
  if (query.length < 2) return;
  // The person may pick from what is on this device while the computer looks through memory.
  const cards = await api('GET', `/search?q=${encodeURIComponent(query)}`).catch(() => []);
  if (mine !== turn || !cards.length) return;
  const was = at;
  draw([...groups, ['Memory', cards.slice(0, SHOWN).map((c) => ({ symbol: 'memory', text: c.title || fileName(c.path), note: c.snippet, run: () => openWiki(c.path) }))]]);
  select(was);
}

export function openPalette() {
  if (box.open) return;
  input.value = '';
  box.showModal();
  refresh();
}

input.addEventListener('input', refresh);
box.addEventListener('keydown', (event) => {
  if (event.key === 'ArrowDown') select(at + 1);
  else if (event.key === 'ArrowUp') select(at - 1);
  else if (event.key === 'Enter' && !event.isComposing) choose(options[at]);
  else return;
  event.preventDefault();
});
// The backdrop is the dialog itself: a press outside its panel closes it.
box.addEventListener('click', (event) => { if (event.target === box) box.close(); });
document.addEventListener('keydown', (event) => {
  if (!(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'k') return;
  event.preventDefault();
  if (box.open) box.close();
  else openPalette();
});
$('palette-btn').addEventListener('click', openPalette);
