// The real APK on the Android emulator: Back, keyboard, sideways, dark mode, microphone permission and transcription,
// against a throwaway `goggins serve` (no chat turn is sent, the user's memory is never touched).
// Start the emulator first, then `node app/tests/phone.mjs <x86_64 apk>`: a debug build, or a release one with `--features tauri/devtools`.
// GOGGINS_BIN, VOICE_DIR (a goggins voice folder) and VOICE_WAV override the defaults.
import { createRequire } from 'node:module';
import { execFileSync, spawn } from 'node:child_process';
import http2 from 'node:http2';
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync } from 'node:fs';
import { homedir, tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const { _android } = createRequire(import.meta.url)(
  process.env.PLAYWRIGHT_CORE || resolve(root, '../learn-app/node_modules/playwright-core'));
const apk = process.argv[2];
if (!apk || !existsSync(apk)) throw new Error('usage: node app/tests/phone.mjs <x86_64 apk>');
const PKG = 'dev.rayane.goggins';
const TOKEN = 'phone-test';
const PORT = 7799;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const assert = (cond, msg) => { if (!cond) throw new Error(msg); };
const until = async (what, fn, ms = 10000) => {
  for (const end = Date.now() + ms; ; await sleep(200)) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`never happened: ${what}`);
  }
};
// Only ever an emulator: this uninstalls the app and its data.
const adb = (...args) => execFileSync('adb', ['-s', 'emulator-5554', ...args], { encoding: 'utf8', maxBuffer: 1e8 });
const sh = (cmd) => adb('shell', cmd);

const data = mkdtempSync(join(tmpdir(), 'goggins-phone-'));
symlinkSync(process.env.VOICE_DIR || join(homedir(), '.local/share/goggins/voice'), join(data, 'voice'));
const daemon = spawn(process.env.GOGGINS_BIN || join(homedir(), '.local/bin/goggins'), ['serve'], {
  env: { ...process.env, GOGGINS_DATA: data, GOGGINS_CREDS: join(data, 'creds'), GOGGINS_TOKEN: TOKEN, GOGGINS_ADDR: `127.0.0.1:${PORT}` },
  stdio: ['ignore', 'ignore', 'inherit'],
});

/** Play a 16 kHz mono PCM16 buffer into the emulator's microphone, over its token-protected gRPC port. */
async function say(pcm) {
  const dir = join(process.env.XDG_RUNTIME_DIR, 'avd/running');
  const ini = Object.fromEntries(readFileSync(join(dir, readdirSync(dir).find((f) => f.endsWith('.ini'))), 'utf8')
    .split('\n').map((l) => l.split(/=(.*)/s)));
  const varint = (n) => { const o = []; do { o.push((n & 127) | (n > 127 ? 128 : 0)); n >>>= 7; } while (n); return Buffer.from(o); };
  const field = (id, buf) => Buffer.concat([varint((id << 3) | 2), varint(buf.length), buf]);
  const format = Buffer.from([0x08, ...varint(16000), 0x10, 0, 0x18, 1]);
  const client = http2.connect(`http://127.0.0.1:${ini['grpc.port']}`);
  const call = client.request({ ':method': 'POST', ':path': '/android.emulation.control.EmulatorController/injectAudio',
    'content-type': 'application/grpc', te: 'trailers', authorization: `Bearer ${ini['grpc.token']}` });
  let refused;
  const status = (h) => { if (h['grpc-status'] > 0) refused = h['grpc-message']; };
  call.on('response', status).on('trailers', status).on('error', (e) => { refused = e.message; }).resume();
  const start = Date.now();
  for (let i = 0; i * 640 < pcm.length && !refused; i++) {
    const body = Buffer.concat([...(i ? [] : [field(1, format)]), field(3, pcm.subarray(i * 640, (i + 1) * 640))]);
    const head = Buffer.alloc(5);
    head.writeUInt32BE(body.length, 1);
    call.write(Buffer.concat([head, body]));
    await sleep(Math.max(0, start + (i + 1) * 20 - Date.now()));
  }
  client.destroy();
  assert(!refused, `the emulator refused the sound: ${refused}`);
}

let failed = 0;
const check = async (name, fn) => {
  try { await fn(); console.log(`ok   ${name}`); }
  catch (e) { failed += 1; console.log(`FAIL ${name}: ${e.message.split('\n')[0]}`); }
};
/** Tap a system dialog's button by its text. */
const tapText = (re) => until(`a button ${re}`, () => {
  sh('uiautomator dump /sdcard/u.xml');
  const nodes = [...sh('cat /sdcard/u.xml').matchAll(/text="([^"]*)"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"/g)];
  const m = nodes.find((n) => re.test(n[1]));
  if (m) sh(`input tap ${(+m[2] + +m[4]) / 2} ${(+m[3] + +m[5]) / 2}`);
  return m;
});

