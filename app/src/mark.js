// The mark is the agent's face: every .mark-live drawing follows what goggins is doing.
import { $ } from './core.js';
import { isSpeaking, loudness } from './speak.js';
import { voice } from './voice.js';

// Height of the outer brow, height of the inner brow, left edge of the pupils.
const POSES = { idle: [0, 24, 36], listening: [-9, 9, 36], thinking: [8, 28, 36], speaking: [0, 22, 36], calling: [-6, 27, 36] };
const BLINK = [40, 46, 36];
const still = matchMedia('(prefers-reduced-motion: reduce)');

let pose = POSES.idle;
let calling = false;
let blinkUntil = 0;
let frame = 0;
let timer = 0;

function state() {
  if (calling) return 'calling';
  if (voice.state === 'listening') return 'listening';
  if (isSpeaking()) return 'speaking';
  return voice.state === 'transcribing' || $('agent-status').dataset.state === 'thinking' ? 'thinking' : 'idle';
}

function shape([outer, inner, pupil]) {
  const arm = (y) => Math.min(y, 48);
  const lid = (y) => Math.min(y, 59);
  return `M0 ${outer}L66 ${inner}V${arm(inner + 16)}L17 ${lid(outer + 22.5)}V59H${pupil}V48H66V76H12L0 64Z`
    + `M74 ${inner}L140 ${outer}V${Math.min(outer + 17.5, 44)}L91 ${lid(inner + 11)}V59H${pupil + 74}V44H140V64L128 76H74Z`;
}

function target(now, t) {
  const [outer, inner, pupil] = POSES[now];
  if (now === 'thinking') return [outer, inner, pupil + 9 * Math.sign(Math.sin(t / 650))];
  if (now === 'speaking') { const v = 14 * loudness(); return [outer - v, inner - v, pupil]; }
  if (now === 'calling') { const v = t % 1800 < 420 ? 9 : 0; return [outer - v, inner - v, pupil]; }
  return t < blinkUntil ? BLINK : POSES[now];
}

function draw() {
  const d = shape(pose);
  for (const p of document.querySelectorAll('.mark-live path')) if (p.getAttribute('d') !== d) p.setAttribute('d', d);
}

/** When a pose that has settled moves next, in ms: the pupils cross, the call rings, the blink ends. */
function nextMove(now, t) {
  if (now === 'thinking') return 650 * Math.PI - (t % (650 * Math.PI));
  if (now === 'calling') return t % 1800 < 420 ? 420 - (t % 1800) : 1800 - (t % 1800);
  return t < blinkUntil ? blinkUntil - t : Infinity;
}

// Work runs for minutes: frames are drawn only while the face moves, and a timer wakes it for its next move.
function step(t) {
  frame = 0;
  const now = state();
  const to = target(now, t);
  const settled = now !== 'speaking' && pose.every((v, i) => v === to[i]);
  if (settled) {
    const wait = nextMove(now, t);
    if (wait < Infinity) timer = setTimeout(updateMark, wait + 1);
    return;
  }
  pose = pose.map((v, i) => (Math.abs(to[i] - v) < 0.5 ? to[i] : v + (to[i] - v) * 0.32));
  draw();
  frame = requestAnimationFrame(step);
}

export function updateMark() {
  clearTimeout(timer);
  if (still.matches) {
    pose = POSES[state()];
    draw();
  } else {
    frame ||= requestAnimationFrame(step);
  }
}

export function setCalling(on) {
  calling = on;
  updateMark();
}

const SVG = 'http://www.w3.org/2000/svg';
/** The mark beside a message: live while its reply is being written, else at rest. */
export function markSvg(isLive) {
  const svg = document.createElementNS(SVG, 'svg');
  svg.setAttribute('class', isLive ? 'mark mark-live' : 'mark');
  svg.setAttribute('viewBox', '0 -7 140 90');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(SVG, 'path');
  path.setAttribute('d', shape(isLive ? pose : POSES.idle));
  svg.append(path);
  return svg;
}

for (const name of ['voicechange', 'speakingchange', 'statuschange', 'viewchange']) document.addEventListener(name, updateMark);

(function blink() {
  setTimeout(() => {
    if (!document.hidden && !still.matches && state() === 'idle') {
      blinkUntil = performance.now() + 130;
      updateMark();
    }
    blink();
  }, 4000 + Math.random() * 4000);
})();
updateMark();
