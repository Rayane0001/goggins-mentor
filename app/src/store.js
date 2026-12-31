import { $, api } from './core.js';

// Chats live on this device, like learn-app's. A reply still pending resumes on the next launch; a message
// the app never got to save (Android killed it first) comes back from the daemon by its idempotency key,
// `device/chat/uuid`.
const CHATS_KEY = 'goggins.chats';
const CURRENT_KEY = 'goggins.currentChat';
const DELETED_KEY = 'goggins.deletedChats';
export const KEPT = 200;
const shortId = () => crypto.randomUUID().slice(0, 8);
export const device = localStorage.getItem('goggins.device') || shortId();
localStorage.setItem('goggins.device', device);

const load = (key, fallback) => {
  try {
    const v = JSON.parse(localStorage.getItem(key));
    return Array.isArray(v) ? v : fallback;
  } catch {
    return fallback; // A corrupt store starts empty rather than breaking the app.
  }
};
export const blank = () => ({ id: shortId(), title: '', updated: Date.now(), messages: [] });
export const titleOf = (messages) => {
  const human = messages.find((e) => e.role === 'human');
  const first = (human?.text || human?.files?.[0]?.name || '').replace(/\s+/g, ' ').trim();
  return first.length > 48 ? `${first.slice(0, 47)}…` : first || 'New chat';
};

export const chats = load(CHATS_KEY, []);
// Chats deleted here or elsewhere, and when; older versions kept only their ids.
export const deleted = load(DELETED_KEY, []).map((d) => (d.id ? d : { id: d, at: Date.now() }));
const isDeleted = (id) => deleted.some((d) => d.id === id);
/** Later than anything known of a chat, even when another device's clock runs ahead. */
const stamp = (c) => Math.max(Date.now(), (c.updated ?? 0) + 1, (c.edited ?? 0) + 1);
/** What makes two copies the same message: a reply its key, a question the first key it was asked under. */
export const msgId = (m) => (m.key ? `k:${m.key}` : m.turn ? `t:${m.turn}` : `${m.role}:${m.time || 0}:${m.text || ''}`);
// The single thread of earlier versions becomes the first chat.
const legacy = load('goggins.chat', []);
if (legacy.length) {
  chats.push({ ...blank(), title: titleOf(legacy), messages: legacy, updated: legacy.at(-1).time });
  localStorage.setItem(CHATS_KEY, JSON.stringify(chats));
}
localStorage.removeItem('goggins.chat');

/** The open chat. */
export let chat = chats.find((c) => c.id === localStorage.getItem(CURRENT_KEY)) ?? chats[0] ?? blank();
export function setChat(c) {
  chat = c;
  localStorage.setItem(CURRENT_KEY, c.id);
}

export function store() {
  localStorage.setItem(CHATS_KEY, JSON.stringify(chats));
  localStorage.setItem(DELETED_KEY, JSON.stringify(deleted));
}

/** Rename, pin or unpin a chat, on every device. */
export function amend(c, change) {
  Object.assign(c, change, { edited: stamp(c) });
  save();
}

export function save() {
  chat.messages = chat.messages.slice(-KEPT);
  if (chat.messages.length && !chats.includes(chat)) chats.unshift(chat);
  if (!chat.title && chat.messages.length) chat.title = titleOf(chat.messages);
  store();
  document.dispatchEvent(new Event('chatssaved'));
  localStorage.setItem(CURRENT_KEY, chat.id);
  $('chat-title').textContent = chat.title || 'New chat';
}

/** Whether a turn waits behind another of its chat: its reply is pending and so is an earlier one. */
export function waits(c, entry) {
  const at = c.messages.indexOf(entry);
  const reply = entry.role === 'human' ? at + 1 : at;
  return c.messages[reply]?.status === 'pending' && c.messages.slice(0, reply).some((e) => e.status === 'pending');
}

/** Take a chat's messages out for good: neither the daemon nor another device brings them back here. */
export function forget(c, entries) {
  c.messages = c.messages.filter((e) => !entries.includes(e));
  c.gone = [...(c.gone ?? []), ...entries.flatMap((e) => [msgId(e), ...(e.tried ?? []).map((k) => `k:${k}`)])].slice(-KEPT);
}

export const ownerOf = (entry) => chats.find((c) => c.messages.includes(entry)) ?? chat;

/** Delete a chat, here and on every device; returns where it was, for `restore`. */
export function drop(c) {
  const at = chats.indexOf(c);
  chats.splice(at, 1);
  deleted.push({ id: c.id, at: stamp(c) });
  deleted.splice(0, deleted.length - 100);
  localStorage.removeItem(`goggins.draft.${c.id}`);
  return at;
}

export function restore(c, at) {
  const gone = deleted.findIndex((d) => d.id === c.id);
  c.edited = Math.max(Date.now(), deleted[gone].at + 1);
  deleted.splice(gone, 1);
  chats.splice(at, 0, c);
}

/** Bring back the replies of this device that the app never saved, from the daemon's own record. */
export async function recover() {
  const known = new Set(chats.flatMap((c) => c.messages.flatMap((e) => [e.key, ...(e.tried ?? [])])).filter(Boolean));
  for (const id of chats.flatMap((c) => c.gone ?? [])) if (id.startsWith('k:')) known.add(id.slice(2));
  const latest = Math.max(0, ...chats.flatMap((c) => c.messages.map((e) => e.time)));
  let jobs;
  try {
    jobs = await api('GET', `/jobs?since=${Math.max(0, Math.floor(latest / 1000) - 300)}`);
  } catch {
    return; // Unpaired or offline: nothing to recover from yet.
  }
  for (const job of jobs) {
    const [from, chatId] = (job.key || '').split('/');
    if (from !== device || !chatId || known.has(job.key) || isDeleted(chatId)) continue;
    let owner = chats.find((c) => c.id === chatId);
    if (!owner) chats.push((owner = { id: chatId, title: '', updated: job.created * 1000, messages: [] }));
    const time = job.created * 1000;
    const files = (job.attachments ?? []).map((path) => ({ path, name: path.split('/').pop() }));
    owner.messages.push({ role: 'human', turn: job.key, text: job.request, time, files },
      { role: 'agent', ask: job.request, key: job.key, id: job.id, status: 'pending', time, since: job.created - 300, files });
    if (!owner.title) owner.title = titleOf(owner.messages);
    owner.updated = Math.max(owner.updated, time);
  }
  save();
}