try {
  await until('the daemon answers', () => fetch(`http://127.0.0.1:${PORT}/health`).then((r) => r.ok, () => false));
  try { adb('uninstall', PKG); } catch { /* not installed yet */ }
  adb('install', apk);
  adb('reverse', 'tcp:7717', `tcp:${PORT}`);
  sh('settings put secure show_ime_with_hard_keyboard 1; settings put system accelerometer_rotation 0; settings put system user_rotation 0; cmd uimode night no');
  sh(`am start -W -n ${PKG}/.MainActivity`);
  const device = (await _android.devices()).find((d) => d.serial() === 'emulator-5554');
  const page = await (await device.webView({ pkg: PKG })).page();
  page.setDefaultTimeout(8000);
  const view = () => page.evaluate(() => document.querySelector('.view:not([hidden])').id);
  const drawer = () => page.locator('#sidebar[data-open]').count();
  const go = async (name) => { await page.click('#menu-btn'); await page.click(`.nav [data-view="${name}"]`); };
  const back = () => sh('input keyevent 4');
  const keyboard = () => /mInputShown=true/.test(sh('dumpsys input_method'));
  const status = page.locator('#voice-status');
  const fits = async () => {
    const [top, bottom, height] = await page.evaluate(() => [document.getElementById('prompt-input').getBoundingClientRect().top,
      document.querySelector('.composer-actions').getBoundingClientRect().bottom, innerHeight]);
    assert(top >= 0 && bottom <= height, `composer spans ${top} to ${bottom} of ${height}`);
  };
  const tapComposer = async () => {
    const box = await page.locator('#prompt-input').boundingBox();
    const ratio = await page.evaluate(() => devicePixelRatio);
    const bar = Number(sh('dumpsys window').match(/type=statusBars frame=\[0,0\]\[\d+,(\d+)\]/)[1]);
    sh(`input tap ${Math.round((box.x + 60) * ratio)} ${Math.round((box.y + 20) * ratio + bar)}`);
    await until('the keyboard opens', keyboard);
    await sleep(800);
  };

  await check('pairs with the daemon', async () => {
    await go('settings');
    await page.fill('#api-token', TOKEN);
    await page.click('#settings-form [type=submit]');
    await page.locator('#settings-saved').waitFor();
  });
  await check('asks to notify, and the background service runs as a connected device', async () => {
    await tapText(/^allow$/i);
    await until('the service', () => /isForeground=true.*types=0x0*10\b/.test(sh(`dumpsys activity services ${PKG}/.GogginsSyncService`)));
  });
  await check('phone messages ask Android first, then read', async () => {
    await page.click('#android-sync-btn');
    await tapText(/^allow$/i);
    await tapText(/^allow$/i);
    await page.click('#android-sync-btn');
    await page.locator('#android-sources-status').getByText(/No new SMS|Synced/).waitFor();
  });
  await check('Back closes the drawer, then returns through the screens', async () => {
    await go('chat');
    await page.click('#menu-btn');
    back();
    await until('the drawer closes', async () => !await drawer());
    assert(await view() === 'view-chat', 'Back left the chat with the drawer');
    back();
    await until('Settings again', async () => await view() === 'view-settings');
    await go('chat');
  });
  await check('the keyboard leaves the composer in view, Back hides it', async () => {
    const full = await page.evaluate(() => innerHeight);
    await tapComposer();
    assert(await page.evaluate(() => innerHeight) < full, 'the page did not shrink');
    await fits();
    back();
    await until('the keyboard hides', () => !keyboard());
    assert(await view() === 'view-chat', 'Back left the chat');
  });
  await check('held sideways, the composer fits with and without the keyboard', async () => {
    sh('settings put system user_rotation 1');
    try {
      await until('the page turns', () => page.evaluate(() => innerWidth > innerHeight));
      await sleep(500);
      await fits();
      await tapComposer();
      await fits();
      back();
    } finally { sh('settings put system user_rotation 0'); }
    await until('the page turns back', () => page.evaluate(() => innerWidth < innerHeight));
  });
  await check('a refused microphone says how to allow it', async () => {
    await page.click('#mic-btn');
    await tapText(/^don.t allow$/i);
    await status.getByText('Microphone access is off').waitFor();
  });
  await check('an allowed microphone hears and transcribes', async () => {
    // learn-voice's fixture, as raw samples after the 44-byte WAV header.
    const wav = readFileSync(process.env.VOICE_WAV || resolve(root, 'crates/learn-voice/tests/fixtures/sample.wav'));
    // A draft, so the words join it instead of being sent.
    await page.fill('#prompt-input', 'Note:');
    await page.click('#mic-btn');
    await tapText(/^while using the app$/i);
    await status.getByText('Listening').waitFor();
    await say(Buffer.concat([wav.subarray(44), Buffer.alloc(32000)]));
    // The button listens until it is pressed again.
    await page.click('#mic-btn');
    await until('the words arrive', async () => /binary search/i.test(await page.inputValue('#prompt-input')), 30000);
  });
  await check('dark mode follows the phone', async () => {
    // Playwright forces light on the page it holds: read the screen instead, with nothing attached.
    await device.close();
    const scheme = () => { const px = execFileSync('ffmpeg', ['-loglevel', 'error', '-i', '-', '-vf', 'crop=1:1:540:900', '-f', 'rawvideo', '-pix_fmt', 'gray', '-'],
      { input: execFileSync('adb', ['-s', 'emulator-5554', 'exec-out', 'screencap', '-p'], { maxBuffer: 1e8 }) }); return px[0] < 128 ? 'dark' : 'light'; };
    sh(`am force-stop ${PKG}; am start -W -n ${PKG}/.MainActivity`);
    await until('light', () => scheme() === 'light');
    sh('cmd uimode night yes');
    await until('dark', () => scheme() === 'dark');
    sh('cmd uimode night no');
  });
} finally {
  daemon.kill();
  rmSync(data, { recursive: true, force: true });
}
console.log(failed ? `${failed} failed` : 'all pass');
process.exit(failed ? 1 : 0);
