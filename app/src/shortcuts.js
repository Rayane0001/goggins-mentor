// Desktop-wide keys from the system's shortcut settings: hold to talk to Goggins, press to stop it.
import { $, invoke } from './core.js';
import { showView } from './nav.js';
import { startVoice, stopVoice, voice } from './voice.js';

const KEY = 'goggins.shortcuts';

async function bind() {
  const btn = $('shortcuts-btn');
  btn.disabled = true;
  try {
    const keys = await invoke('shortcuts_bind');
    localStorage.setItem(KEY, 'on');
    $('shortcuts-status').textContent = `${keys}. Change them in the system's shortcut settings.`;
    btn.hidden = true;
  } catch (err) {
    localStorage.removeItem(KEY);
    $('shortcuts-status').textContent = err?.message || String(err);
  }
  btn.disabled = false;
}

function onShortcut({ id, pressed }) {
  if (id === 'stop' && pressed) document.dispatchEvent(new Event('goggins-stop'));
  if (id !== 'talk') return;
  voice.held = pressed;
  if (pressed) {
    showView('chat');
    startVoice(true);
  } else if (voice.state === 'listening') {
    stopVoice();
  }
}

async function initShortcuts() {
  const listen = window.__TAURI__?.event?.listen;
  const info = await invoke('voice_status').catch(() => null);
  if (info?.mode !== 'local' || !listen) return;
  $('shortcuts-field').hidden = false;
  $('shortcuts-btn').addEventListener('click', bind);
  await listen('shortcut', ({ payload }) => onShortcut(payload));
  // Bound before: the desktop remembers it and binds again without asking.
  if (localStorage.getItem(KEY)) bind();
}

initShortcuts();
