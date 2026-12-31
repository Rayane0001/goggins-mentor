// "Hey Goggins" on the desktop: the app listens for its name and starts a voice turn.
import { $, invoke } from './core.js';
import { showView } from './nav.js';
import { chime, isSpeaking } from './speak.js';
import { startVoice, voice } from './voice.js';

const KEY = 'goggins.wake';
const HINT = $('wake-status').textContent;

async function setWake(on) {
  const btn = $('wake-btn');
  btn.disabled = true;
  $('wake-status').textContent = on ? 'Starting…' : HINT;
  try {
    await invoke('wake_set', { enabled: on });
    localStorage.setItem(KEY, on ? 'on' : '');
    if (on) $('wake-status').textContent = 'Listening for “Hey Goggins” on this computer. Closing the window keeps Goggins in the taskbar.';
  } catch (err) {
    on = false;
    localStorage.removeItem(KEY);
    $('wake-status').textContent = err?.message || String(err);
  }
  btn.setAttribute('aria-pressed', String(on));
  btn.disabled = false;
}

// Goggins must not hear the person already talking to it; while it reads aloud, "stop Goggins" stops it.
const syncListen = () => invoke('wake_listen', {
  listenFor: voice.starting || ['waiting', 'listening', 'transcribing'].includes(voice.state) ? 'nothing' : isSpeaking() ? 'stop' : 'name',
});

async function initWake() {
  const listen = window.__TAURI__?.event?.listen;
  const info = await invoke('voice_status').catch(() => null);
  if (info?.mode !== 'local' || !listen) return;
  $('wake-field').hidden = false;
  $('wake-btn').addEventListener('click', () => setWake($('wake-btn').getAttribute('aria-pressed') !== 'true'));
  await listen('wake-status', ({ payload }) => { $('wake-status').textContent = payload; });
  await listen('wake', async () => {
    showView('chat');
    chime();
    await startVoice(true);
    syncListen();
  });
  await listen('wake-stop', () => {
    chime(false);
    document.dispatchEvent(new Event('goggins-stop'));
  });
  // The microphone went away (unplugged, audio restarted): one more try, then the reason stays shown.
  await listen('wake-off', ({ payload }) => {
    $('wake-btn').setAttribute('aria-pressed', 'false');
    $('wake-status').textContent = payload;
    setTimeout(() => localStorage.getItem(KEY) && setWake(true), 5000);
  });
  document.addEventListener('voicechange', syncListen);
  document.addEventListener('speakingchange', syncListen);
  if (localStorage.getItem(KEY)) setWake(true);
}

initWake();
