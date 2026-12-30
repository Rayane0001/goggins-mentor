import { $, showBanner, updateBanner } from './core.js';

const backs = [];
let armed = false;
let ignore = 0;

/** Make `close` the first thing Android's Back undoes. */
export function pushBack(close) {
  backs.push(close);
  if (!armed) history.pushState(null, '');
  armed = true;
}

/** Forget a step closed another way (a tap), so Back never spends a press on it. */
export function dropBack(close) {
  const i = backs.lastIndexOf(close);
  if (i < 0) return;
  backs.splice(i, 1);
  if (!backs.length && armed) {
    ignore += 1;
    history.back();
  }
}

addEventListener('popstate', () => {
  armed = false;
  if (ignore) ignore -= 1;
  else backs.pop()?.();
  if (backs.length) {
    history.pushState(null, '');
    armed = true;
  }
});


// Each screen registers what it loads from the daemon, and what it does on being shown or left.
const screens = {};
export const screen = (name, hooks) => { screens[name] = hooks; };
let current = 'today';

/** Reload the current view; `asked` when the person pressed Refresh, who then hears why nothing can load. */
export async function refreshCurrent(asked = false) {
  if (screens[current]?.load && (asked ? updateBanner() : showBanner())) await screens[current].load();
}

/** Open a view; one opened by a tap is a step Back returns from. */
export function showView(name, { back = true } = {}) {
  closeDrawer();
  if (name === current && !document.querySelector(`#view-${name}[hidden]`)) return refreshCurrent();
  screens[current]?.leave?.();
  const from = current;
  if (back) pushBack(() => showView(from, { back: false }));
  current = name;
  // After Android kills the app, it opens where the person was.
  localStorage.setItem('goggins.view', name);
  for (const v of document.querySelectorAll('.view')) v.hidden = v.id !== `view-${name}`;
  for (const b of document.querySelectorAll('.nav-btn, .tab[data-view]')) b.toggleAttribute('aria-current', b.dataset.view === name);
  $('mobile-title').textContent = $(`view-${name}`).dataset.title;
  // The other views have no tab of their own: they sit behind More.
  $('menu-btn').toggleAttribute('data-here', !document.querySelector(`.tab[data-view="${name}"]`));
  document.dispatchEvent(new Event('viewchange'));
  screens[name]?.enter?.();
  return refreshCurrent();
}

export function closeDrawer() {
  if (!$('sidebar').hasAttribute('data-open')) return;
  setDrawer(false);
  dropBack(closeDrawer);
}

function setDrawer(open) {
  $('sidebar').toggleAttribute('data-open', open);
  $('scrim').hidden = !open;
  $('menu-btn').setAttribute('aria-expanded', String(open));
}

for (const b of document.querySelectorAll('[data-view]')) b.addEventListener('click', () => showView(b.dataset.view));
/** Open the drawer; false where the sidebar is always on screen. */
export function openDrawer() {
  if (getComputedStyle($('sidebar')).position !== 'fixed') return false;
  setDrawer(true);
  pushBack(closeDrawer);
  return true;
}

$('menu-btn').addEventListener('click', () => {
  if ($('sidebar').hasAttribute('data-open')) closeDrawer();
  else openDrawer();
});
document.addEventListener('keydown', (event) => { if (event.key === 'Escape') closeDrawer(); });
$('scrim').addEventListener('click', closeDrawer);
for (const id of ['today', 'show', 'approvals', 'memory', 'activity', 'agents', 'schedules']) $(`${id}-refresh`).addEventListener('click', () => refreshCurrent(true));
