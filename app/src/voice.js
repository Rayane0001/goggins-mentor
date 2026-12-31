import { $, api, invoke, updateBanner } from './core.js';
import { isSpeaking, stopSpeaking, unlockAudio } from './speak.js';
import { silenceEndSeconds, startRemoteCapture } from './voice-capture.js';

// ── Voice ─────────────────────────────────────────────────────────

export const voice = {
  mode: null,       // 'local' | 'remote'
  state: 'idle',    // 'idle' | 'waiting' | 'listening' | 'transcribing' | 'missing' | 'downloading' | 'error'
  percent: 0,
  error: '',
  starting: false,
  runId: 0,
  before: '',
  after: '',
  turn: false,      // started on an empty composer: the transcript is sent as it is, by itself
  heardAt: 0,       // when the desktop dictation last heard speech
  handsFree: false, // no button to press (wake word, call, assistant gesture): a pause ends the turn
  held: false,      // a held talk shortcut ends the turn on release, not on a pause
  finals: [],
  interim: '',
  recorder: null,
  listenersReady: false,
};

function composeVoiceText(before, chunk, after) {
  const clean = chunk.trim();
  if (!clean) return { text: before + after, caret: before.length };
  const prefix = before.length > 0 && !/\s$/.test(before) ? ' ' : '';
  const suffix = after.length > 0 && !/^\s/.test(after) ? ' ' : '';
  return {
    text: `${before}${prefix}${clean}${suffix}${after}`,
    caret: before.length + prefix.length + clean.length,
  };
}

function syncComposerFromVoice(moveCaret = false) {
  const chunk = [...voice.finals, voice.interim].filter(Boolean).join(' ');
  const { text, caret } = composeVoiceText(voice.before, chunk, voice.after);
  const input = $('prompt-input');
  input.value = text;
  if (moveCaret) input.setSelectionRange(caret, caret);
}

export function renderVoiceUi() {
  const bar = $('voice-bar');
  const status = $('voice-status');
  const dl = $('voice-download');
  const mic = $('mic-btn');
  const micLabel = $('mic-label');

  const active = ['waiting', 'listening', 'transcribing'].includes(voice.state);
  const busy = voice.starting || voice.state === 'waiting' || voice.state === 'transcribing';

  mic.disabled = busy;
  mic.setAttribute('aria-pressed', String(voice.state === 'listening'));
  if (busy) mic.setAttribute('aria-busy', 'true');
  else mic.removeAttribute('aria-busy');
  mic.setAttribute('aria-label', voice.state === 'listening' ? 'Stop voice input' : 'Start voice input');
  micLabel.textContent = voice.state === 'listening' ? 'Stop' : voice.state === 'transcribing' ? 'Transcribing…' : 'Mic';
  // The chat decides Send from this and its own pending reply.
  document.dispatchEvent(new Event('voicechange'));

  status.removeAttribute('data-state');
  dl.hidden = true;
  dl.disabled = false;
  dl.removeAttribute('aria-busy');
  dl.textContent = 'Download voice model';

  // Idle, the bar says when a reply is being read aloud, with the way to stop it.
  $('speak-stop').hidden = voice.state !== 'idle' || !isSpeaking();
  if (voice.state === 'idle') {
    bar.hidden = !isSpeaking();
    status.textContent = isSpeaking() ? 'Reading aloud' : '';
    return;
  }

  bar.hidden = false;
  if (voice.state === 'waiting') {
    status.textContent = 'Waiting for the microphone…';
  } else if (voice.state === 'listening') {
    status.textContent = 'Listening';
  } else if (voice.state === 'transcribing') {
    status.textContent = 'Transcribing…';
  } else if (voice.state === 'missing') {
    status.textContent = 'Offline voice model not installed (~670 MB).';
    dl.hidden = false;
  } else if (voice.state === 'downloading') {
    status.textContent = `Downloading voice model (${voice.percent}%)…`;
    dl.hidden = false;
    dl.disabled = true;
    dl.setAttribute('aria-busy', 'true');
    dl.textContent = `Downloading… ${voice.percent}%`;
  } else if (voice.state === 'error') {
    status.dataset.state = 'error';
    status.textContent = voice.error;
  }
}

