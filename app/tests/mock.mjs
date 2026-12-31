// The app served from app/src with a mocked Tauri bridge and daemon, shared by the headless UI checks.
import { createRequire } from 'node:module';
import { createServer } from 'node:http';
import { readFile, mkdir } from 'node:fs/promises';
import { dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
export const root = resolve(here, '../..');
const src = join(root, 'app/src');
export const { chromium } = createRequire(import.meta.url)(
  process.env.PLAYWRIGHT_CORE || resolve(root, '../learn-app/node_modules/playwright-core'));
export const SHOTS = process.env.GOGGINS_SHOTS || '/tmp/goggins-ui';
await mkdir(SHOTS, { recursive: true });

const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png',
  '.woff2': 'font/woff2', '.json': 'application/json', '.svg': 'image/svg+xml' };
export const server = createServer(async (req, res) => {
  const path = join(src, decodeURIComponent(new URL(req.url, 'http://x').pathname.replace(/\/$/, '/index.html')));
  if (!path.startsWith(src)) return res.writeHead(403).end();
  try { res.writeHead(200, { 'content-type': TYPES[extname(path)] || 'application/octet-stream' }).end(await readFile(path)); }
  catch { res.writeHead(404).end(); }
}).listen(0, '127.0.0.1');
await new Promise((r) => server.once('listening', r));
export const url = `http://127.0.0.1:${server.address().port}/index.html`;

