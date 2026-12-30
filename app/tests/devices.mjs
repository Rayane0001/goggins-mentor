// One chat on two devices against a real daemon with a fake agent: `node app/tests/devices.mjs`.
// The daemon is target/debug/goggins, or GOGGINS_BIN.
import { spawn } from 'node:child_process';
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium, url, check, assert, finish } from './mock.mjs';

const T = { timeout: 8000 };
const dir = mkdtempSync(join(tmpdir(), 'goggins-devices-'));
const agy = join(dir, 'agy');
// Says which session it was given; SLOW works until the file `go` exists.
writeFileSync(agy, `#!/bin/sh
[ "$1" = models ] && { printf 'gemini-4-hydrogen-high\\tH\\n'; exit 0; }
seen=new; for a in "$@"; do [ "$last" = --conversation ] && seen=$a; last=$a; done
echo '{"event":"init","conversation_id":"conv-1"}'
case "$2" in *SLOW*)
  echo '{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"tool","tool_info":{"name":"run_command","parameters":{"CommandLine":"make"}}}}'
  while [ ! -e ${dir}/go ]; do sleep 0.1; done;;
esac
echo '{"event":"result","result":{"status":"SUCCESS","response":"session '$seen'"}}'
`);
chmodSync(agy, 0o755);
const port = await new Promise((r) => { const s = createServer().listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)); }); });
const base = `http://127.0.0.1:${port}`;
const env = { ...process.env, GOGGINS_DATA: join(dir, 'data'), GOGGINS_CONFIG: join(dir, 'config'), GOGGINS_CREDS: join(dir, 'config/credentials'), GOGGINS_ADDR: `127.0.0.1:${port}`, GOGGINS_TOKEN: 'tok', GOGGINS_AGY: agy,
  // The stand-in agent waits for a file the sandbox would hide.
  GOGGINS_FULL_RIGHTS: '1' };
const bin = process.env.GOGGINS_BIN || new URL('../../target/debug/goggins', import.meta.url).pathname;
await new Promise((r, no) => spawn(bin, ['init'], { env }).on('error', no).on('exit', (code) => (code ? no(new Error(`goggins init: ${code}`)) : r())));
const start = async () => {
  const p = spawn(bin, ['serve'], { env, stdio: ['ignore', 'ignore', 'inherit'] });
  for (let i = 0; ; i += 1) {
    if (await fetch(`${base}/health`).then((r) => r.ok, () => false)) return p;
    if (i > 80) throw new Error('the daemon did not start');
    await new Promise((r) => setTimeout(r, 100));
  }
};
let daemon = await start();
process.on('exit', () => daemon.kill());
const auth = { authorization: 'Bearer tok', 'content-type': 'application/json' };
const { roles } = await fetch(`${base}/settings`, { headers: auth }).then((r) => r.json());
for (const role of roles) role.chain = [{ subscription: 'agy', model: 'gemini-4-hydrogen-high' }];
await fetch(`${base}/settings`, { method: 'PUT', headers: auth, body: JSON.stringify({ roles }) }).then(async (r) => { if (!r.ok) throw new Error(await r.text()); });

const browser = await chromium.launch();
/** One device: the app with its own storage, its requests going to the daemon as the native side sends them. */
async function device(size) {
  const ctx = await browser.newContext({ viewport: size });
  await ctx.exposeFunction('__request', async ({ method, path, body, idempotencyKey }) => {
    try {
      const r = await fetch(base + path, { method, headers: { ...auth, ...(idempotencyKey && { 'idempotency-key': idempotencyKey }) }, body: body ? JSON.stringify(body) : undefined });
      const text = await r.text();
      return r.ok ? { ok: JSON.parse(text) } : { err: { kind: 'http', status: r.status, message: text } };
    } catch { return { err: { kind: 'unreachable', status: 0, message: 'Cannot reach goggins.' } }; }
  });
  await ctx.addInitScript((at) => {
    const commands = { local_daemon: () => ({ token: 'tok', url: at }), voice_status: () => ({ mode: 'local', model: { status: 'missing' } }),
      daemon_request: async (args) => { if (window.__cut) throw { kind: 'unreachable', status: 0, message: 'Cannot reach goggins.' }; const { ok, err } = await window.__request(args); if (err) throw err; return ok; } };
    window.__TAURI__ = { core: { invoke: async (cmd, args) => commands[cmd]?.(args) ?? null }, event: { listen: async () => () => {} } };
  }, base);
  const page = await ctx.newPage();
  await page.goto(url);
  await page.evaluate(async () => (await import('./nav.js')).showView('chat'));
  const agent = page.locator('#thread [data-author="agent"]');
  return { ctx, page, agent, human: page.locator('#thread [data-author="human"]'),
    say: async (text) => { await page.fill('#prompt-input', text); await page.press('#prompt-input', 'Enter'); },
    open: (title) => page.evaluate(async (t) => { const { chats } = await import('./store.js'); (await import('./chat.js')).openChat(chats.find((c) => c.title === t)); }, title),
    async has(title, yes = true) {
      const titles = () => page.evaluate(async () => (await import('./store.js')).chats.map((c) => c.title));
      for (const end = Date.now() + T.timeout; (await titles()).includes(title) !== yes; await page.waitForTimeout(100)) {
        assert(Date.now() < end, `${title} is ${yes ? 'missing' : 'still there'}: ${await titles()}`);
      }
    } };
}
const go = () => writeFileSync(join(dir, 'go'), '');
const hold = () => rmSync(join(dir, 'go'), { force: true });