/** A pause ends only a hands-free turn: the mic button and a held shortcut listen until the user stops them. */
function onSilence() {
  if (voice.handsFree && !voice.held) stopVoice();
}

function onLocalVoiceEvent(ev) {
  if (!ev || !['waiting', 'listening', 'transcribing'].includes(voice.state)) return;
  // Words said right after "Hey Goggins" arrive with no level of their own: the silence that ends the turn counts from here.
  if (ev.text?.trim()) voice.heardAt ||= Date.now();
  if (ev.kind === 'level') {
    // learn-voice reports 0 in silence.
    if (ev.level > 0) voice.heardAt = Date.now();
    else if (voice.heardAt && Date.now() - voice.heardAt > silenceEndSeconds() * 1000) onSilence();
  } else if (ev.kind === 'interim') {
    voice.interim = (ev.text || '').trim();
    syncComposerFromVoice();
  } else if (ev.kind === 'final') {
    const t = (ev.text || '').trim();
    if (t) voice.finals.push(t);
    voice.interim = '';
    syncComposerFromVoice();
  } else if (ev.kind === 'error') {
    voice.interim = '';
    if (ev.error_kind === 'model_missing') {
      voice.state = 'missing';
    } else {
      voice.state = 'error';
      voice.error = ev.message || 'Voice dictation failed.';
    }
    renderVoiceUi();
  }
}

async function ensureVoiceMode() {
  let info;
  try {
    info = await invoke('voice_status');
  } catch {
    // No voice of its own here (a browser): the microphone goes through the daemon, as on the phone.
    info = { mode: 'remote' };
  }
  voice.mode = info.mode;
  if (voice.mode === 'local' && !voice.listenersReady) {
    voice.listenersReady = true;
    const listen = window.__TAURI__?.event?.listen;
    if (listen) {
      await listen('voice-event', ({ payload }) => onLocalVoiceEvent(payload));
      await listen('voice-progress', ({ payload }) => {
        if (voice.state === 'downloading') {
          voice.percent = Math.max(0, Math.min(100, Math.round(payload?.percent ?? 0)));
          renderVoiceUi();
        }
      });
    }
  }
  return info;
}

async function startAndroidCapture(run) {
  const rec = await startRemoteCapture({
    isCancelled: () => voice.runId !== run,
    onSilence,
    onLimit: stopVoice,
    onInterim: (text) => {
      if (voice.state === 'listening') {
        voice.interim = text;
        syncComposerFromVoice();
      }
    },
  });
  if (rec) voice.recorder = rec;
}

