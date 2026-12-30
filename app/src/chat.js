// The chat: sending, following replies, the messages waiting their turn, and which chat is open.
import { $, PAIRING_KINDS, api, el, icon, invoke, setStatus, updateBanner } from './core.js';
import { voice, renderVoiceUi, cancelVoice } from './voice.js';
import { stopSpeaking } from './speak.js';
import { closeDrawer, screen, showView } from './nav.js';
import { blank, chat, chats, device, forget, ownerOf, recover, save, setChat, waits } from './store.js';
import { isLost } from './sync.js';
import { initChatList, renderChats } from './chatlist.js';
import { loadEngine } from './engine-picker.js';
import { acts, clearThread, fitSpace, fromBottom, listen, paint, pin, removeBlock, scrollBox, setApprovals, showLatest } from './message.js';
import { attachedFiles, renderAttached, setAttached, takeAttached, uploading } from './attach.js';

const HISTORY = 20;
// Earlier answers kept per reply when it is asked again.
const VERSIONS = 10;

const isPending = (e) => e.status === 'pending';
const busy = () => chat.messages.some(isPending);
/** The replies waiting behind the one being written, next first. */
const queued = (c = chat) => c.messages.filter((e) => e.role === 'agent' && waits(c, e));
const questionOf = (entry, c = chat) => c.messages[c.messages.indexOf(entry) - 1];

/** Ask the same question anew, keeping the answer it had. */
function askAgain(entry) {
  if (busy()) return;
  stopSpeaking();
  entry.versions = [...(entry.versions ?? []), entry.text].slice(-VERSIONS);
  showLatest(entry);
  // Its session holds the answer being replaced, so it starts from the chat's words instead.
  Object.assign(entry, { ended: true, models: null, after: null });
  retry(entry);
}

function edit(text) {
  const input = $('prompt-input');
  input.value = text;
  saveDraft();
  autosize();
  input.focus();
  input.setSelectionRange(text.length, text.length);
}

// Editing the last message: sending then replaces that message and its reply.
let editing = null;
function setEditing(message) {
  editing = message || null;
  $('edit-bar').hidden = !message;
}

function editLast() {
  const last = chat.messages.findLast((e) => e.role === 'human');
  if (!last || busy()) return false;
  setEditing(last);
  setAttached(last.files ?? []);
  edit(last.text);
  return true;
}

function cancelEdit() {
  setEditing(false);
  setAttached([]);
  loadDraft();
  $('prompt-input').focus();
}

/** Take the last turn out for its edited version. */
function dropLastTurn() {
  const turn = chat.messages.slice(chat.messages.findLastIndex((e) => e.role === 'human'));
  turn.forEach(removeBlock);
  forget(chat, turn);
}

// What is typed and not sent is kept per chat, for an app Android closes meanwhile; a chat not yet saved shares one.
const draftKey = () => `goggins.draft.${chats.includes(chat) ? chat.id : 'new'}`;
function saveDraft() {
  if (editing) return;
  const text = $('prompt-input').value;
  if (text) localStorage.setItem(draftKey(), text);
  else localStorage.removeItem(draftKey());
}
function loadDraft() {
  $('prompt-input').value = localStorage.getItem(draftKey()) ?? '';
  autosize();
}

function autosize() {
  const input = $('prompt-input');
  input.style.height = 'auto';
  input.style.height = `${input.scrollHeight + input.offsetHeight - input.clientHeight}px`;
}

/** Name the models that answered a job, as logged by the daemon. */
async function showModels(entry) {
  try {
    const used = (await api('GET', `/activity?since=${entry.since}`))
      .filter((a) => a.task_id === entry.id && a.action === 'answered')
      .map((a) => (a.actor === 'coordinator' ? a.detail : `${a.actor}: ${a.detail}`));
    if (!used.length) return;
    entry.models = used.join(' · ');
    save();
    paint(entry);
  } catch {
    // The answer matters more than its label.
  }
}

/** Show under their reply the actions waiting for a yes. */
async function loadAsked() {
  try {
    setApprovals(await api('GET', '/approvals?pending=true'));
  } catch {
    // Approvals has its own screen, which says why it cannot load.
  }
}

/** Send, with Stop in its place while a reply is pending; what is typed meanwhile gets its own button, to go next. */
function updateSending() {
  const stops = busy();
  const b = $('send-btn');
  b.disabled = ['waiting', 'listening', 'transcribing'].includes(voice.state) || (!stops && uploading());
  b.title = stops ? 'Stop' : 'Send';
  b.replaceChildren(icon(stops ? 'stop' : 'send'), el('span', 'visually-hidden', b.title));
  $('queue-btn').hidden = !stops || !($('prompt-input').value.trim() || attachedFiles().length);
  $('queue-btn').disabled = uploading();
}

