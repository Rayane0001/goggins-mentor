// Offline write queue (idempotent replay) and delta sync against GET /sync?since=.
import { $, api, settings } from './core.js';
import { mergeRemoteChats } from './sync.js';

const OUTBOX_KEY = 'goggins.outbox';
const SYNC_KEY = 'goggins.lastSync';
const BRIEF_CACHE_KEY = 'goggins.briefCache';

const loadOutbox = () => {
  try {
    const v = JSON.parse(localStorage.getItem(OUTBOX_KEY));
    return Array.isArray(v) ? v : [];
  } catch {
    return [];
  }
};

const saveOutbox = (items) => localStorage.setItem(OUTBOX_KEY, JSON.stringify(items));

export const outboxCount = () => loadOutbox().length;

/** Queue a write for guaranteed idempotent delivery once the daemon is reachable. */
export async function enqueue(method, path, body, key = crypto.randomUUID()) {
  const items = loadOutbox();
  items.push({ id: key, method, path, body, key, created: Date.now() });
  saveOutbox(items);
  document.dispatchEvent(new CustomEvent('outboxchange', { detail: { count: items.length } }));
  return flush();
}

let flushing = false;
/** Replay queued writes in FIFO order; keeps entries when the daemon is unreachable. */
export async function flush() {
  if (flushing || !settings().token) return { sent: 0, remaining: outboxCount() };
  flushing = true;
  let sent = 0;
  try {
    const items = loadOutbox();
    const keep = [];
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i];
      try {
        await api(item.method, item.path, item.body, item.key);
        sent += 1;
      } catch (err) {
        if (err.kind === 'unreachable') {
          keep.push(...items.slice(i));
          break;
        }
        // Non-network 4xx/409/etc. are terminal so a bad item never blocks the queue.
        if (!err.status || err.status >= 500) {
          keep.push(...items.slice(i));
          break;
        }
      }
    }
    saveOutbox(keep);
    document.dispatchEvent(new CustomEvent('outboxchange', { detail: { count: keep.length } }));
    return { sent, remaining: keep.length };
  } finally {
    flushing = false;
  }
}

export function updateApprovalsBadge(approvals) {
  const badge = $('approvals-badge');
  if (!badge) return;
  const count = (approvals || []).filter((a) => a.status === 'pending').length;
  badge.hidden = count === 0;
  badge.textContent = count ? String(count) : '';
  $('more-badge').hidden = count === 0;
}

/** Flush queued writes, then pull new chats, approvals, notifications, and today's brief. */
export async function syncNow() {
  if (!settings().token) return null;
  await flush();
  const since = Number(localStorage.getItem(SYNC_KEY) || 0);
  try {
    const data = await api('GET', `/sync?since=${Math.max(0, since)}`);
    if (data?.chats) mergeRemoteChats(data.chats);
    if (data?.approvals) updateApprovalsBadge(data.approvals);
    if (data?.brief) localStorage.setItem(BRIEF_CACHE_KEY, JSON.stringify(data.brief));
    if (data?.notifications?.length) {
      document.dispatchEvent(new CustomEvent('goggins-notifications', { detail: data.notifications }));
    }
    if (typeof data?.now === 'number') localStorage.setItem(SYNC_KEY, String(Math.max(0, data.now - 5)));
    if (window.GogginsAndroid?.configureSync) {
      window.GogginsAndroid.configureSync(settings().serverUrl, settings().token);
    }
    document.dispatchEvent(new CustomEvent('goggins-synced', { detail: data }));
    return data;
  } catch {
    return null;
  }
}

window.addEventListener('online', () => { syncNow(); });
