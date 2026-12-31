// The thread: one block per message, and where it is scrolled.
import { $, el, icon, renderText, setState, setStatus } from './core.js';
import { showView } from './nav.js';
import { chat, waits } from './store.js';
import { speak, stopSpeaking } from './speak.js';
import { markSvg } from './mark.js';
import { linkWiki } from './views.js';
import { fileChip } from './attach.js';
import { approvalCard } from './approvals.js';
import { lasted, workView } from './work.js';

// An opening line this short is said hard: it is set large.
const LEAD = 90;

/** What a message's buttons do, given by the chat. */
export const acts = {};

let views = new WeakMap();
let approvals = [];
const clock = (t) => new Date(t).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
export const scrollBox = $('thread-scroll');
export const fromBottom = () => scrollBox.scrollHeight - scrollBox.scrollTop - scrollBox.clientHeight;

// After a send, the person's message is pinned to the top and the reply grows beneath it.
let anchor = null;

/** Leave room under the pinned message for it to stay at the top while the reply is short. */
export function fitSpace() {
  const t = $('thread');
  // Measuring without the padding clamps the scroll position: put it back once the padding is.
  const top = scrollBox.scrollTop;
  t.style.paddingBottom = '';
  if (!anchor?.isConnected) return;
  const below = t.getBoundingClientRect().bottom - anchor.getBoundingClientRect().top;
  t.style.paddingBottom = `${Math.max(0, scrollBox.clientHeight - below)}px`;
  scrollBox.scrollTop = top;
}

/** Run a change to the thread, following it down only if the person was already at the bottom. */
function follow(change) {
  const was = fromBottom() < 8;
  change();
  if (anchor) fitSpace();
  else if (was) scrollBox.scrollTop = scrollBox.scrollHeight;
}

/** Bring a message to the top and keep it there. */
export function pin(block) {
  anchor = block;
  fitSpace();
  scrollBox.scrollTop += anchor.getBoundingClientRect().top - scrollBox.getBoundingClientRect().top;
}

export function clearThread() {
  views = new WeakMap();
  anchor = null;
  $('thread').textContent = '';
  $('thread').style.paddingBottom = '';
  $('chat-empty').hidden = chat.messages.length > 0;
}

export function removeBlock(entry) {
  views.get(entry)?.block.remove();
}

/** Back to the latest answer of a reply asked again. */
export const showLatest = (entry) => { delete views.get(entry)?.version; };

function msgButton(action, text, symbol, onClick) {
  const b = el('button', 'm-btn m-btn--quiet m-btn--small');
  b.type = 'button';
  b.dataset.action = action;
  if (symbol) b.append(icon(symbol));
  b.append(el('span', symbol ? 'visually-hidden' : '', text));
  if (symbol) b.title = text;
  b.addEventListener('click', onClick);
  return b;
}

async function copy(button, text) {
  const say = (words, symbol) => {
    button.replaceChildren(icon(symbol), el('span', 'visually-hidden', words));
    button.title = words;
  };
  try {
    await navigator.clipboard.writeText(text);
    say('Copied', 'check');
    setTimeout(() => say('Copy', 'copy'), 1500);
  } catch {
    say('Copy failed', 'close');
  }
}

/** Draw one message of the open chat, creating its block the first time; a settled state lands with its stroke when `animate`. */
export function paint(entry, animate = true) {
  // A turn waiting for its place is listed above the composer until it starts.
  if (!chat.messages.includes(entry) || waits(chat, entry)) return;
  let v = views.get(entry);
  if (!v) {
    v = { block: el('article', 'm-block'), byline: el('div', 'm-byline'), files: el('ul', 'chips'), body: el('div', 'm-prose'), asks: el('div', 'msg-approvals'), actions: el('div', 'msg-actions') };
    v.block.dataset.author = entry.role;
    v.work = workView(() => entry.id);
    v.block.append(v.byline, v.files, v.work.node, v.body, v.asks, v.actions);
    views.set(entry, v);
    $('chat-empty').hidden = true;
    follow(() => $('thread').append(v.block));
  }
  follow(() => fill(entry, v, animate));
  return v.block;
}

function workText(entry) {
  if (!entry.work) return null;
  return entry.secs ? `${entry.work} in ${lasted(entry.secs)}` : entry.work;
}