/** Stop the reply being written; what waits behind it goes next. */
async function stopRunning() {
  const entry = chat.messages.find(isPending);
  if (!entry?.id) return;
  try {
    await api('POST', `/jobs/${encodeURIComponent(entry.id)}/stop`);
  } catch (err) {
    // 409: it finished first, and its answer is on the way.
    if (err.status !== 409) setStatus('error', `Could not stop: ${err.message}`);
  }
}

/** Stop everything in this chat: the messages that were waiting go back into the composer. */
async function stop() {
  const waiting = queued();
  const texts = waiting.map((e) => questionOf(e).text);
  const files = waiting.flatMap((e) => questionOf(e).files ?? []);
  await Promise.all([...waiting.map(withdraw), stopRunning()]);
  if (!waiting.length) return;
  edit([...texts, $('prompt-input').value].filter(Boolean).join('\n\n'));
  setAttached([...files, ...attachedFiles()]);
}

/** Take a waiting message out of the queue, here and on the computer. */
async function withdraw(entry) {
  const owner = ownerOf(entry);
  entry.withdrawn = true;
  forget(owner, [questionOf(entry, owner), entry]);
  save();
  renderQueue();
  if (entry.id) await api('POST', `/jobs/${encodeURIComponent(entry.id)}/stop`).catch((err) => { if (err.status !== 409) setStatus('error', `Could not take it back: ${err.message}`); });
}

/** The messages waiting their turn, above the composer. */
function renderQueue() {
  const waiting = queued();
  const button = (text, symbol, onClick) => {
    const b = el('button', 'm-btn m-btn--quiet m-btn--small');
    b.type = 'button';
    b.title = text;
    b.append(icon(symbol), el('span', 'visually-hidden', text));
    b.addEventListener('click', onClick);
    return b;
  };
  $('queue').replaceChildren(...waiting.map((entry, i) => {
    const { text, files } = questionOf(entry);
    const row = el('li', 'queue-row');
    row.append(el('span', 'queue-text', text || files?.map((f) => f.name).join(', ')));
    if (!i) row.append(button('Send now', 'send', stopRunning));
    row.append(
      button('Edit', 'edit', () => { withdraw(entry); setAttached([...(files ?? []), ...attachedFiles()]); edit([text, $('prompt-input').value].filter(Boolean).join('\n\n')); }),
      button('Remove', 'close', () => withdraw(entry)),
    );
    return row;
  }));
  $('queue').hidden = !waiting.length;
}

/** The turns before this reply's question, sent so the Coordinator follows a chat it cannot resume. */
function historyFor(entry) {
  const messages = ownerOf(entry).messages;
  return messages.slice(0, Math.max(0, messages.indexOf(entry) - 1))
    .filter((e) => (e.role === 'human' && e.text) || e.status === 'done')
    .slice(-HISTORY)
    .map(({ role, text }) => ({ role, text }));
}

const pause = (ms) => new Promise((r) => setTimeout(r, ms));

/** The job this one continues: the reply before it, once the daemon has taken that one. */
async function jobBefore(entry) {
  if ('after' in entry) return entry.after;
  while (!entry.withdrawn) {
    const messages = ownerOf(entry).messages;
    const before = messages.slice(0, messages.indexOf(entry)).findLast((e) => e.role === 'agent');
    if (!before || before.id || !isPending(before)) return before?.id ?? null;
    await pause(100);
  }
  return null;
}

// Replies being followed, so none is followed twice.
const following = new Set();

/** Ask the daemon (once, thanks to the entry's idempotency key) and wait for the job to end. */
async function run(entry) {
  if (following.has(entry)) return;
  following.add(entry);
  // A version from before a restart would hide what comes next.
  delete entry.live;
  updateSending();
  renderChats();
  if (voice.state === 'error' || voice.state === 'missing') {
    voice.state = 'idle';
    renderVoiceUi();
  }
  setStatus('thinking', 'Thinking');
  let ended = false;
  try {
    if (!entry.id) {
      const after = await jobBefore(entry);
      if (!entry.withdrawn) {
        ({ id: entry.id } = await api('POST', '/ask', { text: entry.ask, history: historyFor(entry), after, attachments: (entry.files ?? []).map((f) => f.path) }, entry.key));
        if (entry.withdrawn) await api('POST', `/jobs/${encodeURIComponent(entry.id)}/stop`);
        else save();
      }
    }
    while (!entry.withdrawn) {
      const seen = entry.live?.version ?? 0;
      const job = await api('GET', `/jobs/${encodeURIComponent(entry.id)}?wait=25&after=${seen}`);
      if (job.status === 'queued' || job.status === 'running') {
        const note = job.status === 'queued' ? 'Queued behind another request' : 'Thinking';
        if (note !== entry.note || (job.live?.version ?? 0) !== seen) paint(Object.assign(entry, { note, live: job.live }));
        continue;
      }
      ended = true;
      entry.status = job.status === 'done' ? 'done' : 'failed';
      entry.text = job.status === 'done' ? job.answer || '(Empty answer)' : job.failure || 'Task failed.';
      Object.assign(entry, { work: job.work ?? null, secs: job.started && job.finished ? job.finished - job.started : 0 });
      break;
    }
  } catch (err) {
    Object.assign(entry, { status: 'failed', text: err.message, pairing: PAIRING_KINDS.includes(err.kind) });
  }
  following.delete(entry);
  if (!entry.withdrawn) finish(entry, ended);
  if (!following.size) setStatus(entry.status === 'failed' && !entry.withdrawn ? 'error' : null, entry.status === 'failed' && !entry.withdrawn ? 'Last request failed' : 'Ready');
  updateSending();
  renderChats();
}

