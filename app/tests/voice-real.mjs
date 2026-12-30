// Real voice transcription, end to end: the app page in Chromium records a speech WAV as its microphone,
// sends it through the phone path (POST /transcribe) to a real `goggins serve` with the real Parakeet model.
// Needs a built daemon (`cargo build --release`) and the model directory; run `node app/tests/voice-real.mjs`.
// GOGGINS_BIN, VOICE_MODEL (a parakeet model directory) and VOICE_WAV override the defaults.
import { createRequire } from 'node:module';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { mkdtemp, mkdir, readFile, rm, symlink } from 'node:fs/promises';
import { homedir } from 'node:os';
import { basename, dirname, extname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '../..');
const src = join(root, 'app/src');
const { chromium } = createRequire(import.meta.url)(
  process.env.PLAYWRIGHT_CORE || resolve(root, '../learn-app/node_modules/playwright-core'));
const bin = process.env.GOGGINS_BIN || join(root, 'target/release/goggins');
const model = process.env.VOICE_MODEL || join(homedir(), '.local/share/dev.learnapp.desktop/voice-model/parakeet-tdt-0.6b-v3-ultra-int8');
// learn-voice's fixture says "binary search".
const wav = process.env.VOICE_WAV || resolve(root, 'crates/learn-voice/tests/fixtures/sample.wav');
const TOKEN = 'voice-real-test';

const data = await mkdtemp(join(root, '.voice-real-'));
await mkdir(join(data, 'voice'));
await symlink(model, join(data, 'voice', basename(model)));
const port = 20000 + Math.floor(Math.random() * 20000);
const daemon = spawn(bin, ['serve'], {
  env: { ...process.env, GOGGINS_DATA: data, GOGGINS_CREDS: join(data, 'creds'), GOGGINS_TOKEN: TOKEN, GOGGINS_ADDR: `127.0.0.1:${port}` },
  stdio: ['ignore', 'inherit', 'inherit'],
});
const base = `http://127.0.0.1:${port}`;
for (let i = 0; ; i++) {
  try { if ((await fetch(`${base}/health`)).ok) break; } catch { /* not up yet */ }
  if (i > 100) throw new Error('daemon did not start');
  await new Promise((r) => setTimeout(r, 100));
}

// Static app files, plus /__daemon standing in for the Rust `daemon_request` bridge.
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.woff2': 'font/woff2', '.png': 'image/png' };
const server = createServer(async (req, res) => {
  if (req.url === '/__daemon') {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const { method, path, body } = JSON.parse(Buffer.concat(chunks));
    const r = await fetch(base + path, { method, headers: { authorization: `Bearer ${TOKEN}`, 'content-type': 'application/json' },
      body: body == null ? undefined : JSON.stringify(body) });
    const text = await r.text();
    const json = (r.headers.get('content-type') || '').startsWith('application/json');
    return res.writeHead(200, { 'content-type': 'application/json' })
      .end(JSON.stringify(r.ok ? { ok: json ? JSON.parse(text) : text } : { err: { kind: 'http', status: r.status, message: `Server returned HTTP ${r.status}: ${text}` } }));
  }
  const path = join(src, new URL(req.url, 'http://x').pathname);
  if (!path.startsWith(src)) return res.writeHead(403).end();
  try { res.writeHead(200, { 'content-type': TYPES[extname(path)] || 'application/octet-stream' }).end(await readFile(path)); }
  catch { res.writeHead(404).end(); }
}).listen(0, '127.0.0.1');
await new Promise((r) => server.once('listening', r));

function bridge(token) {
  localStorage.setItem('goggins.apiToken', token);
  const commands = {
    voice_status: () => ({ mode: 'remote' }),
    daemon_request: async (args) => {
      const r = await (await fetch('/__daemon', { method: 'POST', body: JSON.stringify(args) })).json();
      if (r.err) throw r.err;
      return r.ok;
    },
  };
  window.__TAURI__ = { core: { invoke: async (cmd, a) => (commands[cmd] ? commands[cmd](a) : null) }, event: { listen: async () => () => {} } };
}

let code = 1;
const browser = await chromium.launch({ args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream',
  `--use-file-for-fake-audio-capture=${wav}`, '--autoplay-policy=no-user-gesture-required'] });
try {
  const ctx = await browser.newContext({ viewport: { width: 360, height: 780 }, isMobile: true, hasTouch: true, permissions: ['microphone'] });
  await ctx.addInitScript(bridge, TOKEN);
  const page = await ctx.newPage();
  page.on('pageerror', (e) => console.log('page error:', e.message));
  await page.goto(`http://127.0.0.1:${server.address().port}/index.html`);
  await page.click('#menu-btn');
  await page.click('.nav [data-view="chat"]');
  // Into an empty composer the words come back as a voice turn.
  await page.evaluate(() => document.addEventListener('voiceturn', (e) => { window.__turn = e.detail.text; }));
  await page.click('#mic-btn');
  await page.locator('#voice-status').getByText('Listening').waitFor({ timeout: 10000 });
  await page.waitForTimeout(3500); // the fake microphone plays the WAV (2.6 s) on a loop
  // A pause in the clip may already have ended it.
  if (await page.locator('#mic-btn[aria-pressed="true"]').count()) await page.click('#mic-btn');
  await page.waitForFunction(() => window.__turn || document.getElementById('voice-status').dataset.state === 'error', null, { timeout: 120000 });
  const text = (await page.evaluate(() => window.__turn)) || '';
  const status = await page.locator('#voice-status').textContent();
  console.log(`turn: ${JSON.stringify(text)}${status ? `, status: ${status}` : ''}`);
  if (/binary/i.test(text) && /search/i.test(text)) { console.log('ok   real transcription'); code = 0; }
  else console.log('FAIL real transcription');
} finally {
  await browser.close();
  server.close();
  daemon.kill();
  await rm(data, { recursive: true, force: true });
}
process.exit(code);
