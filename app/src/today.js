// Today: what is owed, on the road, then what the day rests on.
import { $, api, dayName, el, inline, showError } from './core.js';
import { screen } from './nav.js';
import { enqueue } from './offline.js';
import { linkWiki, loadFile, openWiki, renderActivity } from './views.js';

const DAY = 86_400_000;
const days = (from, to) => Math.round((Date.parse(to) - Date.parse(from)) / DAY);

/** Owed is open and due by today, or with no date; an open commitment due later is only coming up. */
function stateOf(c, today) {
  if (c.status === 'kept') return 'done';
  if (c.status === 'missed') return 'failed';
  return !c.due || c.due <= today ? 'owed' : 'ahead';
}

function note(c, today) {
  if (c.status === 'kept') return 'Done today';
  if (c.status === 'missed') return 'Missed';
  if (!c.due) return 'No date set';
  const left = days(today, c.due);
  if (left < 0) return `Due ${dayName(c.due)}, ${-left} ${left === -1 ? 'day' : 'days'} late`;
  return left === 0 ? 'Due today' : left === 1 ? 'Due tomorrow' : `Due ${dayName(c.due)}`;
}

function tickButton(c) {
  const btn = el('button', 'tick');
  btn.type = 'button';
  btn.setAttribute('aria-pressed', String(c.status === 'kept'));
  btn.setAttribute('aria-label', `Done: ${c.text}`);
  btn.dataset.line = c.line;
  btn.addEventListener('click', () => setKept(c, btn));
  return btn;
}

let shown = null;

/** The road: what is owed, oldest first, what comes next, then what was closed today. */
function renderCommitments({ today, items }, fresh = null) {
  shown = { today, items };
  const order = { owed: 0, ahead: 1, failed: 2, done: 3 };
  const rows = items.filter((c) => c.status === 'open' || c.closed === today)
    .map((c) => ({ ...c, state: stateOf(c, today) }))
    .sort((a, b) => order[a.state] - order[b.state] || (a.due ?? today).localeCompare(b.due ?? today));
  const owed = rows.filter((c) => c.state === 'owed').length;
  $('view-today').toggleAttribute('data-owed', owed > 0);
  $('today-owed').textContent = owed ? `${owed} owed` : rows.some((c) => c.state === 'done') ? 'All paid' : 'All clear';

  const list = $('today-commitments');
  if (!rows.length) {
    const block = el('div', 'm-block');
    block.dataset.state = 'empty';
    block.append(el('p', 'm-prose', 'Nothing to hold you to yet. Tell Goggins what you will do, and by when.'));
    list.replaceChildren(block);
    return;
  }
  const road = el('ul', 'road');
  for (const c of rows) {
    const li = el('li');
    li.dataset.state = c.state;
    if (c.line === fresh) li.dataset.fresh = '';
    const body = el('div');
    const text = el('p', 'owed-text');
    inline(text, c.text);
    linkWiki(text);
    body.append(text, el('p', 'owed-note', note(c, today)));
    li.append(body);
    if (c.state !== 'failed') li.append(tickButton(c));
    road.append(li);
  }
  list.replaceChildren(road);
}

/** Tick or untick at once; the daemon's answer replaces the guess, and a refusal puts the old list back. */
async function setKept(c, btn) {
  const before = shown;
  const kept = c.status !== 'kept';
  const change = { line: c.line, text: c.text, kept };
  const status = $('today-status');
  status.hidden = true;
  btn.disabled = true;
  renderCommitments({
    today: before.today,
    items: before.items.map((i) => (i.line === c.line ? { ...i, status: kept ? 'kept' : 'open', closed: kept ? before.today : null } : i)),
  }, kept ? c.line : null);
  for (const b of $('today-commitments').querySelectorAll('.tick')) b.disabled = true;
  const focusBack = () => { if (document.activeElement === document.body) $('today-commitments').querySelector(`.tick[data-line="${c.line}"]`)?.focus({ preventScroll: true }); };
  try {
    renderCommitments(await api('POST', '/commitments', change));
    focusBack();
  } catch (err) {
    status.hidden = false;
    if (err.kind === 'unreachable') {
      await enqueue('POST', '/commitments', change);
      renderCommitments(shown);
      delete status.dataset.state;
      status.textContent = 'Saved on this device. It will be sent when Goggins is reachable.';
      return;
    }
    renderCommitments(before);
    status.dataset.state = 'error';
    status.textContent = err.message;
    focusBack();
  }
}

async function loadCommitments() {
  try {
    renderCommitments(await api('GET', '/commitments'));
    $('today-status').hidden = true;
  } catch (err) {
    $('view-today').removeAttribute('data-owed');
    $('today-owed').textContent = 'Today';
    showError($('today-commitments'), err);
  }
}

/** The agy subscription quota, read on the computer that runs Goggins. */
async function loadQuota() {
  const box = $('quota');
  box.textContent = '';
  box.append(el('span', 'm-status', 'Checking agy…'));
  try {
    const groups = await api('GET', '/usage');
    box.closest('.card').hidden = !groups.length;
    const list = el('dl', 'm-metrics');
    for (const g of groups) {
      for (const b of g.buckets) {
        // An untouched window has no reset time.
        const resets = b.reset_time ? ` · resets ${new Date(b.reset_time).toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit' })}` : '';
        const metric = el('div', 'm-metric');
        metric.append(
          el('dt', '', `${g.name}, ${b.window === '5h' ? '5 hours' : b.window} left${resets}`),
          el('dd', '', `${Math.round(b.remaining_fraction * 100)}%`),
        );
        list.append(metric);
      }
    }
    box.replaceChildren(list);
  } catch (err) {
    box.closest('.card').hidden = false;
    showError(box, err);
  }
}

async function loadToday() {
  loadCommitments();
  loadQuota();
  loadFile($('today-core'), 'core.md');
  try {
    renderActivity($('today-activity'), await api('GET', '/activity'), 6);
  } catch (err) {
    showError($('today-activity'), err);
  }
}

$('today-file').addEventListener('click', () => openWiki('commitments'));
screen('today', { load: loadToday });