function finish(entry, ended) {
  // A job that ended is asked anew on retry, going on from what it had done; one we lost track of is only waited for again.
  if (ended && entry.status === 'failed') Object.assign(entry, { ended, after: entry.id });
  delete entry.note;
  delete entry.live;
  const owner = ownerOf(entry);
  owner.updated = Date.now();
  const away = document.hidden || !document.hasFocus();
  if (owner !== chat || $('view-chat').hidden || away) owner.unread = true;
  if (away) invoke('desktop_notify', { title: owner.title, body: entry.text.slice(0, 160) }).catch(() => {});
  save();
  paint(entry);
  // Another device may have replaced this entry with the finished one it holds.
  if (owner.messages.includes(entry)) { if (owner === chat) startNext(entry); }
  else renderQueue();
  if (entry.status === 'done') showModels(entry);
  loadAsked();
  // A spoken question gets its answer spoken.
  if (entry.status === 'done' && entry.spoken) listen(entry);
  delete entry.spoken;
}

/** The message after a finished reply leaves the queue for the thread. */
function startNext(done) {
  const [human, reply] = chat.messages.slice(chat.messages.indexOf(done) + 1);
  renderQueue();
  if (!reply || waits(chat, reply)) return;
  const near = fromBottom() < 96;
  paint(questionOf(done), false);
  paint(done, false);
  const block = paint(human);
  paint(reply);
  if (near) pin(block);
}

const newKey = () => `${device}/${chat.id}/${crypto.randomUUID()}`;

function retry(entry) {
  if (busy()) return;
  // Its old key stays known: no copy of the replaced ask comes back, from the daemon or another device.
  if (entry.ended || !entry.key) Object.assign(entry, { tried: [...(entry.tried ?? []), entry.key].filter(Boolean), key: newKey(), id: null, ended: false });
  Object.assign(entry, { status: 'pending', text: '', work: null, pairing: false, since: Math.floor(Date.now() / 1000) - 300 });
  paint(entry);
  run(entry).then(() => $('prompt-input').focus());
}

async function send(text, spoken = false) {
  const edited = editing;
  if (edited) dropLastTurn();
  setEditing(false);
  $('prompt-input').value = '';
  saveDraft();
  autosize();
  const files = takeAttached();
  const before = chat.messages.slice(-2);
  const behind = busy();
  // Never before the last message, which a device with a fast clock may have dated.
  const time = Math.max(Date.now(), (chat.messages.at(-1)?.time ?? 0) + 1);
  const key = newKey();
  const human = { role: 'human', turn: key, text, time, files };
  // `since` tolerates a phone clock a few minutes off.
  const reply = { role: 'agent', ask: text, key, status: 'pending', time, since: Math.floor(time / 1000) - 300, spoken, files };
  // The session still holds the message being replaced: start from the chat's words.
  if (edited) reply.after = null;
  chat.messages.push(human, reply);
  chat.updated = time;
  save();
  if (behind) renderQueue();
  else {
    const block = paint(human);
    paint(reply);
    // No longer the last turn: Edit and Ask again leave them.
    for (const e of before) paint(e, false);
    pin(block);
  }
  await run(reply);
}

// Drawn while its screen was hidden, a thread has no height to scroll yet.
let unseen = false;

/** Show a chat: its whole thread, scrolled to the latest message. */
function open(c) {
  setChat(c);
  unseen = $('view-chat').hidden;
  if (!unseen) delete c.unread;
  clearThread();
  for (const entry of chat.messages) paint(entry, false);
  scrollBox.scrollTop = scrollBox.scrollHeight;
  $('chat-title').textContent = chat.title || 'New chat';
  setEditing(false);
  loadDraft();
  renderAttached();
  renderQueue();
  updateSending();
  renderChats();
}

