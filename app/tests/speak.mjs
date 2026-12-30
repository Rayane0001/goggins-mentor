// Headless check of replies read aloud against a mocked /speak: `node app/tests/speak.mjs`.
import { chromium, VIEWPORTS, openApp, check, assert, finish } from './mock.mjs';

const browser = await chromium.launch({ args: ['--autoplay-policy=no-user-gesture-required'] });
const { ctx, page, errors } = await openApp(browser, VIEWPORTS[1]);
const g = 'speak';

// /speak answers after 150 ms with 0.3 s of tone, records what it was asked and how many asks overlapped.
await page.evaluate(() => {
  const wav = (() => {
    const rate = 22050, n = Math.round(rate * 0.3), view = new DataView(new ArrayBuffer(44 + n * 2));
    const text = (o, s) => [...s].forEach((c, i) => view.setUint8(o + i, c.charCodeAt(0)));
    text(0, 'RIFF'); view.setUint32(4, 36 + n * 2, true); text(8, 'WAVEfmt '); view.setUint32(16, 16, true);
    view.setUint16(20, 1, true); view.setUint16(22, 1, true); view.setUint32(24, rate, true); view.setUint32(28, rate * 2, true);
    view.setUint16(32, 2, true); view.setUint16(34, 16, true); text(36, 'data'); view.setUint32(40, n * 2, true);
    for (let i = 0; i < n; i++) view.setInt16(44 + i * 2, Math.sin(i / 8) * 8000, true);
    return btoa(String.fromCharCode(...new Uint8Array(view.buffer)));
  })();
  Object.assign(window, { __spoken: [], __inFlight: 0, __maxInFlight: 0, __speakFail: null });
  const orig = window.__TAURI__.core.invoke;
  window.__TAURI__.core.invoke = async (cmd, a) => {
    if (cmd !== 'daemon_request' || a.path !== '/speak') return orig(cmd, a);
    window.__spoken.push(a.body.text);
    window.__maxInFlight = Math.max(window.__maxInFlight, ++window.__inFlight);
    await new Promise((r) => setTimeout(r, 150));
    window.__inFlight -= 1;
    if (window.__speakFail) throw { kind: 'http', status: 500, message: window.__speakFail };
    return { wav };
  };
});
const reset = () => page.evaluate(() => Object.assign(window, { __spoken: [], __maxInFlight: 0, __speakFail: null }));

await check(g, 'sentences drop code, marks and bullets', async () => {
  const got = await page.evaluate(async () => (await import('./speak.js')).sentences(
    '# Plan\nDo the **hard** thing first. Then `rest`!\n\n- run 5 km\n1. see [[people/bob|Bob]]\n```sh\nrm -rf x\n```\nWhy?'));
  const want = ['Plan', 'Do the hard thing first.', 'Then rest!', 'run 5 km', 'see Bob', 'Why?'];
  assert(JSON.stringify(got) === JSON.stringify(want), JSON.stringify(got));
  const long = await page.evaluate(async () => (await import('./speak.js')).sentences('word '.repeat(300)));
  assert(long.length === 3 && long.every((s) => s.length <= 600), long.map((s) => s.length).join(','));
  const opening = await page.evaluate(async () => (await import('./speak.js')).sentences(
    'First thing tomorrow morning, sit down, put the five facts you owe me on the table—dates, money, roles—and lock in your hours. Then go.'));
  assert(JSON.stringify(opening) === JSON.stringify(['First thing tomorrow morning,', 'sit down, put the five facts you owe me on the table—dates,', 'money, roles—and lock in your hours.', 'Then go.']), JSON.stringify(opening));
  const unbroken = await page.evaluate(async () => (await import('./speak.js')).sentences('x'.repeat(1300)));
  assert(unbroken.map((s) => s.length).join(',') === '600,600,100', unbroken.map((s) => s.length).join(','));
});

await check(g, 'speaks every sentence in order, voicing one ahead, then reports it stopped', async () => {
  await reset();
  const r = await page.evaluate(async () => {
    const m = await import('./speak.js');
    const events = [];
    document.addEventListener('speakingchange', (e) => events.push(e.detail.speaking));
    const t0 = performance.now();
    await m.speak('One. Two. Three.');
    return { events, ms: performance.now() - t0, spoken: window.__spoken, max: window.__maxInFlight, now: m.isSpeaking() };
  });
  assert(JSON.stringify(r.spoken) === '["One.","Two.","Three."]', JSON.stringify(r.spoken));
  assert(r.max === 1 || r.max === 2, `in flight ${r.max}`);
  assert(r.ms >= 900 && r.ms < 2500, `took ${Math.round(r.ms)} ms`);
  assert(JSON.stringify(r.events) === '[true,false]' && !r.now, JSON.stringify(r.events));
});

