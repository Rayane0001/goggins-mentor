// Replies read aloud in the coach's voice: continuous PCM streaming with gapless WebAudio crossfade.
import { api, invoke, settings } from './core.js';

const MAX_CHARS = 600; // the daemon's limit per /speak
const MAX_STREAM_CHARS = 3500; // stay well inside the daemon's 4000-char /speak/stream limit
const FADE = 64; // ~2.67 ms at 24 kHz overlap-add crossfade between streamed PCM chunks
const PREBUFFER_SEC = 0.75; // absorb exponentially growing Mimi decoder blocks (up to 1280 ms) without underrun

let ctx = null;
let source = null;
let run = 0;
let streamSeq = 0;
let activeStreamId = null;
let activeSources = new Set();
let finishWait = null;
let speaking = false;

function setSpeaking(on) {
  if (speaking === on) return;
  speaking = on;
  if (!on) restAudio();
  document.dispatchEvent(new CustomEvent('speakingchange', { detail: { speaking } }));
}

export const isSpeaking = () => speaking;

let meter = null;
/** Where the voice plays: through a meter, so the mark can follow how loud it is. */
function output() {
  if (meter?.context !== ctx) {
    meter = ctx.createAnalyser();
    meter.fftSize = 512;
    meter.connect(ctx.destination);
  }
  return meter;
}

/** How loud the voice is right now, from 0 to 1. */
export function loudness() {
  if (!meter) return 0;
  const wave = new Float32Array(meter.fftSize);
  meter.getFloatTimeDomainData(wave);
  return Math.min(1, 4 * Math.sqrt(wave.reduce((sum, v) => sum + v * v, 0) / wave.length));
}

let restTimer = null;
// A running output renders silence for ever, a sixth of a core in the desktop web view: suspended once quiet.
function restAudio() {
  clearTimeout(restTimer);
  restTimer = setTimeout(() => { if (!speaking) ctx?.suspend(); }, 1000);
}

/** Create or resume the audio output; call it inside a click or key handler, where browsers allow sound to start. */
export function unlockAudio() {
  ctx ??= new AudioContext();
  // Always: a suspend still in flight leaves the state at "running".
  ctx.resume();
  restAudio();
}

/** A short tone: rising when Goggins starts listening, falling when it was told to stop. */
export function chime(up = true) {
  unlockAudio();
  const t = ctx.currentTime;
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.frequency.setValueAtTime(up ? 660 : 880, t);
  osc.frequency.setValueAtTime(up ? 880 : 660, t + 0.1);
  gain.gain.setValueAtTime(0.2, t);
  gain.gain.exponentialRampToValueAtTime(0.001, t + 0.25);
  osc.connect(gain).connect(ctx.destination);
  osc.start(t);
  osc.stop(t + 0.25);
}

/** The spoken sentences of a Markdown reply: code blocks skipped, marks and list bullets dropped. */
export function sentences(text) {
  const plain = String(text ?? '')
    .replace(/(`{3,}|~{3,})[\s\S]*?(\1|$)/g, '\n')
    .replace(/\[\[(?:[^\]|]*\|)?([^\]]*)\]\]/g, '$1')
    .replace(/^\s*(?:#+|>|[-*+]|\d+[.)])\s+/gm, '')
    .replace(/[*`_]/g, '');
  const parts = plain.match(/[^.!?\n]+[.!?]*/g) ?? [];
  // Voicing runs at about 0.4 s per second of speech: long sentences go by clause, so each piece is ready before the last one ends.
  const clauses = (t) => (t.length > 80 ? t.match(/.{20,}?[,;:—](?=\s|$)|.+$/gsu).map((c) => c.trim()) : [t]);
  const cap = (t) => (t.length <= MAX_CHARS ? [t] : t.match(new RegExp(`.{1,${MAX_CHARS}}(\\s|$)|.{1,${MAX_CHARS}}`, 'g')).map((c) => c.trim()));
  return parts
    .map((t) => t.trim())
    .filter((t) => /[\p{L}\p{N}]/u.test(t))
    .flatMap(clauses)
    .flatMap(cap)
    .filter(Boolean);
}

