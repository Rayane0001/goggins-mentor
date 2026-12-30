// Requests goggins runs by itself: when, what, and the chat its answers land in.
import { $, api, confirmButton, el, showError } from './core.js';
import { openChat, newChat } from './chat.js';
import { refreshCurrent, screen } from './nav.js';
import { syncNow } from './offline.js';
import { chats } from './store.js';

const DAYS = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
const NAMES = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];
const EVERY = [['*-*-*', 'Every day'], ['Mon..Fri', 'Monday to Friday'], ...DAYS.map((d, i) => [d, `Every ${NAMES[i]}`]), ['hourly', 'Every hour']];

/** A calendar expression in words, when it is one this screen writes; else as it is. */
function inWords(calendar) {
  if (calendar === 'hourly') return 'Every hour';
  // goggins writes the long form systemd prints: `Mon *-*-* 07:00:00`.
  const [, days = '*-*-*', time] = calendar.match(/^(?:(\S+) )?(?:\*-\*-\* )?(\d\d:\d\d)(?::00)?$/) ?? [];
  const every = EVERY.find(([v]) => v === days)?.[1];
  return time && every ? `${every} at ${time}` : calendar;
}

const moment = (ts) => new Date(ts * 1000).toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', hour: '2-digit', minute: '2-digit' });

function button(text, onClick) {
  const b = el('button', 'm-btn m-btn--small', text);
  b.type = 'button';
  b.addEventListener('click', onClick);
  return b;
}

function row(s) {
  const li = el('li', 'schedule');
  const error = el('p', 'm-error');
  error.setAttribute('role', 'alert');
  const act = async (path, method = 'POST', body = null) => {
    error.textContent = '';
    try {
      await api(method, `/schedules/${encodeURIComponent(s.id)}${path}`, body);
      return true;
    } catch (err) {
      error.textContent = err.message;
      return false;
    }
  };
  const text = el('div', 'set-text');
  const title = el('b', '', s.title);
  title.id = `schedule-${s.id}`;
  text.append(title, el('span', 'm-hint', `${inWords(s.calendar)}. ${!s.enabled ? 'Paused' : s.next ? `Next: ${moment(s.next)}` : 'Its times are past'}`));
  const sw = el('button', 'sw');
  sw.type = 'button';
  sw.setAttribute('aria-pressed', String(s.enabled));
  sw.setAttribute('aria-labelledby', title.id);
  sw.addEventListener('click', async () => {
    sw.disabled = true;
    if (await act('', 'PUT', { enabled: !s.enabled })) refreshCurrent();
    sw.disabled = false;
  });
  const head = el('div', 'schedule-head');
  head.append(text, sw);
  const tools = el('div', 'schedule-tools');
  const now = button('Run now', async () => {
    now.disabled = true;
    now.textContent = (await act('/run')) ? 'Running' : 'Run now';
    now.disabled = now.textContent === 'Running';
  });
  tools.append(now);
  const talk = chats.find((c) => c.id === `schedule-${s.id}`);
  if (talk) tools.append(button('Open its chat', () => openChat(talk)));
  tools.append(confirmButton('Remove', 'Confirm remove', async () => { if (await act('/remove')) refreshCurrent(); }));
  li.append(head);
  if (s.prompt !== s.title) li.append(el('p', 'schedule-ask', s.prompt));
  li.append(tools, error);
  return li;
}

async function load() {
  try {
    const [list] = await Promise.all([api('GET', '/schedules'), syncNow()]);
    $('schedules-list').replaceChildren(...list.map(row));
    $('schedules-empty').hidden = list.length > 0;
  } catch (err) {
    showError($('schedules-list'), err);
  }
}

$('schedule-days').append(...EVERY.map(([value, text]) => Object.assign(el('option', '', text), { value })));
$('schedule-days').addEventListener('change', () => ($('schedule-time-field').hidden = $('schedule-days').value === 'hourly'));
$('schedule-ask').addEventListener('click', () => newChat('Every '));
$('schedule-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const days = $('schedule-days').value;
  const prompt = $('schedule-prompt').value.trim();
  const line = prompt.split('\n')[0];
  const save = $('schedule-save');
  save.disabled = true;
  $('schedule-error').hidden = true;
  try {
    await api('POST', '/schedules', {
      title: $('schedule-title').value.trim() || (line.length > 48 ? `${line.slice(0, 47)}…` : line),
      calendar: days === 'hourly' ? days : `${days} ${$('schedule-time').value}`,
      prompt,
    });
    event.target.reset();
    $('schedule-time-field').hidden = false;
    $('schedule-new').open = false;
    await load();
  } catch (err) {
    $('schedule-error').textContent = err.message;
    $('schedule-error').hidden = false;
  }
  save.disabled = false;
});

screen('schedules', { load });
