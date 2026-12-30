import { $, confirmButton, el } from './core.js';
import { openDrawer } from './nav.js';
import { openPalette } from './palette.js';
import { amend, blank, chat, chats, drop, restore, save } from './store.js';

// The chats in the sidebar: search, pin, rename, grouped by day; `open` shows a chat.
let open = null;
let toastTimer = 0;
let renaming = null;
// The chat whose Pin, Rename and Delete are on show.
let opened = null;

/** Lower case without accents, so "reveil" finds "réveil". */
const fold = (s) => s.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();

/** The chats holding `query` in their title or messages, with the text around the first match. */
export function search(query) {
  const q = fold(query);
  return chats.flatMap((c) => {
    const hit = c.messages.find((e) => fold(e.text ?? '').includes(q));
    if (!hit && !fold(c.title).includes(q)) return [];
    if (!hit) return [{ c }];
    const text = hit.text.normalize('NFC').replace(/\s+/g, ' ');
    const at = Math.max(0, fold(text).indexOf(q) - 30);
    return [{ c, snippet: `${at ? '…' : ''}${text.slice(at, at + 90)}` }];
  });
}

/** Pinned first, then by the day of the last message. */
function grouped(now = new Date()) {
  const day = (back) => new Date(now.getFullYear(), now.getMonth(), now.getDate() - back).getTime();
  const days = [['Today', day(0)], ['Yesterday', day(1)], ['Previous 7 days', day(7)], ['Previous 30 days', day(30)], ['Older', -Infinity]];
  const labelOf = (c) => (c.pinned ? 'Pinned' : days.find(([, start]) => c.updated >= start)[0]);
  return ['Pinned', ...days.map(([label]) => label)].map((label) => [label, chats.filter((c) => labelOf(c) === label).map((c) => ({ c }))]);
}

export function renderChats() {
  // A name being typed is not redrawn under the person's fingers.
  if (renaming && document.activeElement?.matches('#chats-list input')) return;
  const query = $('chats-search').value.trim();
  const groups = (query ? [['Results', search(query)]] : grouped()).filter(([, rows]) => rows.length);
  $('chats-list').replaceChildren(...groups.flatMap(([label, rows]) => {
    const list = el('ul', 'chats-list');
    list.setAttribute('aria-label', label);
    list.append(...rows.sort((a, b) => b.c.updated - a.c.updated).map(row));
    return [el('h2', 'm-caption chats-group', label), list];
  }));
  if (!groups.length) $('chats-list').append(el('p', 'm-muted chat-none', query ? 'No chats match.' : 'No chats yet. Send a message to start one.'));
}

function row({ c, snippet }) {
  const li = el('li', 'chat-row');
  const title = c.title || 'New chat';
  if (renaming === c) {
    li.append(renameField(c));
    return li;
  }
  const pick = el('button', 'm-btn m-btn--quiet chat-pick');
  pick.type = 'button';
  pick.append(el('span', 'chat-title', title));
  if (snippet) pick.append(el('span', 'm-caption chat-snippet', snippet));
  const state = c.messages.some((e) => e.status === 'pending') ? 'working' : c.unread ? 'unread' : null;
  if (state) {
    pick.dataset.state = state;
    pick.append(el('span', 'visually-hidden', state === 'working' ? 'Working' : 'New answer'));
  }
  if (c === chat && !$('view-chat').hidden) pick.setAttribute('aria-current', 'true');
  pick.addEventListener('click', () => open(c));
  const tool = (action, text, onClick) => {
    const b = el('button', 'm-btn m-btn--quiet m-btn--small', text);
    b.type = 'button';
    b.dataset.action = action;
    b.setAttribute('aria-label', `${text} ${title}`);
    b.addEventListener('click', onClick);
    return b;
  };
  const more = tool('more', '⋯', () => {
    opened = opened === c ? null : c;
    renderChats();
    $('chats-list').querySelector(`[aria-expanded="${opened === c}"][data-chat="${c.id}"]`)?.focus();
  });
  more.dataset.chat = c.id;
  more.setAttribute('aria-label', `Pin, rename or delete ${title}`);
  more.setAttribute('aria-expanded', String(opened === c));
  li.append(pick, more);
  if (opened !== c) return li;
  const del = confirmButton('Delete', 'Confirm delete', () => remove(c));
  del.dataset.action = 'delete';
  del.disabled = c.messages.some((e) => e.status === 'pending');
  const tools = el('div', 'chat-tools');
  tools.append(
    tool('pin', c.pinned ? 'Unpin' : 'Pin', () => { opened = null; amend(c, { pinned: !c.pinned }); renderChats(); }),
    tool('rename', 'Rename', () => { renaming = c; opened = null; renderChats(); $('chats-list').querySelector('input').select(); }),
    del,
  );
  li.append(tools);
  return li;
}

/** The title as a field: Enter or leaving it keeps the new name, Escape the old one. */
function renameField(c) {
  const input = Object.assign(el('input', 'm-input'), { value: c.title, maxLength: 120 });
  input.setAttribute('aria-label', 'Chat title');
  const end = (keep) => {
    if (renaming !== c) return;
    renaming = null;
    if (keep && input.value.trim()) amend(c, { title: input.value.trim() });
    renderChats();
  };
  input.addEventListener('blur', () => end(true));
  input.addEventListener('keydown', (event) => {
    if (event.key !== 'Enter' && event.key !== 'Escape') return;
    event.preventDefault();
    event.stopPropagation();
    end(event.key === 'Enter');
  });
  return input;
}

/** Delete a chat once confirmed, with Undo for a few seconds. */
function remove(c) {
  const at = drop(c);
  if (c === chat) open(chats[0] ?? blank());
  save();
  renderChats();
  $('toast-text').textContent = `Deleted “${c.title || 'New chat'}”.`;
  $('toast').hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($('toast').hidden = true), 8000);
  $('toast-undo').onclick = () => {
    clearTimeout(toastTimer);
    $('toast').hidden = true;
    restore(c, at);
    open(c);
    save();
    renderChats();
  };
}

export function initChatList(openChat) {
  open = openChat;
  // The title opens the list: in the drawer on a phone, by name where the list is already on screen.
  $('chats-btn').addEventListener('click', () => {
    if (!openDrawer()) return openPalette();
    $('chats-panel').scrollIntoView();
  });
  document.addEventListener('viewchange', renderChats);
  $('chats-search').addEventListener('input', renderChats);
  $('chats-search').addEventListener('keydown', (event) => {
    if (event.key !== 'Escape' || !event.target.value) return;
    event.preventDefault();
    event.stopPropagation();
    event.target.value = '';
    renderChats();
  });
}