// The daemon behind `daemon_request`. `window.__fail = n` makes the next n jobs fail.
export function mockTauri() {
  const ANSWER = ['# Plan', 'Do the **hard** thing first, then `rest`.', '', '- run 5 km', '- read 20 pages', '',
    '1. wake at 5', '2. cold shower', '', '| Day | Run |', '|---|:-:|', `| Monday | **6** km ${'far'.repeat(60)} |`, '', '```sh', 'goggins ask "what now"', `echo ${'very-long-code-line-'.repeat(12)}`, '```', '',
    ...Array.from({ length: 30 }, (_, i) => `Line ${i + 1} of a long reply that keeps going to fill the phone screen.`)].join('\n');
  const ids = [];
  const now = Math.floor(Date.now() / 1000);
  Object.assign(window, { __fail: 0, __drop: 0, __asks: 0 });
  // The daemon outlives a reload of the app.
  const jobs = JSON.parse(sessionStorage.getItem('mock-jobs') || '[]');
  ids.push(...jobs.map((j) => j.id));
  const daemon = ({ method, path, body, idempotencyKey, serverUrl, token }) => {
    // shell: what the Rust side and the daemon refuse before any route.
    if (!/^(http:\/\/(127\.0\.0\.1|localhost)(:\d+)?|https:\/\/[a-z0-9-]+(\.[a-z0-9-]+)*\.ts\.net(:\d+)?)\/?$/i.test(serverUrl)) {
      throw { kind: 'invalid_url', status: 0, message: 'Allowed server addresses: http://127.0.0.1:*, http://localhost:* or https://*.ts.net/*.' };
    }
    if (token !== 'tok') {
      const refused = { kind: 'unauthorized', status: 401, message: 'Goggins refused the pairing key.' };
      // `__slowRefusal` keeps a refused request in flight while the person pairs anew.
      if (window.__slowRefusal) return new Promise((_, no) => setTimeout(() => no(refused), window.__slowRefusal));
      throw refused;
    }
    if (path.startsWith('/undo/') && window.__undoConflict) throw { kind: 'http', status: 409, message: 'That change conflicts with later changes, so it cannot be undone on its own.' };
    if (path.startsWith('/undo/')) window.__undos = (window.__undos || 0) + 1;
    const p = path.split('?')[0];
    if (method === 'PUT' && p === '/settings') window.__putSettings = body;
    if (method === 'POST' && p === '/ask') {
      window.__asks += 1; window.__lastAsk = body;
      const known = jobs.find((j) => j.key === idempotencyKey);
      if (known) return { id: known.id };
      ids.push(`job${ids.length}`);
      jobs.push({ id: ids.at(-1), key: idempotencyKey, request: body.text, created: Math.floor(Date.now() / 1000) });
      sessionStorage.setItem('mock-jobs', JSON.stringify(jobs));
      return { id: ids.at(-1) };
    }
    if (p.startsWith('/jobs/')) {
      if (window.__drop > 0) { window.__drop -= 1; throw { kind: 'unreachable', message: 'Cannot reach the daemon.' }; }
      const id = p.slice(6).split('/')[0];
      if (method === 'POST' && p.endsWith('/stop')) { window.__stopped = id; (window.__stops ??= []).push(id); return { id, status: 'running' }; }
      if (p.endsWith('/steps')) return [
        { label: 'Let me look.', state: 'done' },
        { tool: 'Bash', label: 'Running ls', input: 'ls -la', output: 'core.md', state: 'done' },
        { tool: 'Edit', label: 'Writing core.md', input: 'core.md\n- Wake at 6\n+ Wake at 5', output: 'ok', state: 'done' },
      ];
      if (localStorage.getItem('hold') && window.__stops?.includes(id)) return { id, status: 'failed', failure: 'Stopped. Nothing it was in the middle of writing was kept.' };
      if (window.__stopped === id) return { id, status: 'failed', failure: 'Stopped. Nothing it was in the middle of writing was kept.' };
      // Held, a job runs forever, a step and some more of its answer at each poll.
      if (localStorage.getItem('hold')) {
        const n = (window.__polls = (window.__polls || 0) + 1);
        const steps = ['Searching memory for running', 'Reading commitments.md'].slice(0, n);
        const live = { version: n, steps: steps.map((label, i) => ({ tool: 'Bash', label, state: i < steps.length - 1 ? 'done' : 'running' })), draft: 'You said six. '.repeat(Math.max(0, n - 2)) };
        return new Promise((r) => setTimeout(() => r({ id, status: 'running', live }), 100));
      }
      if (window.__fail > 0) { window.__fail -= 1; return { id: p.slice(6), status: 'failed', failure: 'Every engine failed: agy quota.' }; }
      return { id: p.slice(6), status: 'done', answer: ANSWER, work: 'Ran 1 command, changed 1 file', started: now, finished: now + 72 };
    }
    if (p === '/activity') return [
      { ts: now - 60, actor: 'coordinator', action: 'started', detail: 'hello', task_id: null },
      { ts: now - 55, actor: 'coordinator', action: 'started', detail: 'remember I run at 6', task_id: 't1' },
      { ts: now - 50, actor: 'memory', action: 'committed', detail: 'a'.repeat(40), task_id: 't1' },
      { ts: now - 50, actor: 'memory', action: 'changed', detail: 'core.md, people/bob.md', task_id: 't1' },
      { ts: now - 40, actor: 'coordinator', action: 'started', detail: 'I now run at 7', task_id: 't2' },
      { ts: now - 35, actor: 'memory', action: 'committed', detail: 'c'.repeat(40), task_id: 't2' },
      { ts: now - 35, actor: 'memory', action: 'changed', detail: 'core.md, people/bob.md, journal/2025-12-28.md, archive/taxonomy.toml', task_id: 't2' },
      { ts: now - 34, actor: 'coordinator', action: 'answered', detail: 'claude opus', task_id: 't2' },
      ...ids.map((id) => ({ ts: now, actor: 'coordinator', action: 'answered', detail: 'claude opus', task_id: id })),
    ];
    if (p === '/commitments') {
      const today = new Date().toISOString().slice(0, 10);
      const day = (n) => new Date(Date.now() + n * 864e5).toISOString().slice(0, 10);
      window.__commitments ??= [
        { line: 3, status: 'open', text: 'Run **10 km**', due: day(-13), closed: null },
        { line: 4, status: 'open', text: `Later: ${'a long promise with [[commitments]] '.repeat(9)}`, due: day(40), closed: null },
        { line: 5, status: 'open', text: 'Call the bank', due: null, closed: null },
        { line: 6, status: 'kept', text: 'An old one', due: null, closed: day(-30) },
      ];
      if (method === 'POST') {
        if (window.__offline) throw { kind: 'unreachable', status: 0, message: 'Cannot reach Goggins (offline).' };
        if (window.__stale) throw { kind: 'http', status: 409, message: 'That commitment changed since this screen loaded. Refresh and try again.' };
        window.__commitments = window.__commitments.map((c) => (c.line === body.line ? { ...c, status: body.kept ? 'kept' : 'open', closed: body.kept ? today : null } : c));
      }
      return { today, items: window.__commitments };
    }
    if (p === '/usage') return window.__noAgy ? [] : [{ name: 'agy', buckets: [{ window: '5h', reset_time: new Date().toISOString(), remaining_fraction: 0.62 }, { window: 'weekly', remaining_fraction: 1 }] }];
    if (p === '/memory') return ['commitments.md', 'core.md', 'journal/2025-12-27.md', 'journal/2025-12-28.md', 'people/a-very-long-folder-name/someone-with-a-long-name.md'];
    if (p.startsWith('/memory/')) return '# Core\n\n- Wake at 5.\n- **No** excuses, `ever`.\n\nA paragraph of text, see [[commitments]] and [[people/a-very-long-folder-name/someone-with-a-long-name|Someone]], not `[[code]]`.';
    if (p === '/catalog') {
      if (window.__noModels) throw { kind: 'http', status: 502, message: 'agy models listed nothing:' };
      const agy = ['gemini-4-hydrogen-high', 'gemini-4-hydrogen-low', 'gemini-4-hydrogen-xhigh', 'claude-opus-5-5-high', 'claude-opus-5-5-low', 'gemini-pro-orchestrator'];
      return {
        subscriptions: [{ id: 'claude', label: 'Claude', models: ['opus', 'sonnet'], labels: { opus: 'Opus', sonnet: 'Sonnet' }, efforts: ['low', 'medium', 'high', 'xhigh', 'max'] },
          { id: 'agy', label: 'Google subscription', models: agy, labels: Object.fromEntries(agy.map((m) => [m, m.replace(/-(high|low|xhigh)$/, (_, e) => ` (${e === 'xhigh' ? 'XHigh' : e[0].toUpperCase() + e.slice(1)})`).replace('gemini-4-hydrogen', 'Gemini 4 Hydrogen').replace('claude-opus-5-5', 'Claude Opus 5.5').replace('gemini-pro-orchestrator', 'Orchestrator (Carbon)')])), efforts: [] }],
        roles: [{ role: 'coordinator', label: 'Coordinator', subscriptions: ['claude', 'agy'], max_chain: 3 },
          { role: 'scout', label: 'Scout', subscriptions: ['agy', 'claude'], max_chain: 3 }],
      };
    }
    if (p === '/settings') return body ?? { roles: [{ role: 'coordinator', chain: [{ subscription: 'claude', model: 'opus', effort: 'high' }] }] };
    if (p.startsWith('/undo/')) return { commit: 'b'.repeat(40) };
    if (p === '/attachments') return { name: body.name, path: `/data/attachments/1/${body.name}`, size: body.data_b64.length };
    if (p === '/search') {
      const q = decodeURIComponent(path.split('q=')[1]);
      return 'wake at 5 core'.includes(q.toLowerCase()) ? [{ path: 'core.md', line: 1, title: 'Mornings', snippet: 'Wake at 5. No excuses.' }] : [];
    }
    if (p.startsWith('/schedules')) {
      window.__schedules ??= [{ id: 's1', title: 'Weekly weigh-in', calendar: 'Mon *-*-* 07:00:00', prompt: 'Ask me my weight and compare it with last week.', enabled: true, next: now + 86400, created: now }];
      const [, , id, action] = p.split('/');
      const found = window.__schedules.find((x) => x.id === id);
      if (method === 'GET') return window.__schedules;
      if (!id && !body.prompt.trim()) throw { kind: 'http', status: 400, message: 'a schedule needs a request' };
      if (!id) { window.__schedules.push({ id: `s${window.__schedules.length + 1}`, enabled: true, next: now + 3600, created: now, ...body }); return window.__schedules.at(-1); }
      if (action === 'run') return { id: 'job-run' };
      if (action === 'remove') { window.__schedules = window.__schedules.filter((x) => x !== found); return { removed: id }; }
      return Object.assign(found, body);
    }
    // mock routes: shell

    // mock routes: voice
    if (p === '/transcribe') { window.__pcm = body.pcm16.length; return 'hello from the mic'; }
    if (p === '/speak') {
      (window.__spoken ??= []).push(body.text);
      // 0.2 s of silence as a 16-bit mono WAV at 8 kHz.
      const n = 1600, wav = new DataView(new ArrayBuffer(44 + n * 2));
      [...'RIFF....WAVEfmt '].forEach((c, i) => wav.setUint8(i, c.charCodeAt(0)));
      [...'data'].forEach((c, i) => wav.setUint8(36 + i, c.charCodeAt(0)));
      [[4, 36 + n * 2, 4], [16, 16, 4], [20, 1, 2], [22, 1, 2], [24, 8000, 4], [28, 16000, 4], [32, 2, 2], [34, 16, 2], [40, n * 2, 4]]
        .forEach(([at, v, size]) => (size === 4 ? wav.setUint32(at, v, true) : wav.setUint16(at, v, true)));
      return { wav: btoa(String.fromCharCode(...new Uint8Array(wav.buffer))) };
    }

    // mock routes: chat
    if (p === '/jobs') return jobs.map((j) => ({ ...j, status: 'done', answer: ANSWER, failure: null }));

    // mock routes: phase 5
    const silWav = () => {
      const n = 1600, wav = new DataView(new ArrayBuffer(44 + n * 2));
      [...'RIFF....WAVEfmt '].forEach((c, i) => wav.setUint8(i, c.charCodeAt(0)));
      [...'data'].forEach((c, i) => wav.setUint8(36 + i, c.charCodeAt(0)));
      [[4, 36 + n * 2, 4], [16, 16, 4], [20, 1, 2], [22, 1, 2], [24, 8000, 4], [28, 16000, 4], [32, 2, 2], [34, 16, 2], [40, n * 2, 4]]
        .forEach(([at, v, size]) => (size === 4 ? wav.setUint32(at, v, true) : wav.setUint16(at, v, true)));
      return btoa(String.fromCharCode(...new Uint8Array(wav.buffer)));
    };
    if (window.__offline && ['/capture', '/sync', '/brief', '/brief/audio', '/approvals', '/chats', '/chats/sync', '/notifications'].includes(p)) {
      throw { kind: 'unreachable', status: 0, message: 'Cannot reach Goggins (offline).' };
    }
    if (method === 'POST' && p === '/capture') {
      const seen = (window.__capturedKeys ??= new Set());
      const created = !seen.has(idempotencyKey);
      if (created) {
        seen.add(idempotencyKey);
        (window.__captures ??= []).push(body.text);
      }
      return { path: 'journal/2026-12-27.md', created };
    }
    if (p === '/brief') return { day: '2026-12-27', brief: '# Brief\nAccountability checked. Run 5 km.', script: 'Get up and run.', has_audio: true, available_days: ['2026-12-27'] };
    if (p === '/brief/audio') return { wav: silWav() };
    if (p === '/approvals') {
      window.__approvals ??= [{ id: 'app-1', kind: 'skill', sensitivity: 'message', title: 'Run skill send-note', detail: 'Recipient "charlie" was not named.', payload: '{}', status: 'pending', result: null, created: now }];
      return window.__approvals;
    }
    if (p.startsWith('/approvals/') && method === 'POST') {
      const id = p.slice('/approvals/'.length);
      const a = (window.__approvals || []).find((x) => x.id === id);
      if (a) { a.status = body.decision === 'approve' ? 'executed' : 'denied'; a.result = body.decision === 'approve' ? 'sent' : 'Denied by user.'; }
      return a || { id, status: 'executed' };
    }
    if (p === '/notifications' && method === 'GET') return window.__notifs || [];
    if (p.startsWith('/notifications/') && p.endsWith('/ack')) {
      const id = p.slice('/notifications/'.length, -4);
      (window.__ackedNotifs ??= []).push(id);
      window.__notifs = (window.__notifs || []).filter((n) => n.id !== id);
      return { acked: true };
    }
    if (p === '/chats') {
      // Another device's chats, put in `__pushed` by a check.
      const news = () => (window.__pushed?.length ? { rev: 2, chats: window.__pushed.splice(0) } : null);
      if (/wait=0/.test(path)) return news() ?? { rev: 1, chats: [] };
      return new Promise((r) => { const t = setInterval(() => { const n = news(); if (n) { clearInterval(t); r(n); } }, 50); });
    }
    if (p === '/chats/sync') {
      window.__syncedChats = body.chats;
      return window.__remoteChats ? [...body.chats, ...window.__remoteChats] : body.chats;
    }
    if (p === '/prefs' && method === 'PUT' && window.__prefsFail) throw { kind: 'http', status: 500, message: 'The disk is full.' };
    if (p === '/prefs') return (window.__prefs = method === 'PUT' ? { ...(window.__prefs || {}), ...body } : (window.__prefs || { screen_enabled: 'true' }));
    if (p === '/sync') return {
      now,
      tasks: [],
      chats: window.__remoteChats || [],
      activity: [],
      approvals: window.__approvals || [],
      notifications: window.__notifs || [],
      brief: { day: '2026-12-27', brief: '# Brief\nSynced.', script: 'Synced.', has_audio: true, available_days: ['2026-12-27'] },
      prefs: window.__prefs || { screen_enabled: 'true' },
    };

    throw { kind: 'http', message: `Server returned HTTP 404: ${p}` };
  };
  const commands = { local_daemon: () => ({ token: 'tok', url: 'http://127.0.0.1:7717' }), daemon_request: daemon,
    voice_status: () => ({ mode: 'local', model: { status: 'missing' } }) };
  window.__TAURI__ = {
    core: { invoke: async (cmd, args) => (commands[cmd] ? commands[cmd](args) : null) },
    // Kept so a check can fire what the native side would emit.
    event: { listen: async (name, cb) => { (window.__events ??= {})[name] = cb; return () => {}; } },
  };
}