/** Start dictating; a hands-free turn ends on a pause and sends what is said by itself even over a draft. */
export async function startVoice(handsFree = false) {
  if (voice.starting || voice.state === 'listening' || voice.state === 'transcribing' || voice.state === 'downloading') return;
  // Before the reply being read is silenced: the wake word must see a turn starting, not Goggins idle.
  voice.starting = true;
  stopSpeaking();
  // The reply to a voice turn is spoken later, outside this click: sound is only allowed to start here.
  unlockAudio();
  renderVoiceUi();
  let run = voice.runId;
  try {
    const info = await ensureVoiceMode();
    if (voice.mode === 'local') {
      if (info.model?.status === 'missing') {
        voice.state = 'missing';
        renderVoiceUi();
        $('voice-download').focus();
        return;
      }
      if (info.model?.status === 'downloading') {
        voice.state = 'downloading';
        voice.percent = info.model.percent ?? 0;
        renderVoiceUi();
        return;
      }
    } else if (!updateBanner()) {
      voice.state = 'error';
      voice.error = 'Add the pairing key in Settings first.';
      renderVoiceUi();
      return;
    }

    const input = $('prompt-input');
    const val = input.value;
    const start = input.selectionStart ?? val.length;
    const end = input.selectionEnd ?? val.length;
    voice.before = val.slice(0, start);
    voice.after = val.slice(end);
    voice.handsFree = handsFree;
    voice.turn = handsFree || !val.trim();
    voice.heardAt = 0;
    voice.finals = [];
    voice.interim = '';
    run = ++voice.runId;
    // Not "Listening" until the microphone really records: the permission dialog may still be open.
    voice.state = 'waiting';
    renderVoiceUi();

    if (voice.mode === 'local') await invoke('voice_start');
    else await startAndroidCapture(run);
    if (voice.runId !== run) {
      // Cancelled while the microphone was opening: close what just opened.
      if (voice.mode === 'local') await invoke('voice_cancel').catch(() => {});
      voice.recorder?.cancel();
      voice.recorder = null;
      return;
    }
    voice.state = 'listening';
  } catch (err) {
    if (voice.runId !== run) return;
    const msg = err?.message || String(err);
    if (voice.mode === 'local' && /model not installed/i.test(msg)) {
      voice.state = 'missing';
    } else {
      voice.state = 'error';
      voice.error = msg;
    }
    renderVoiceUi();
  } finally {
    voice.starting = false;
    renderVoiceUi();
  }
}

export async function stopVoice() {
  if (voice.state !== 'listening') return;
  const run = voice.runId;
  voice.state = 'transcribing';
  renderVoiceUi();
  try {
    let transcript = '';
    if (voice.mode === 'local') {
      transcript = await invoke('voice_stop');
    } else {
      const rec = voice.recorder;
      voice.recorder = null;
      if (rec) transcript = await rec.finish();
    }
    if (voice.runId !== run) return;
    const clean = (transcript || '').trim();
    voice.interim = '';
    if (voice.turn) voice.finals = [];
    else if (clean) voice.finals = [clean];
    syncComposerFromVoice(true);
    voice.state = 'idle';
    renderVoiceUi();
    $('prompt-input').focus();
    if (clean && voice.turn) document.dispatchEvent(new CustomEvent('voiceturn', { detail: { text: clean } }));
  } catch (err) {
    if (voice.runId !== run) return;
    voice.interim = '';
    const msg = err?.message || String(err);
    if (voice.mode === 'local' && /model not installed/i.test(msg)) {
      voice.state = 'missing';
    } else {
      voice.state = 'error';
      voice.error = msg;
    }
    renderVoiceUi();
  }
}

export async function cancelVoice() {
  if (voice.state !== 'listening' && voice.state !== 'waiting') return;
  voice.runId += 1;
  voice.interim = '';
  syncComposerFromVoice(true);
  voice.state = 'idle';
  renderVoiceUi();
  if (voice.mode === 'local') {
    await invoke('voice_cancel').catch(() => {});
  } else {
    const rec = voice.recorder;
    voice.recorder = null;
    rec?.cancel();
  }
  $('prompt-input').focus();
}

async function downloadVoiceModel() {
  if (voice.state === 'downloading') return;
  voice.state = 'downloading';
  voice.percent = 0;
  renderVoiceUi();
  try {
    await invoke('voice_download_model');
    voice.state = 'idle';
    renderVoiceUi();
    $('mic-btn').focus();
  } catch (err) {
    voice.state = 'error';
    voice.error = err?.message || String(err);
    renderVoiceUi();
  }
}

function initVoice() {
  $('mic-btn').addEventListener('click', () => (voice.state === 'listening' ? stopVoice() : startVoice()));
  $('voice-download').addEventListener('click', downloadVoiceModel);
  $('speak-stop').addEventListener('click', stopSpeaking);
  document.addEventListener('speakingchange', renderVoiceUi);
  $('view-chat').addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && (voice.state === 'listening' || voice.state === 'waiting')) {
      event.preventDefault();
      cancelVoice();
    } else if (event.key === 'Escape' && isSpeaking()) {
      event.preventDefault();
      stopSpeaking();
    }
  });
}

initVoice();
