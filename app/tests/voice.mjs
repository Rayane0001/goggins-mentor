// Headless check of voice input in the app against the mocked daemon: `node app/tests/voice.mjs`.
import { chromium, VIEWPORTS, openApp, check, assert, T, finish } from './mock.mjs';

const browser = await chromium.launch();
for (const vp of VIEWPORTS) {
  const g = vp.label;
  const { ctx, page, errors, go } = await openApp(browser, vp);
  const input = page.locator('#prompt-input');
  // ── voice checks ──
  await go('chat');
  // The phone path: the webview asks for the microphone, the daemon transcribes.
  await page.evaluate(() => {
    const orig = window.__TAURI__.core.invoke;
    // As outside the native app: no voice of its own, so the phone path through the daemon.
    window.__TAURI__.core.invoke = (cmd, a) => (cmd === 'voice_status' ? Promise.reject('voice_status is only available in the native app') : orig(cmd, a));
    navigator.mediaDevices.getUserMedia = () => new Promise((ok, no) => { window.__grant = ok; window.__deny = no; });
  });
  const voiceStatus = page.locator('#voice-status');
  await check(g, 'voice: no "Listening" while the permission dialog is open', async () => {
    await input.fill('');
    await page.click('#mic-btn', T);
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    assert(await page.locator('#mic-btn').isDisabled(), 'mic enabled while waiting');
    await page.evaluate(() => window.__deny(new DOMException('denied', 'NotAllowedError')));
    await voiceStatus.getByText('Microphone access is off').waitFor(T);
    assert(!/native app/.test(await voiceStatus.innerText()), 'raw invoke error shown');
    assert(!(await page.locator('#mic-btn').isDisabled()), 'mic still disabled after a denial');
  });
  await check(g, 'voice: granted, it listens, and Stop puts the transcript in the draft', async () => {
    await input.fill('Note:');
    await page.click('#mic-btn', T);
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    await page.evaluate(() => {
      const ctx = new AudioContext();
      const osc = ctx.createOscillator();
      const dest = ctx.createMediaStreamDestination();
      osc.connect(dest); osc.start();
      window.__grant(dest.stream);
    });
    await voiceStatus.getByText('Listening').waitFor(T);
    await page.waitForTimeout(600);
    await page.click('#mic-btn', T);
    await page.waitForFunction(() => document.getElementById('prompt-input').value === 'Note: hello from the mic', null, T);
    assert(await page.evaluate(() => window.__pcm > 0), 'no audio sent');
    assert(await page.locator('#voice-bar').isHidden(), 'voice bar still shown');
    await input.fill('');
  });
  await check(g, 'voice: the mic stays on through a long pause until Stop is pressed', async () => {
    await input.fill('');
    await page.click('#mic-btn', T);
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    await page.evaluate(() => {
      const ctx = new AudioContext();
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      const dest = ctx.createMediaStreamDestination();
      gain.gain.setValueAtTime(0, ctx.currentTime);
      gain.gain.setValueAtTime(0.5, ctx.currentTime + 0.4);
      gain.gain.setValueAtTime(0, ctx.currentTime + 0.9);
      osc.connect(gain).connect(dest); osc.start();
      window.__grant(dest.stream);
    });
    await voiceStatus.getByText('Listening').waitFor(T);
    await page.waitForTimeout(3200);
    assert((await voiceStatus.textContent()) === 'Listening', 'a pause ended the dictation');
    await input.press('Escape');
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
  });
  await check(g, 'voice: a mic left on stops by itself within the 5 minutes the computer accepts', async () => {
    await input.fill('Long:');
    await page.evaluate(() => {
      window.__make ??= AudioContext.prototype.createScriptProcessor;
      AudioContext.prototype.createScriptProcessor = function (...a) { return (window.__proc = window.__make.apply(this, a)); };
    });
    await page.click('#mic-btn', T);
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    await page.evaluate(() => window.__grant(new AudioContext().createMediaStreamDestination().stream));
    await voiceStatus.getByText('Listening').waitFor(T);
    // Five minutes of sound in one block, rather than five minutes of test.
    await page.evaluate(() => {
      const block = new Float32Array(window.__proc.context.sampleRate * 300);
      window.__proc.onaudioprocess({ inputBuffer: { getChannelData: () => block } });
    });
    await page.waitForFunction(() => document.getElementById('prompt-input').value === 'Long: hello from the mic', null, { timeout: 15000 });
    assert((await page.evaluate(() => window.__pcm)) <= Math.ceil(16000 * 300 * 2 / 3) * 4, 'more than five minutes sent');
    await input.fill('');
  });
  await check(g, 'voice: a hands-free turn ends on a pause after speech and sends the words', async () => {
    await input.fill('');
    await page.evaluate(() => {
      window.__turns = [];
      document.addEventListener('voiceturn', (e) => window.__turns.push(e.detail.text));
    });
    await page.evaluate(() => window.dispatchEvent(new Event('goggins-voice-trigger')));
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    // Quiet, half a second of voice, then quiet for good.
    await page.evaluate(() => {
      const ctx = new AudioContext();
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      const dest = ctx.createMediaStreamDestination();
      gain.gain.setValueAtTime(0, ctx.currentTime);
      gain.gain.setValueAtTime(0.5, ctx.currentTime + 0.4);
      gain.gain.setValueAtTime(0, ctx.currentTime + 0.9);
      osc.connect(gain).connect(dest); osc.start();
      window.__grant(dest.stream);
    });
    await voiceStatus.getByText('Listening').waitFor(T);
    const listening = Date.now();
    await page.waitForFunction(() => window.__turns.length === 1, null, { timeout: 6000 });
    const after = Date.now() - listening;
    assert(after > 1500 && after < 4500, `ended ${after} ms after listening began`);
    assert((await page.evaluate(() => window.__turns[0])) === 'hello from the mic', 'wrong turn text');
    assert((await input.inputValue()) === '', 'the turn was left in the composer');
    assert(!/Listening|Transcribing/.test(await voiceStatus.textContent()), 'still listening after the turn');
    await page.evaluate(async () => (await import('./speak.js')).stopSpeaking());
  });
  await check(g, 'voice: a reply read aloud shows in the bar, and its button or Escape stops it', async () => {
    const speakHung = () => page.evaluate(async () => {
      const orig = window.__TAURI__.core.invoke;
      window.__TAURI__.core.invoke = (cmd, a) => (a?.path === '/speak' ? new Promise(() => {}) : orig(cmd, a));
      (await import('./speak.js')).speak('A long reply.');
      window.__TAURI__.core.invoke = orig;
    });
    await speakHung();
    await voiceStatus.getByText('Reading aloud').waitFor(T);
    await page.click('#speak-stop', T);
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
    await speakHung();
    await voiceStatus.getByText('Reading aloud').waitFor(T);
    await input.press('Escape');
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
  });
  await check(g, 'voice: the mic silences a reply being read aloud', async () => {
    const speaking = await page.evaluate(async () => {
      const orig = (window.__unhung = window.__TAURI__.core.invoke);
      window.__TAURI__.core.invoke = (cmd, a) => (a?.path === '/speak' ? new Promise(() => {}) : orig(cmd, a));
      const m = await import('./speak.js');
      m.speak('A long reply.');
      return m.isSpeaking();
    });
    assert(speaking, 'reply not speaking before the mic');
    await page.click('#mic-btn', T);
    assert(!(await page.evaluate(async () => (await import('./speak.js')).isSpeaking())), 'still speaking after the mic');
    await input.press('Escape');
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
    // The cancelled start still waits on its permission dialog: answer it so the next start is free.
    await page.evaluate(() => window.__grant(new AudioContext().createMediaStreamDestination().stream));
    await page.waitForFunction(() => !document.getElementById('mic-btn').disabled, null, T);
    await page.evaluate(() => { window.__TAURI__.core.invoke = window.__unhung; });
  });
  await check(g, 'voice: Escape while waiting cancels and releases the microphone', async () => {
    await page.click('#mic-btn', T);
    await voiceStatus.getByText('Waiting for the microphone').waitFor(T);
    await input.press('Escape');
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
    const stopped = await page.evaluate(async () => {
      const dest = new AudioContext().createMediaStreamDestination();
      window.__grant(dest.stream);
      await new Promise((r) => setTimeout(r, 200));
      return dest.stream.getTracks().every((t) => t.readyState === 'ended');
    });
    assert(stopped, 'microphone track left running');
    assert((await voiceStatus.textContent()) !== 'Listening', 'listening after cancel');
  });

  // ── voice turns in the chat ──
  const agent = page.locator('#thread [data-author="agent"]');
  const lastReply = () => agent.last().locator(':scope > .m-prose');
  const sendText = async (text) => { await input.fill(text); await input.press('Enter'); };
  await check(g, 'chat: a voice turn sends itself, its reply is read aloud, and Listen reads one again', async () => {
    const before = await agent.count();
    await page.evaluate(() => { window.__spoken = []; document.dispatchEvent(new CustomEvent('voiceturn', { detail: { text: 'spoken plan' } })); });
    await page.locator('#thread [data-author="human"]').last().getByText('spoken plan').waitFor(T);
    assert((await page.evaluate(() => window.__lastAsk.text)) === 'spoken plan', 'the turn was not asked');
    await page.waitForFunction((n) => document.querySelectorAll('#thread [data-author="agent"]').length > n, before, T);
    const listen = agent.last().locator('[data-action="listen"]');
    await listen.getByText('Stop reading').waitFor(T);
    await listen.getByText('Listen').waitFor({ timeout: 15000 });
    const spoken = await page.evaluate(() => window.__spoken);
    assert(spoken[0] === 'Plan' && spoken.includes('Do the hard thing first, then rest.') && !spoken.some((s) => s.includes('goggins ask')), JSON.stringify(spoken.slice(0, 4)));
    await page.evaluate(() => { window.__spoken = []; });
    await listen.click(T);
    await listen.getByText('Stop reading').waitFor(T);
    await listen.click(T);
    await listen.getByText('Listen').waitFor(T);
    const asked = await page.evaluate(() => window.__spoken.length);
    await page.waitForTimeout(400);
    assert((await page.evaluate(() => window.__spoken.length)) === asked, 'kept voicing after Stop reading');
  });
  await check(g, 'chat: a voice turn while a reply is pending waits in the composer', async () => {
    await page.evaluate(() => { localStorage.setItem('hold', '1'); window.__polls = 0; });
    await sendText('busy');
    await page.locator('#send-btn').getByText('Stop').waitFor(T);
    await page.evaluate(() => document.dispatchEvent(new CustomEvent('voiceturn', { detail: { text: 'later words' } })));
    assert((await input.inputValue()) === 'later words', `composer: ${await input.inputValue()}`);
    await page.click('#send-btn', T);
    await lastReply().getByText('Stopped.', { exact: false }).waitFor(T);
    await page.evaluate(() => { localStorage.removeItem('hold'); window.__stopped = null; });
    await input.fill('');
  });
  await check(g, 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
  await ctx.close();
}
// The desktop app's own dictation (learn-voice) reports a level every 80 ms, 0 in silence.
{
  const { ctx, page, errors, go } = await openApp(browser, VIEWPORTS[1]);
  await go('chat');
  await page.evaluate(() => {
    const orig = window.__TAURI__.core.invoke;
    const local = { voice_status: () => ({ mode: 'local', model: { status: 'ready' } }), voice_start: () => null,
      voice_stop: () => { window.__stops = (window.__stops || 0) + 1; return 'hello from the desk'; },
      shortcuts_bind: () => 'Hold to talk to Goggins: Ctrl+Space. Stop Goggins: no keys yet',
      wake_set: (a) => { window.__wakeOn = a.enabled; return null; }, wake_listen: (a) => { window.__wakeFor = a.listenFor; (window.__wakeLog ??= []).push(a.listenFor); return null; } };
    window.__TAURI__.core.invoke = (cmd, a) => (local[cmd] ? Promise.resolve(local[cmd](a)) : orig(cmd, a));
    window.__TAURI__.event.listen = async (name, cb) => { if (name === 'voice-event') window.__voiceEvent = cb; return () => {}; };
    window.__turns = [];
    document.addEventListener('voiceturn', (e) => window.__turns.push(e.detail.text));
  });
  const handsFree = () => page.evaluate(() => window.dispatchEvent(new Event('goggins-voice-trigger')));
  await check('desktop', 'voice: the mic stays on through a long pause, and Stop sends the turn', async () => {
    await page.click('#mic-btn', T);
    await page.locator('#voice-status').getByText('Listening').waitFor(T);
    await page.evaluate(async () => {
      for (const [level, ms] of [[0.5, 400], [0, 2400]]) {
        for (let t = 0; t < ms; t += 80) { window.__voiceEvent({ payload: { kind: 'level', level } }); await new Promise((r) => setTimeout(r, 80)); }
      }
    });
    assert(!(await page.evaluate(() => window.__stops)), 'a pause ended the dictation');
    await page.click('#mic-btn', T);
    await page.waitForFunction(() => window.__turns.length === 1, null, T);
    await page.evaluate(() => { window.__turns = []; window.__stops = 0; });
  });
  await check('desktop', 'voice: a hands-free turn ends 1.2 s after speech and is sent', async () => {
    await handsFree();
    await page.locator('#voice-status').getByText('Listening').waitFor(T);
    const emit = (level, ms) => page.evaluate(async ([level, ms]) => {
      for (let t = 0; t < ms; t += 80) { window.__voiceEvent({ payload: { kind: 'level', level } }); await new Promise((r) => setTimeout(r, 80)); }
    }, [level, ms]);
    await emit(0, 1600);
    assert(!(await page.evaluate(() => window.__stops)), 'ended before any speech');
    await emit(0.5, 600);
    const quiet = Date.now();
    await emit(0, 2000);
    await page.waitForFunction(() => window.__turns.length === 1, null, T);
    assert(Date.now() - quiet >= 1200, 'ended before 1.2 s of quiet');
    assert((await page.evaluate(() => window.__turns[0])) === 'hello from the desk', 'wrong turn text');
    assert((await page.evaluate(() => window.__stops)) === 1, 'stopped more than once');
  });
  await check('desktop', 'voice: words that came before the microphone opened end a hands-free turn too', async () => {
    await page.evaluate(() => { window.__turns = []; });
    await handsFree();
    await page.locator('#voice-status').getByText('Listening').waitFor(T);
    await page.evaluate(async () => {
      window.__voiceEvent({ payload: { kind: 'final', text: 'said early' } });
      for (let t = 0; t < 1600; t += 80) { window.__voiceEvent({ payload: { kind: 'level', level: 0 } }); await new Promise((r) => setTimeout(r, 80)); }
    });
    await page.waitForFunction(() => window.__turns.length === 1, null, T);
  });
  await check('desktop', 'wake: turned on in Settings, "Hey Goggins" opens the chat into a voice turn it does not hear', async () => {
    await go('settings');
    await page.click('#wake-btn', T);
    await page.locator('#wake-btn[aria-pressed="true"]').waitFor(T);
    assert(await page.evaluate(() => window.__wakeOn === true && localStorage.getItem('goggins.wake')), 'not turned on and kept');
    await go('today');
    await page.evaluate(() => { window.__wakeLog = []; window.__events.wake({ payload: null }); });
    await page.locator('#view-chat #voice-status').getByText('Listening').waitFor(T);
    // "name" while the turn starts would drop the words said right after "Hey Goggins".
    const log = await page.evaluate(() => window.__wakeLog);
    assert(log.length && log.every((m) => m === 'nothing'), `during the turn the spotter was told ${log}`);
    await page.locator('#prompt-input').press('Escape');
    await page.waitForFunction(() => window.__wakeFor === 'name', null, T);
  });
  await check('desktop', 'shortcuts: set up in Settings, holding talk listens through a pause and releasing sends', async () => {
    await go('settings');
    await page.click('#shortcuts-btn', T);
    await page.locator('#shortcuts-status').getByText('Ctrl+Space').waitFor(T);
    await go('today');
    await page.evaluate(() => { window.__turns = []; window.__stops = 0; window.__events.shortcut({ payload: { id: 'talk', pressed: true } }); });
    await page.locator('#view-chat #voice-status').getByText('Listening').waitFor(T);
    await page.evaluate(async () => {
      for (const [level, ms] of [[0.5, 400], [0, 1800]]) {
        for (let t = 0; t < ms; t += 80) { window.__voiceEvent({ payload: { kind: 'level', level } }); await new Promise((r) => setTimeout(r, 80)); }
      }
    });
    assert(!(await page.evaluate(() => window.__stops)), 'a pause ended a held turn');
    await page.evaluate(() => window.__events.shortcut({ payload: { id: 'talk', pressed: false } }));
    await page.waitForFunction(() => window.__turns.length === 1, null, T);
  });
  await check('desktop', 'stop: the stop shortcut or "stop Goggins" silences a reply read aloud, and a turn saying only "stop" is not sent', async () => {
    await page.evaluate(async () => {
      const orig = window.__TAURI__.core.invoke;
      window.__TAURI__.core.invoke = (cmd, a) => (a?.path === '/speak' ? new Promise(() => {}) : orig(cmd, a));
      (await import('./speak.js')).speak('A long reply.');
      window.__TAURI__.core.invoke = orig;
    });
    await page.locator('#voice-status').getByText('Reading aloud').waitFor(T);
    await page.evaluate(() => window.__events.shortcut({ payload: { id: 'stop', pressed: true } }));
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
    await page.evaluate(async () => {
      const orig = window.__TAURI__.core.invoke;
      window.__TAURI__.core.invoke = (cmd, a) => (a?.path === '/speak' ? new Promise(() => {}) : orig(cmd, a));
      (await import('./speak.js')).speak('A long reply.');
      window.__TAURI__.core.invoke = orig;
    });
    await page.waitForFunction(() => window.__wakeFor === 'stop', null, T);
    await page.evaluate(() => window.__events['wake-stop']({ payload: null }));
    await page.locator('#voice-bar').waitFor({ state: 'hidden', ...T });
    const before = await page.locator('#thread [data-author="human"]').count();
    await page.evaluate(() => document.dispatchEvent(new CustomEvent('voiceturn', { detail: { text: 'Stop.' } })));
    await page.waitForTimeout(300);
    assert((await page.locator('#thread [data-author="human"]').count()) === before, '"stop" was sent');
  });
  await check('desktop', 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
  await ctx.close();
}
await finish(browser);