const pc = await device({ width: 1280, height: 800 });
let phone = await device({ width: 360, height: 780 });
const g = 'pc and phone';
await check(g, 'a chat started on the PC shows on the phone while the agent works, with its step', async () => {
  await pc.say('SLOW plan');
  await phone.has('SLOW plan');
  await phone.open('SLOW plan');
  await phone.agent.last().locator('.step', { hasText: 'make' }).waitFor(T);
});
await check(g, 'a message sent from the phone waits its turn on both', async () => {
  await phone.say('from the phone');
  await pc.page.locator('#queue .queue-row', { hasText: 'from the phone' }).waitFor(T);
});
await check(g, 'the answers reach both, the second in the same agent session', async () => {
  go();
  for (const d of [pc, phone]) {
    await d.agent.first().getByText('session new').waitFor(T);
    await d.agent.last().getByText('session conv-1').waitFor(T);
    assert((await d.human.count()) === 2, `${await d.human.count()} questions`);
  }
});
await check(g, 'the PC switched off mid-job, the phone gets the answer and goes on in the same session', async () => {
  hold();
  await pc.say('SLOW again');
  await phone.agent.last().locator('.step').waitFor(T);
  await pc.ctx.close();
  go();
  await phone.agent.last().getByText('session conv-1').waitFor(T);
  await phone.say('still there?');
  await phone.human.last().getByText('still there?').waitFor(T);
  await phone.agent.nth(3).getByText('session conv-1').waitFor(T);
});
await check(g, 'both switched off mid-job, a new device finds the chat and the answer', async () => {
  hold();
  await phone.say('SLOW alone');
  await phone.agent.last().locator('.step').waitFor(T);
  await phone.page.waitForTimeout(500);
  await phone.ctx.close();
  go();
  phone = await device({ width: 360, height: 780 });
  await phone.has('SLOW plan');
  await phone.open('SLOW plan');
  await phone.agent.nth(4).getByText('session conv-1').waitFor(T);
  assert((await phone.human.count()) === 5, `${await phone.human.count()} questions`);
});
const pc2 = await device({ width: 1280, height: 800 });
await check(g, 'an edited message is replaced on the other device too', async () => {
  await pc2.has('SLOW plan');
  await pc2.open('SLOW plan');
  await pc2.human.last().locator('[data-action="edit"]').click(T);
  await pc2.say('edited');
  await phone.human.last().getByText('edited').waitFor(T);
  await phone.agent.last().getByText('session').waitFor(T);
  assert((await phone.human.count()) === 5, `${await phone.human.count()} questions`);
});
await check(g, 'a rename, a deletion and its undo travel', async () => {
  await pc2.page.evaluate(async () => { const s = await import('./store.js'); s.amend(s.chat, { title: 'Week' }); });
  await phone.has('Week');
  await pc2.page.evaluate(async () => { const s = await import('./store.js'); window.__was = s.chat; s.drop(s.chat); s.save(); });
  await phone.has('Week', false);
  await pc2.page.evaluate(async () => { const s = await import('./store.js'); s.restore(window.__was, 0); s.save(); });
  await phone.has('Week');
});
await check(g, 'a phone that loses the network mid-job picks the answer up by itself', async () => {
  await phone.open('Week');
  hold();
  await phone.say('SLOW tunnel');
  await phone.agent.last().locator('.step').waitFor(T);
  await phone.page.evaluate(() => { window.__cut = true; });
  daemon.kill('SIGSTOP');
  await phone.page.waitForTimeout(500);
  daemon.kill('SIGCONT');
  await phone.agent.last().getByText('Cannot reach goggins').waitFor({ timeout: 30000 });
  go();
  await phone.page.evaluate(() => { window.__cut = false; });
  await phone.agent.last().getByText('session conv-1').waitFor({ timeout: 40000 });
});
await check(g, 'after the daemon restarts, both still hold the same chat', async () => {
  daemon.kill();
  await new Promise((r) => daemon.once('exit', r));
  daemon = await start();
  const texts = (d) => d.page.locator('#thread .m-prose').allInnerTexts();
  await pc2.open('Week');
  await phone.say('back');
  await pc2.human.last().getByText('back').waitFor({ timeout: 20000 });
  await pc2.agent.last().getByText('session conv-1').waitFor(T);
  await phone.agent.last().getByText('session conv-1').waitFor(T);
  assert((await texts(pc2)).join('|') === (await texts(phone)).join('|'), `${await texts(pc2)} / ${await texts(phone)}`);
});
daemon.kill();
await new Promise((r) => daemon.once('exit', r));
rmSync(dir, { recursive: true, force: true });
await finish(browser);
