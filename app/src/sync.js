// The chats every device shares. The daemon holds them; this device sends what it changed and follows the rest live.
import { api, settings } from './core.js';
import { chats, deleted, KEPT, msgId, store } from './store.js';

/** A reply this device lost track of while the daemon still works on it. */
export const isLost = (e) => e.status === 'failed' && !e.ended && Boolean(e.key && e.id);

// What the daemon at `url` is known to have: its latest revision, and each chat as it was sent.
let link = { url: '', rev: 0, sent: new Map() };

/** A chat as the other devices need it. A message the daemon has not taken yet stays here. */
function pack(c) {
  const messages = c.messages.filter((e, i, all) => {
    const reply = e.role === 'human' ? all[i + 1] : e;
    return reply && (reply.id || reply.status === 'done');
  }).slice(-KEPT).map(({ live, note, spoken, withdrawn, ...e }) => (isLost(e) ? { ...e, status: 'pending', text: '' } : e));
  return { id: c.id, title: c.title, pinned: Boolean(c.pinned), deleted: false, updated: c.updated, edited: c.edited ?? 0, gone: c.gone ?? [], messages };
}
const tombstone = ({ id, at }) => ({ id, deleted: true, edited: at, messages: [] });

let pushing = null;
/** Send the chats that changed on this device since they were last sent. */
export async function pushChats() {
  // One at a time, so an older copy never lands after a newer one.
  while (pushing) await pushing.catch(() => {});
  if (!settings().token) return;
  const { sent } = link;
  const changed = [...chats.map(pack).filter((c) => c.messages.length || sent.has(c.id)), ...deleted.map(tombstone)]
    .map((c) => [c, JSON.stringify(c)]).filter(([c, text]) => sent.get(c.id) !== text);
  if (!changed.length) return;
  pushing = api('POST', '/chats/sync', { chats: changed.map(([c]) => c) });
  try {
    const merged = await pushing;
    for (const [c, text] of changed) sent.set(c.id, text);
    mergeRemoteChats(merged);
  } finally {
    pushing = null;
  }
}

/** How settled a reply is: a copy that knows less never replaces one that knows more. */
const settled = (e) => (e.status === 'done' ? 2 : e.status === 'failed' && e.ended ? 1 : 0);

/** Bring `theirs` into the messages of `mine`, keeping the objects this device is following. */
function mergeMessages(mine, theirs) {
  const tried = [...mine.messages, ...theirs.messages].flatMap((e) => (e.tried ?? []).map((k) => `k:${k}`));
  mine.gone = [...new Set([...(mine.gone ?? []), ...(theirs.gone ?? [])])].slice(-2 * KEPT);
  const gone = new Set([...mine.gone, ...tried]);
  const kept = new Map();
  for (const e of mine.messages) {
    if (gone.has(msgId(e))) e.withdrawn = true;
    else kept.set(msgId(e), e);
  }
  for (const e of theirs.messages) {
    const own = kept.get(msgId(e));
    if (gone.has(msgId(e))) continue;
    if (!own) kept.set(msgId(e), e);
    else if (settled(e) > settled(own) || (settled(e) === settled(own) && theirs.updated > mine.updated)) Object.assign(own, e);
  }
  mine.messages = [...kept.values()].sort((a, b) => a.time - b.time).slice(-KEPT);
}

/** Bring chats from the daemon into this device's; says which ones changed. */
export function mergeRemoteChats(remote) {
  const ids = [];
  for (const rc of remote) {
    const at = chats.findIndex((c) => c.id === rc.id);
    const local = chats[at];
    const buried = deleted.findIndex((d) => d.id === rc.id);
    const edited = rc.edited ?? 0;
    if (rc.deleted) {
      // One with a newer message here, or whose deletion was undone, is on its way to come back.
      if (!local || Math.max(local.updated, local.edited ?? 0) > edited) continue;
      for (const e of local.messages) e.withdrawn = true;
      chats.splice(at, 1);
      deleted.push({ id: rc.id, at: edited });
      ids.push(rc.id);
      continue;
    }
    if (buried >= 0) {
      if (deleted[buried].at >= Math.max(rc.updated, edited)) continue;
      deleted.splice(buried, 1);
    }
    if (!local) {
      const c = { ...rc, messages: rc.messages.slice(-KEPT) };
      delete c.deleted;
      // Written by a schedule: news on every device.
      if (c.id.startsWith('schedule-')) c.unread = true;
      chats.push(c);
      link.sent.set(c.id, JSON.stringify(pack(c)));
      ids.push(c.id);
      continue;
    }
    const before = JSON.stringify(pack(local));
    const count = local.messages.length;
    mergeMessages(local, rc);
    if (edited > (local.edited ?? 0)) Object.assign(local, { title: rc.title || local.title, pinned: rc.pinned, edited });
    local.title ||= rc.title;
    local.updated = Math.max(local.updated, rc.updated);
    const after = JSON.stringify(pack(local));
    if (after === before) continue;
    if (local.id.startsWith('schedule-') && local.messages.length > count) local.unread = true;
    // Nothing of ours was waiting to be sent: there still is nothing.
    if (link.sent.get(local.id) === before) link.sent.set(local.id, after);
    ids.push(local.id);
  }
  if (!ids.length) return;
  chats.sort((a, b) => b.updated - a.updated);
  store();
  document.dispatchEvent(new CustomEvent('chatschanged', { detail: { ids } }));
}

const RETRY_MS = 5000;
let turn = 0;
/** Follow the chats while the app is on screen; `chatsback` says the daemon answers again. */
export async function followChats() {
  const mine = (turn += 1);
  let away = true;
  while (mine === turn && !document.hidden) {
    try {
      const { serverUrl: url, token } = settings();
      if (!token) throw new Error('not paired');
      if (link.url !== url) link = { url, rev: 0, sent: new Map() };
      const from = link;
      const { rev, chats: changed } = await api('GET', `/chats?after=${from.rev}&wait=${from.rev && !away ? 25 : 0}`);
      // Paired with another daemon meanwhile.
      if (from !== link) continue;
      link.rev = rev;
      mergeRemoteChats(changed);
      await pushChats();
      if (away) document.dispatchEvent(new Event('chatsback'));
      away = false;
    } catch {
      away = true;
      await new Promise((r) => setTimeout(r, RETRY_MS));
    }
  }
}

let soon = 0;
document.addEventListener('chatssaved', () => {
  clearTimeout(soon);
  // Offline, it goes with the next turn of `followChats`.
  soon = setTimeout(() => pushChats().catch(() => {}), 150);
});
document.addEventListener('visibilitychange', () => { if (!document.hidden) followChats(); });
window.addEventListener('online', () => { followChats(); });