await check(g, 'the audio output is suspended once quiet and comes back for the next reply', async () => {
  await reset();
  const r = await page.evaluate(async () => {
    const m = await import('./speak.js');
    const make = AudioContext.prototype.createBufferSource;
    let used;
    AudioContext.prototype.createBufferSource = function () { used = this; return make.call(this); };
    await m.speak('One.');
    await new Promise((res) => setTimeout(res, 1500));
    const rested = used.state;
    await m.speak('Two.');
    AudioContext.prototype.createBufferSource = make;
    return { rested, spoken: window.__spoken };
  });
  assert(r.rested === 'suspended', `output left ${r.rested}`);
  assert(r.spoken.length === 2, JSON.stringify(r.spoken));
});

await check(g, 'stop silences it at once and voices nothing more', async () => {
  await reset();
  const r = await page.evaluate(async () => {
    const m = await import('./speak.js');
    const done = m.speak('One. Two. Three. Four.');
    await new Promise((res) => setTimeout(res, 250));
    m.stopSpeaking();
    const t0 = performance.now();
    await done;
    const ms = performance.now() - t0;
    const asked = window.__spoken.length;
    await new Promise((res) => setTimeout(res, 600));
    return { ms, asked, later: window.__spoken.length, now: m.isSpeaking() };
  });
  assert(r.ms < 250, `ended ${Math.round(r.ms)} ms after stop`);
  assert(r.later === r.asked && r.asked <= 2, `asked ${r.asked} then ${r.later}`);
  assert(!r.now, 'still speaking');
});

await check(g, 'a daemon failure rejects with its sentence', async () => {
  await reset();
  const msg = await page.evaluate(async () => {
    window.__speakFail = 'espeak-ng is not installed. Install the espeak-ng package.';
    const m = await import('./speak.js');
    try { await m.speak('Hello there.'); return 'resolved'; } catch (e) { return e.message; }
  });
  assert(msg === 'espeak-ng is not installed. Install the espeak-ng package.', msg);
  assert(!(await page.evaluate(async () => (await import('./speak.js')).isSpeaking())), 'still speaking after a failure');
});

await check(g, 'nothing to say makes no request', async () => {
  await reset();
  const n = await page.evaluate(async () => { await (await import('./speak.js')).speak('```\ncode only\n```'); return window.__spoken.length; });
  assert(n === 0, `${n} requests`);
});

await check(g, 'cleanSpokenText strips code, links, marks and punctuates bare lines', async () => {
  const got = await page.evaluate(async () => (await import('./speak.js')).cleanSpokenText(
    '# Morning Plan\nDo the **hard** thing first. Check [docs](https://example.com) and [[people/bob|Bob]]!\n\n- run 5 km\n```sh\nrm -rf x\n```\nWhy?'));
  const want = 'Morning Plan. Do the hard thing first. Check docs and Bob! run 5 km. Why?';
  assert(got === want, JSON.stringify(got));
});

await check(g, 'streams whole reply in one speak_stream call and stops via speak_stop', async () => {
  const r = await page.evaluate(async () => {
    const origInvoke = window.__TAURI__.core.invoke;
    const origChannel = window.__TAURI__.core.Channel;
    const sent = [];
    const stopped = [];
    const makePcmB64 = (n) => {
      const buf = new ArrayBuffer(n * 2);
      const view = new DataView(buf);
      for (let i = 0; i < n; i++) view.setInt16(i * 2, Math.round(Math.sin(i / 8) * 6000), true);
      return btoa(String.fromCharCode(...new Uint8Array(buf)));
    };
    window.__TAURI__.core.Channel = class MockChannel {
      constructor() { this.onmessage = null; }
    };
    window.__TAURI__.core.invoke = async (cmd, args) => {
      if (cmd === 'speak_stream') {
        sent.push(args.text);
        const chunk = makePcmB64(2400);
        args.onChunk.onmessage({ rate: 24000, pcm16: chunk });
        args.onChunk.onmessage({ rate: 24000, pcm16: chunk });
        await new Promise((res) => setTimeout(res, 100));
        return null;
      }
      if (cmd === 'speak_stop') {
        stopped.push(args.streamId);
        return null;
      }
      return origInvoke(cmd, args);
    };
    try {
      const m = await import('./speak.js');
      await m.speak('Stop lying. You had two hours tonight. Stay hard!');
      const p = m.speak('First line. Second line. Third line.');
      m.stopSpeaking();
      await p;
      return { sent, stopped, speaking: m.isSpeaking() };
    } finally {
      window.__TAURI__.core.invoke = origInvoke;
      window.__TAURI__.core.Channel = origChannel;
    }
  });
  assert(r.sent.length === 2, JSON.stringify(r.sent));
  assert(r.sent[0] === 'Stop lying. You had two hours tonight. Stay hard!', JSON.stringify(r.sent[0]));
  assert(r.stopped.length === 1, JSON.stringify(r.stopped));
  assert(!r.speaking, 'still speaking after stop');
});

await check(g, 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
await ctx.close();
await finish(browser);