export const results = [];
export async function check(group, name, fn) {
  try { await fn(); results.push({ group, name, ok: true }); console.log(`ok   ${group}: ${name}`); }
  catch (e) { results.push({ group, name, ok: false, err: e.message.split('\n')[0] }); console.log(`FAIL ${group}: ${name} — ${e.message.split('\n')[0]}`); }
}
export const assert = (cond, msg) => { if (!cond) throw new Error(msg); };
export const T = { timeout: 3000 };
export const VIEWPORTS = [
  { label: '360', mobile: true, opts: { viewport: { width: 360, height: 780 }, deviceScaleFactor: 3, isMobile: true, hasTouch: true } },
  { label: '1280', mobile: false, opts: { viewport: { width: 1280, height: 800 } } },
];
/** A fresh context at `vp` on the mocked app, its console errors, and `go(view)` through the nav (the drawer on a phone). */
export async function openApp(browser, vp) {
  const ctx = await browser.newContext({ ...vp.opts, permissions: ['clipboard-read', 'clipboard-write'] });
  await ctx.addInitScript(mockTauri);
  const page = await ctx.newPage();
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(e.message));
  const go = async (view) => {
    if (vp.mobile) { await page.click('#menu-btn', T); await page.locator('#sidebar[data-open]').waitFor(T); }
    await page.click(`.nav [data-view="${view}"]`, T);
    await page.locator(`#view-${view}`).waitFor({ state: 'visible', ...T });
  };
  // On a phone the chats are in the drawer, which may still be sliding shut.
  const openChats = async () => { if (vp.mobile && !(await page.locator('#sidebar[data-open]').count())) await page.click('#chats-btn', T); };
  await page.goto(url);
  await page.locator('#view-today').waitFor({ state: 'visible', ...T });
  return { ctx, page, errors, go, openChats };
}

/** Close the browser and server, print the tally and fail the process on any failed check. */
export async function finish(browser) {
  await browser.close();
  server.close();
  const failed = results.filter((r) => !r.ok);
  console.log(`\n${results.length - failed.length}/${results.length} checks pass`);
  if (failed.length) {
    console.log('Failures:');
    for (const f of failed) console.log(`- ${f.group}: ${f.name} — ${f.err}`);
    process.exit(1);
  }
}