/** Full reply cleaned for continuous synthesis so intonation flows across periods without chopping. */
export function cleanSpokenText(text) {
  const stripped = String(text ?? '')
    .replace(/(`{3,}|~{3,})[\s\S]*?(\1|$)/g, '\n')
    .replace(/\[\[(?:[^\]|]*\|)?([^\]]*)\]\]/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*`_]/g, '');
  const lines = stripped
    .split(/\r?\n/)
    .map((line) => {
      const hadHeadingOrList = /^\s*(?:#+|>|[-*+]|\d+[.)])\s+/.test(line);
      const t = line.replace(/^\s*(?:#+|>|[-*+]|\d+[.)])\s+/, '').trim();
      if (!t || !/[\p{L}\p{N}]/u.test(t)) return '';
      if (hadHeadingOrList && !/[.!?:;]$/.test(t)) return `${t}.`;
      return t;
    })
    .filter(Boolean);
  return lines.join(' ').replace(/\s+/g, ' ').trim();
}

function splitStreamBlocks(cleaned, max = MAX_STREAM_CHARS) {
  if (!cleaned) return [];
  if (cleaned.length <= max) return [cleaned];
  const parts = cleaned.match(/[^.!?]+[.!?]*/g) ?? [cleaned];
  const blocks = [];
  let cur = '';
  for (const raw of parts) {
    const s = raw.trim();
    if (!s) continue;
    if (s.length > max) {
      if (cur) { blocks.push(cur); cur = ''; }
      const hard = s.match(new RegExp(`.{1,${max}}(\\s|$)|.{1,${max}}`, 'g')) ?? [s];
      for (const piece of hard) blocks.push(piece.trim());
      continue;
    }
    if (cur && cur.length + s.length + 1 > max) {
      blocks.push(cur);
      cur = s;
    } else {
      cur = cur ? `${cur} ${s}` : s;
    }
  }
  if (cur) blocks.push(cur);
  return blocks;
}

const wavBuffer = (b64) => Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)).buffer;

function pcm16ToFloat32(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  const count = Math.floor(bytes.length / 2);
  const view = new DataView(bytes.buffer, bytes.byteOffset, count * 2);
  const out = new Float32Array(count);
  for (let i = 0; i < count; i++) out[i] = view.getInt16(i * 2, true) / 32768;
  return out;
}

function concatFloat32(a, b) {
  if (!a || !a.length) return b;
  if (!b || !b.length) return a;
  const out = new Float32Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}

function play(buffer) {
  return new Promise((done) => {
    const node = ctx.createBufferSource();
    source = node;
    activeSources.add(node);
    node.buffer = buffer;
    node.connect(output());
    node.onended = () => {
      activeSources.delete(node);
      if (source === node) source = null;
      done();
    };
    node.start();
  });
}

function createScheduler(mine) {
  let nextTime = 0;
  let carry = null;
  let pending = new Float32Array(0);
  let started = false;
  let queued = [];
  let queuedSamples = 0;
  let lastRate = 24000;
  let lastNode = null;
  let lastDone = Promise.resolve();

  const scheduleBuffer = (samples, rate, advanceBy) => {
    if (mine !== run || !samples.length) return;
    const buf = ctx.createBuffer(1, samples.length, rate);
    buf.getChannelData(0).set(samples);
    const node = ctx.createBufferSource();
    node.buffer = buf;
    node.connect(output());
    activeSources.add(node);
    source = node;
    const now = ctx.currentTime;
    if (nextTime < now + 0.02) nextTime = now + (lastNode ? 0.02 : 0.04);
    const startAt = nextTime;
    nextTime = startAt + advanceBy / rate;
    lastNode = node;
    lastDone = new Promise((resolve) => {
      node.onended = () => {
        activeSources.delete(node);
        if (source === node) source = null;
        resolve();
      };
    });
    node.start(startAt);
  };

  const emitChunk = (rate, fresh) => {
    if (mine !== run || !fresh.length) return;
    lastRate = rate;
    const input = concatFloat32(pending, fresh);
    pending = new Float32Array(0);

    if (carry === null) {
      if (input.length <= FADE) {
        pending = input;
        return;
      }
      const out = input.slice();
      carry = input.slice(input.length - FADE);
      const fadeIn = Math.min(120, out.length - FADE);
      for (let k = 0; k < fadeIn; k++) out[k] *= k / Math.max(1, fadeIn - 1);
      for (let k = 0; k < FADE; k++) out[out.length - FADE + k] *= (FADE - 1 - k) / (FADE - 1);
      scheduleBuffer(out, rate, out.length - FADE);
      return;
    }

    if (input.length < FADE) {
      pending = input;
      return;
    }
    const out = new Float32Array(FADE + input.length);
    out.set(carry, 0);
    out.set(input, FADE);
    carry = input.slice(input.length - FADE);
    for (let k = 0; k < FADE; k++) out[k] *= k / (FADE - 1);
    for (let k = 0; k < FADE; k++) out[out.length - FADE + k] *= (FADE - 1 - k) / (FADE - 1);
    scheduleBuffer(out, rate, out.length - FADE);
  };

  const flushQueue = () => {
    if (started) return;
    started = true;
    const batch = queued;
    queued = [];
    queuedSamples = 0;
    for (const item of batch) emitChunk(item.rate, item.fresh);
  };

  return {
    push(rate, fresh) {
      if (mine !== run || !fresh.length) return;
      lastRate = rate;
      if (!started) {
        queued.push({ rate, fresh });
        queuedSamples += fresh.length;
        if (queuedSamples >= rate * PREBUFFER_SEC) flushQueue();
        return;
      }
      emitChunk(rate, fresh);
    },
    async finish() {
      if (mine !== run) return;
      flushQueue();
      const tail = carry ? concatFloat32(carry, pending) : pending;
      carry = null;
      pending = new Float32Array(0);
      if (tail.length > 0) {
        const out = tail.slice();
        const fi = Math.min(FADE, out.length);
        const fo = Math.min(FADE, out.length);
        for (let k = 0; k < fi; k++) out[k] *= fi > 1 ? k / (fi - 1) : 1;
        for (let k = 0; k < fo; k++) out[out.length - fo + k] *= fo > 1 ? (fo - 1 - k) / (fo - 1) : 1;
        scheduleBuffer(out, lastRate, out.length);
      }
      if (!lastNode) return;
      await new Promise((resolve) => {
        finishWait = resolve;
        lastDone.then(() => {
          if (finishWait === resolve) finishWait = null;
          resolve();
        });
      });
    },
  };
}

function isMissingStreamError(err) {
  if (err?.status === 404) return true;
  const msg = String(err?.message ?? err ?? '').toLowerCase();
  return msg.includes('not found') || msg.includes('unknown command') || msg.includes('command speak_stream');
}

async function speakStreaming(blocks, mine) {
  const Channel = window.__TAURI__.core.Channel;
  const { serverUrl, token } = settings();
  const scheduler = createScheduler(mine);
  let receivedAudio = false;

  for (const block of blocks) {
    if (mine !== run) return;
    const streamId = ++streamSeq;
    activeStreamId = streamId;
    const channel = new Channel();
    channel.onmessage = (msg) => {
      if (mine !== run || !msg?.pcm16) return;
      receivedAudio = true;
      scheduler.push(msg.rate || 24000, pcm16ToFloat32(msg.pcm16));
    };
    try {
      await invoke('speak_stream', { serverUrl, token, text: block, streamId, onChunk: channel });
    } catch (err) {
      if (mine !== run) return;
      if (!receivedAudio && isMissingStreamError(err)) throw Object.assign(err, { fallback: true });
      throw Object.assign(new Error(err?.message || String(err)), { kind: err?.kind, status: err?.status });
    } finally {
      if (activeStreamId === streamId) activeStreamId = null;
    }
  }
  await scheduler.finish();
}

async function speakLegacy(text, mine) {
  const parts = sentences(text);
  if (!parts.length) return;
  const voiced = (part) => api('POST', '/speak', { text: part }).then(({ wav }) => ctx.decodeAudioData(wavBuffer(wav)));
  let next = voiced(parts[0]);
  for (let i = 0; i < parts.length && mine === run; i++) {
    const buffer = await next;
    next = i + 1 < parts.length ? voiced(parts[i + 1]) : null;
    // Stopped before it is awaited, its failure must not surface as an unhandled rejection.
    next?.catch(() => {});
    if (mine === run) await play(buffer);
  }
}

/** Read `text` aloud, replacing whatever was playing. Rejects with the daemon's sentence when it cannot speak. */
export async function speak(text) {
  stopSpeaking();
  const mine = run;
  const cleaned = cleanSpokenText(text);
  const blocks = splitStreamBlocks(cleaned);
  if (!blocks.length) return;
  unlockAudio();
  setSpeaking(true);
  try {
    if (typeof window.__TAURI__?.core?.Channel === 'function') {
      try {
        await speakStreaming(blocks, mine);
        return;
      } catch (err) {
        if (!err?.fallback) throw err;
      }
    }
    if (mine === run) await speakLegacy(text, mine);
  } finally {
    if (mine === run) setSpeaking(false);
  }
}

/** Stop the voice now; a reply still being voiced ends without another sound. */
export function stopSpeaking() {
  run += 1;
  const sid = activeStreamId;
  activeStreamId = null;
  if (sid !== null) {
    invoke('speak_stop', { streamId: sid }).catch(() => {});
  }
  for (const node of activeSources) {
    try { node.stop(); } catch {}
    try { node.disconnect(); } catch {}
  }
  activeSources.clear();
  source = null;
  if (finishWait) {
    const resolve = finishWait;
    finishWait = null;
    resolve();
  }
  setSpeaking(false);
}
