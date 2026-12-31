// Morning show reader and offline-capable audio player.
import { $, api, el, renderText, showError } from './core.js';
import { screen } from './nav.js';

const BRIEF_CACHE_KEY = 'goggins.briefCache';
const IDB_NAME = 'goggins-cache';
const IDB_STORE = 'audio';
const memAudio = new Map();
let currentObjectUrl = null;

function openCacheDb() {
  return new Promise((resolve, reject) => {
    if (!window.indexedDB) return reject(new Error('no indexedDB'));
    const req = indexedDB.open(IDB_NAME, 1);
    req.onupgradeneeded = () => {
      if (!req.result.objectStoreNames.contains(IDB_STORE)) {
        req.result.createObjectStore(IDB_STORE);
      }
    };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function putAudio(day, b64) {
  memAudio.set(day, b64);
  try {
    const db = await openCacheDb();
    await new Promise((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, 'readwrite');
      tx.objectStore(IDB_STORE).put(b64, day);
      tx.oncomplete = resolve;
      tx.onerror = () => reject(tx.error);
    });
    db.close();
  } catch {
    if (b64.length < 200_000) {
      try { localStorage.setItem(`goggins.briefAudio.${day}`, b64); } catch {}
    }
  }
}

async function getAudio(day) {
  if (memAudio.has(day)) return memAudio.get(day);
  try {
    const db = await openCacheDb();
    const val = await new Promise((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, 'readonly');
      const req = tx.objectStore(IDB_STORE).get(day);
      req.onsuccess = () => resolve(req.result ?? null);
      req.onerror = () => reject(req.error);
    });
    db.close();
    if (val) {
      memAudio.set(day, val);
      return val;
    }
  } catch {}
  return localStorage.getItem(`goggins.briefAudio.${day}`) || null;
}

function setAudioSource(b64) {
  const player = $('show-audio');
  if (currentObjectUrl) {
    URL.revokeObjectURL(currentObjectUrl);
    currentObjectUrl = null;
  }
  if (!b64) {
    player.removeAttribute('src');
    return;
  }
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  currentObjectUrl = URL.createObjectURL(new Blob([bytes], { type: 'audio/wav' }));
  player.src = currentObjectUrl;
  player.playbackRate = Number($('show-rate').value || 1);
}

async function renderBrief(brief, offline = false, dayOverride = null) {
  const meta = $('show-meta');
  const body = $('show-brief');
  const scriptBox = $('show-script');
  const daysSelect = $('show-day');
  meta.textContent = offline ? `${brief.day} · Cached for offline playback` : brief.day;
  renderText(body, brief.brief || '');
  renderText(scriptBox, brief.script || '');
  daysSelect.textContent = '';
  const days = brief.available_days?.length ? brief.available_days : [brief.day];
  for (const d of days) {
    const opt = el('option', '', d);
    opt.value = d;
    opt.selected = d === brief.day;
    daysSelect.append(opt);
  }
  daysSelect.hidden = days.length <= 1;

  let b64 = await getAudio(brief.day);
  if (!offline && brief.has_audio && !b64) {
    try {
      const q = dayOverride ? `day=${encodeURIComponent(dayOverride)}&format=json` : 'format=json';
      const res = await api('GET', `/brief/audio?${q}`);
      if (res?.wav) {
        b64 = res.wav;
        await putAudio(brief.day, b64);
      }
    } catch {}
  }
  $('show-player-wrap').hidden = !b64;
  setAudioSource(b64);
}

async function loadShow(day = null) {
  const status = $('show-status');
  status.hidden = true;
  try {
    const q = day ? `?day=${encodeURIComponent(day)}` : '';
    const brief = await api('GET', `/brief${q}`);
    localStorage.setItem(BRIEF_CACHE_KEY, JSON.stringify(brief));
    await renderBrief(brief, false, day);
  } catch (err) {
    const cachedRaw = localStorage.getItem(BRIEF_CACHE_KEY);
    if (cachedRaw) {
      try {
        await renderBrief(JSON.parse(cachedRaw), true, day);
        return;
      } catch {}
    }
    if (err.status === 404) {
      $('show-meta').textContent = 'No morning show yet.';
      $('show-brief').replaceChildren(el('p', 'm-muted', 'Run the morning show from the computer or tap Generate now.'));
      $('show-script').textContent = '';
      $('show-player-wrap').hidden = true;
      return;
    }
    showError($('show-brief'), err);
  }
}

const mmss = (s) => `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(Math.floor(s % 60)).padStart(2, '0')}`;

/** The play button, the time, and how much of the road beside the brief has been heard. */
function renderPlayer() {
  const player = $('show-audio');
  const total = Number.isFinite(player.duration) ? player.duration : 0;
  $('show-time').textContent = `${mmss(player.currentTime)} / ${mmss(total)}`;
  $('show-seek').max = total;
  $('show-seek').value = player.currentTime;
  $('show-seek').setAttribute('aria-valuetext', $('show-time').textContent);
  $('show-play').setAttribute('aria-label', player.paused ? 'Play' : 'Pause');
  $('show-play').querySelector('use').setAttribute('href', player.paused ? '#i-play' : '#i-pause');
  $('show-brief').style.setProperty('--heard', `${total ? (100 * player.currentTime) / total : 0}%`);
}
for (const name of ['play', 'pause', 'ended', 'timeupdate', 'loadedmetadata', 'emptied']) $('show-audio').addEventListener(name, renderPlayer);
$('show-play').addEventListener('click', async () => {
  const player = $('show-audio');
  if (!player.paused) return player.pause();
  try {
    await player.play();
  } catch (err) {
    $('show-status').hidden = false;
    $('show-status').dataset.state = 'error';
    $('show-status').textContent = `Could not play the show: ${err.message}`;
  }
});
$('show-seek').addEventListener('input', () => { $('show-audio').currentTime = Number($('show-seek').value); });

$('show-day').addEventListener('change', () => loadShow($('show-day').value));
$('show-rate').addEventListener('change', () => {
  $('show-audio').playbackRate = Number($('show-rate').value || 1);
});
$('show-generate').addEventListener('click', async () => {
  const status = $('show-status');
  status.hidden = false;
  status.removeAttribute('data-state');
  status.textContent = 'Starting morning show…';
  try {
    await api('POST', '/rituals/morning');
    status.textContent = 'Morning show queued. Refresh once it finishes.';
  } catch (err) {
    status.dataset.state = 'error';
    status.textContent = err.message;
  }
});

screen('show', { load: () => loadShow() });
