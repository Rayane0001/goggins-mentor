// Remote / Android microphone capture, PCM16 encoding, EOS silence, early transcription, and offline STT fallback.
import { api } from './core.js';

export const ANDROID = /Android/i.test(navigator.userAgent);
export const EOS_KEY = 'goggins.eosSeconds';
export const EARLY_TX_KEY = 'goggins.earlyTranscribe';

export const silenceEndSeconds = () => {
  const v = Number(localStorage.getItem(EOS_KEY));
  return Number.isFinite(v) && v >= 0.5 && v <= 3.0 ? v : 1.2;
};

export function encodePcm16Base64(samples) {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    const s = Math.max(-1, Math.min(1, samples[i]));
    view.setInt16(i * 2, s < 0 ? s * 0x8000 : s * 0x7fff, true);
  }
  let bin = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(bin);
}

export const MIC_ERRORS = {
  NotAllowedError: ANDROID
    ? 'Microphone access is off. Allow it for goggins in Android settings (Apps, goggins, Permissions), then try again.'
    : 'Microphone access is off. Allow it for this page in the browser\'s site settings, then try again.',
  SecurityError: 'This page may not use the microphone. Open goggins from the app on your phone or computer, or type your message.',
  NotFoundError: 'No microphone found. Plug one in or turn it on, then try again.',
  OverconstrainedError: 'No microphone found. Plug one in or turn it on, then try again.',
  NotReadableError: 'The microphone is busy or did not start. Close other apps that use it, then try again.',
  AbortError: 'The microphone is busy or did not start. Close other apps that use it, then try again.',
  NotSupportedError: ANDROID
    ? 'This phone\'s web view cannot record sound. Update "Android System WebView" in the Play Store, then try again, or type your message.'
    : 'This browser cannot record sound on this page. Open the goggins app on your computer, or type your message.',
};

async function resampleTo16k(merged, sampleRate) {
  if (sampleRate === 16000) return merged;
  const targetLen = Math.max(1, Math.round((merged.length * 16000) / sampleRate));
  const off = new OfflineAudioContext(1, targetLen, 16000);
  const buf = off.createBuffer(1, merged.length, sampleRate);
  buf.copyToChannel(merged, 0);
  const bs = off.createBufferSource();
  bs.buffer = buf;
  bs.connect(off.destination);
  bs.start();
  return (await off.startRendering()).getChannelData(0);
}

/** Capture PCM from the WebView microphone; invokes `onSilence` after EOS quiet, `onLimit` when full and `onInterim` when early transcription is enabled. */
export async function startRemoteCapture({ isCancelled, onSilence, onLimit, onInterim }) {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error(MIC_ERRORS.NotSupportedError);
  let stream;
  try {
    stream = await navigator.mediaDevices.getUserMedia({ audio: true });
  } catch (err) {
    const name = err?.name === 'PermissionDeniedError' ? 'NotAllowedError' : err?.name === 'DevicesNotFoundError' ? 'NotFoundError' : err?.name;
    throw new Error(MIC_ERRORS[name] || `The microphone could not start (${err?.message || name || 'unknown error'}). Type your message instead, or try again.`);
  }

  if (isCancelled()) {
    for (const t of stream.getTracks()) t.stop();
    return null;
  }

  const AudioCtx = window.AudioContext || window.webkitAudioContext;
  const ctx = new AudioCtx();
  if (ctx.state === 'suspended') await ctx.resume();
  const source = ctx.createMediaStreamSource(stream);
  const proc = ctx.createScriptProcessor(4096, 1, 1);
  const silence = ctx.createGain();
  silence.gain.value = 0;
  const chunks = [];
  let total = 0;
  let floor = Infinity;
  let lastLoud = -1;
  let lastEarlyAt = 0;
  let earlyInFlight = false;
  const eos = silenceEndSeconds();
  const earlyEnabled = () => localStorage.getItem(EARLY_TX_KEY) === '1';

  const merge = () => {
    const merged = new Float32Array(total);
    let offset = 0;
    for (const c of chunks) {
      merged.set(c, offset);
      offset += c.length;
    }
    return merged;
  };

  proc.onaudioprocess = (e) => {
    // The computer refuses more than 5 minutes: what would pass it is dropped, never the dictation.
    const ch = e.inputBuffer.getChannelData(0).subarray(0, ctx.sampleRate * 300 - total);
    if (!ch.length) return;
    chunks.push(new Float32Array(ch));
    total += ch.length;
    const rms = Math.sqrt(ch.reduce((sum, x) => sum + x * x, 0) / ch.length);
    floor = Math.min(floor * 1.02, rms);
    if (rms > Math.max(floor * 4, 0.003)) lastLoud = total;
    if (lastLoud >= 0 && total - lastLoud > ctx.sampleRate * eos) onSilence();
    if (total >= ctx.sampleRate * 300) onLimit();
    if (earlyEnabled() && onInterim && !earlyInFlight && total - lastEarlyAt > ctx.sampleRate * 2.5 && lastLoud >= 0) {
      earlyInFlight = true;
      lastEarlyAt = total;
      resampleTo16k(merge(), ctx.sampleRate)
        .then((s) => api('POST', '/transcribe', { pcm16: encodePcm16Base64(s) }))
        .then((txt) => { if (!isCancelled() && txt?.trim()) onInterim(txt.trim()); })
        .catch(() => {})
        .finally(() => { earlyInFlight = false; });
    }
  };

  source.connect(proc);
  proc.connect(silence);
  silence.connect(ctx.destination);

  const cleanup = () => {
    proc.onaudioprocess = null;
    source.disconnect();
    proc.disconnect();
    silence.disconnect();
    for (const t of stream.getTracks()) t.stop();
  };

  return {
    cancel: () => {
      cleanup();
      ctx.close().catch(() => {});
    },
    finish: async () => {
      cleanup();
      const sampleRate = ctx.sampleRate;
      const merged = merge();
      await ctx.close().catch(() => {});
      if (merged.length === 0) return '';
      const samples = await resampleTo16k(merged, sampleRate);
      try {
        return await api('POST', '/transcribe', { pcm16: encodePcm16Base64(samples) });
      } catch (err) {
        if (err.kind === 'unreachable' && window.GogginsAndroid?.startOfflineSpeech) {
          throw new Error('Server unreachable. Tap Mic while offline after enabling Android offline speech recognition.');
        }
        if (err.status === 409 || /HTTP 409\b/.test(err.message)) {
          throw new Error('Voice model is not installed on your computer. Open goggins on your computer and download it first.');
        }
        throw err;
      }
    },
  };
}
