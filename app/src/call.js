// Tailscale notification polling (no FCM), desktop alerts, and full-screen incoming voice calls.
import { $, api, invoke, settings } from './core.js';
import { setCalling } from './mark.js';
import { showView } from './nav.js';
import { syncNow } from './offline.js';
import { speak, stopSpeaking, unlockAudio } from './speak.js';
import { startVoice } from './voice.js';

const SEEN_KEY = 'goggins.seenNotifications';
let activeCall = null;
let ringTimer = 0;
let pollTimer = 0;

function loadSeen() {
  try {
    return new Set(JSON.parse(localStorage.getItem(SEEN_KEY) || '[]'));
  } catch {
    return new Set();
  }
}

function markSeen(id) {
  const seen = loadSeen();
  seen.add(id);
  localStorage.setItem(SEEN_KEY, JSON.stringify([...seen].slice(-200)));
}

function startRingtone() {
  stopRingtone();
  const playPulse = () => {
    try {
      const ctx = new (window.AudioContext || window.webkitAudioContext)();
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.frequency.value = 520;
      gain.gain.setValueAtTime(0.08, ctx.currentTime);
      gain.gain.exponentialRampToValueAtTime(0.001, ctx.currentTime + 0.35);
      osc.connect(gain).connect(ctx.destination);
      osc.start();
      osc.stop(ctx.currentTime + 0.35);
      setTimeout(() => ctx.close().catch(() => {}), 450);
    } catch {}
  };
  playPulse();
  ringTimer = setInterval(playPulse, 1800);
}

function stopRingtone() {
  clearInterval(ringTimer);
  ringTimer = 0;
}

export function showIncomingCall(notif) {
  if (!notif) return;
  activeCall = notif;
  $('call-title').textContent = notif.title || 'Goggins';
  $('call-body').textContent = notif.body || 'Incoming voice call';
  $('call-overlay').hidden = false;
  setCalling(true);
  $('call-answer').focus();
  startRingtone();
}

function hideCall() {
  stopRingtone();
  $('call-overlay').hidden = true;
  setCalling(false);
}

async function handleNotifications(list = []) {
  const seen = loadSeen();
  // A schedule's answer comes as a notification and as a message in its chat.
  if (list.some((n) => n?.id && !seen.has(n.id) && n.kind === 'alert')) setTimeout(syncNow);
  for (const n of list) {
    if (!n?.id || seen.has(n.id)) continue;
    markSeen(n.id);
    if (n.kind === 'call') {
      showIncomingCall(n);
    } else if (n.kind === 'approval') {
      const badge = $('approvals-badge');
      if (badge) badge.hidden = false;
      $('more-badge').hidden = false;
      invoke('desktop_notify', { title: n.title || 'Approval needed', body: n.body || '' }).catch(() => {});
    } else {
      invoke('desktop_notify', { title: n.title || 'Goggins', body: n.body || '' }).catch(() => {});
    }
  }
}

$('call-answer').addEventListener('click', async () => {
  const call = activeCall;
  activeCall = null;
  hideCall();
  unlockAudio();
  if (call?.id) {
    api('POST', `/notifications/${encodeURIComponent(call.id)}/ack`).catch(() => {});
  }
  await showView('chat');
  const opening = call?.body || 'Answer me.';
  try {
    await speak(opening);
  } catch {}
  startVoice(true);
});

$('call-decline').addEventListener('click', () => {
  const call = activeCall;
  activeCall = null;
  hideCall();
  stopSpeaking();
  if (call?.id) {
    api('POST', `/notifications/${encodeURIComponent(call.id)}/ack`).catch(() => {});
  }
});

export async function checkNotifications() {
  if (!settings().token) return;
  try {
    const rows = await api('GET', '/notifications?since=0&wait=0');
    await handleNotifications(rows);
  } catch {}
}

document.addEventListener('goggins-notifications', ({ detail }) => handleNotifications(detail));
window.addEventListener('goggins-voice-trigger', async () => {
  await showView('chat');
  startVoice(true);
});

export function startNotificationPoller() {
  if (pollTimer) return;
  pollTimer = setInterval(checkNotifications, 15_000);
}