/** Another device changed the open chat: draw it again where the person is reading, their words untouched. */
function redraw() {
  const top = scrollBox.scrollTop;
  const low = fromBottom() < 8;
  // The message being edited is no longer the last: what is typed becomes a new one.
  if (editing && chat.messages.findLast((e) => e.role === 'human') !== editing) setEditing(false);
  clearThread();
  for (const entry of chat.messages) paint(entry, false);
  scrollBox.scrollTop = low ? scrollBox.scrollHeight : top;
  $('chat-title').textContent = chat.title;
  renderQueue();
  updateSending();
}

/** New chat keeps every other chat: it only opens an empty one, saved once it has a message. */
export function newChat(draft = '') {
  if (chat.messages.length) open(blank());
  showView('chat');
  closeDrawer();
  if (draft) edit(draft);
  $('prompt-input').focus();
}

export function openChat(c) {
  open(c);
  showView('chat');
  closeDrawer();
}

/** Follow every reply still pending, wherever it was asked. */
const followAll = () => Promise.all(chats.flatMap((c) => c.messages.filter(isPending)).map(run));

/** Draw the open chat, recover what the app lost, and wait again for replies a closed app left pending. */
export async function restoreThread() {
  open(chat);
  loadEngine();
  await recover();
  open(chat);
  loadAsked();
  await followAll();
}

function initChat() {
  Object.assign(acts, { edit: editLast, again: askAgain, retry, approvalsChanged: loadAsked });
  $('chat-form').addEventListener('submit', (event) => {
    event.preventDefault();
    // Only the button stops a reply: Enter sends what is typed behind it.
    if (busy() && event.submitter === $('send-btn')) return stop();
    const text = $('prompt-input').value.trim();
    if ((!text && !attachedFiles().length) || $('send-btn').disabled || uploading()) return;
    stopSpeaking();
    // Unpaired, the message still lands in the thread, its reply saying why and how to pair.
    updateBanner();
    send(text);
  });
  $('prompt-input').addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      $('chat-form').requestSubmit();
    } else if (event.key === 'ArrowUp' && !event.target.value) {
      if (editLast()) event.preventDefault();
    } else if (event.key === 'Escape' && editing) {
      cancelEdit();
    }
  });
  $('prompt-input').addEventListener('input', () => { autosize(); saveDraft(); updateSending(); });
  document.addEventListener('attachchange', updateSending);
  $('edit-cancel').addEventListener('click', () => { cancelEdit(); updateSending(); });
  for (const b of document.querySelectorAll('.new-chat')) b.addEventListener('click', () => newChat());
  initChatList(openChat);
  document.addEventListener('voicechange', updateSending);
  // Words spoken into an empty composer are sent as they are; while a reply is pending they wait in the composer.
  document.addEventListener('voiceturn', ({ detail }) => {
    if (/^(stop|cancel|never ?mind)[.!]?$/i.test(detail.text.trim())) return document.dispatchEvent(new Event('goggins-stop'));
    if (busy()) { edit(detail.text); return updateSending(); }
    updateBanner();
    send(detail.text, true);
  });
  // The stop shortcut, "stop goggins" or a turn that only says stop: goggins goes quiet and drops its reply.
  document.addEventListener('goggins-stop', () => {
    cancelVoice();
    stopSpeaking();
    if (busy()) stop();
  });
  // Another device, or a schedule, added to the chats.
  document.addEventListener('chatschanged', ({ detail }) => {
    if (detail.ids.includes(chat.id)) {
      if (chats.includes(chat)) redraw();
      else open(chats[0] ?? blank());
    }
    renderChats();
    followAll();
  });
  // The daemon answers again: go back to the replies it kept working on.
  document.addEventListener('chatsback', () => {
    for (const e of chats.flatMap((c) => c.messages.filter(isLost))) {
      Object.assign(e, { status: 'pending', text: '' });
      paint(e, false);
    }
    followAll();
  });
  document.addEventListener('goggins-synced', ({ detail }) => { if (detail?.approvals) setApprovals(detail.approvals); });
  for (const b of document.querySelectorAll('.starter')) b.addEventListener('click', () => { edit(`${b.textContent} `); updateSending(); });
  scrollBox.addEventListener('scroll', () => ($('jump-latest').hidden = fromBottom() < 96), { passive: true });
  new ResizeObserver(fitSpace).observe(scrollBox);
  $('jump-latest').addEventListener('click', () => scrollBox.scrollTo({ top: scrollBox.scrollHeight, behavior: 'smooth' }));
}

initChat();
screen('chat', {
  load: loadEngine,
  leave: cancelVoice,
  enter() {
    delete chat.unread;
    renderChats();
    autosize();
    if (unseen) scrollBox.scrollTop = scrollBox.scrollHeight;
    unseen = false;
  },
});