function fill(entry, v, animate) {
  const pending = entry.status === 'pending';
  v.byline.textContent = '';
  if (entry.role === 'agent') v.byline.append(markSvg(pending));
  v.byline.append(el('strong', 'visually-hidden', entry.role === 'human' ? 'You' : 'Goggins'), el('time', '', clock(entry.time)));
  if (entry.models) v.byline.append(el('span', '', entry.models));
  v.files.replaceChildren(...(entry.role === 'human' ? entry.files ?? [] : []).map((f) => fileChip(f)));
  v.files.hidden = !v.files.childElementCount;
  if (pending) {
    const steps = entry.live?.steps ?? [];
    v.work.live(steps);
    if (!steps.length) {
      const s = el('span', 'm-status', entry.note || 'Thinking');
      s.dataset.state = 'thinking';
      v.byline.append(s);
    }
    if (entry.live?.draft) renderText(v.body, entry.live.draft);
    else v.body.textContent = '';
  } else {
    v.work.settle(entry.role === 'agent' ? workText(entry) : null);
    v.body.hidden = entry.role === 'human' && !entry.text;
    renderText(v.body, shownText(entry, v));
    if (entry.role === 'agent') linkWiki(v.body);
    const lead = v.body.firstElementChild;
    v.body.toggleAttribute('data-lead', entry.role === 'agent' && entry.status === 'done' && lead?.tagName === 'P' && lead.textContent.length <= LEAD);
  }
  const asked = entry.id ? approvals.filter((a) => a.task_id === entry.id) : [];
  v.asks.replaceChildren(...asked.map((a, i) => approvalCard(a, i === 0, acts.approvalsChanged)));
  v.actions.textContent = '';
  const last = entry === chat.messages.findLast((e) => e.role === entry.role && !waits(chat, e));
  if (!pending) {
    const b = msgButton('copy', 'Copy', 'copy', () => copy(b, shownText(entry, v)));
    v.actions.append(b);
  }
  if (entry.role === 'agent' && entry.status === 'done') {
    const reading = voiced === entry;
    const b = msgButton('listen', reading ? 'Stop reading' : 'Listen', reading ? 'stop' : 'sound', () => listen(entry));
    b.setAttribute('aria-pressed', String(reading));
    v.actions.append(b);
  }
  if (entry.role === 'human' && last) v.actions.append(msgButton('edit', 'Edit', 'edit', acts.edit));
  if (entry.role === 'agent' && entry.status === 'done' && last) v.actions.append(msgButton('again', 'Ask again', 'refresh', () => acts.again(entry)));
  if (entry.versions && !pending) v.actions.append(...versionButtons(entry, v));
  if (entry.status === 'failed') v.actions.append(msgButton('retry', 'Try again', null, () => acts.retry(entry)));
  if (entry.status === 'failed' && entry.pairing) v.actions.append(msgButton('connect', 'Open Settings', null, () => showView('settings')));
  const state = pending ? 'thinking' : entry.status === 'failed' ? 'error' : null;
  if (v.state !== state) {
    if (animate) setState(v.block, state);
    else if (state) v.block.dataset.state = state;
    v.state = state;
  }
}

/** The answer on show: the latest, or the earlier one the person stepped back to. */
const shownText = (entry, v) => entry.versions?.[v?.version] ?? entry.text;

/** Step through the earlier answers of a reply that was asked again. */
function versionButtons(entry, v) {
  const count = entry.versions.length + 1;
  const at = v.version ?? count - 1;
  const step = (action, text, to) => {
    const b = msgButton(action, text, null, () => { v.version = to; paint(entry, false); v.actions.querySelector(`[data-action="${action}"]`).focus(); });
    b.disabled = to < 0 || to >= count;
    return b;
  };
  return [step('earlier', 'Earlier answer', at - 1), el('span', 'm-caption', `${at + 1} of ${count}`), step('later', 'Later answer', at + 1)];
}

/** The approvals still waiting, each shown under the reply that asked for it. */
export function setApprovals(list) {
  const before = approvals;
  approvals = list.filter((a) => a.status === 'pending');
  const touched = new Set([...before, ...approvals].map((a) => a.task_id));
  for (const e of chat.messages) if (e.id && touched.has(e.id)) paint(e, false);
}

// The reply being read aloud, whose Listen button reads Stop reading.
let voiced = null;

/** Read a reply aloud, or stop it when it is the one being read. */
export function listen(entry) {
  const other = voiced !== entry;
  stopSpeaking();
  if (!other) return;
  voiced = entry;
  speak(shownText(entry, views.get(entry))).catch((err) => setStatus('error', `Could not read the reply aloud: ${err.message}`));
}

document.addEventListener('speakingchange', ({ detail }) => {
  const was = voiced;
  if (!detail.speaking) voiced = null;
  if (was) paint(was, false);
});
