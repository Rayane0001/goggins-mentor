// The README's images, from the real app on a made-up day: `node app/tests/screenshots.mjs`, into docs/images. Needs magick.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, rmSync } from 'node:fs';
import { chromium, mockTauri, root, server, url, T } from './mock.mjs';

const out = `${root}/docs/images`;
mkdirSync(out, { recursive: true });

function demo() {
  const mock = window.__TAURI__.core.invoke;
  const now = Math.floor(Date.now() / 1000);
  const day = (n) => new Date(Date.now() + n * 864e5).toISOString().slice(0, 10);
  const brief = { day: day(0), days: [day(0), day(-1)], available_days: [day(0), day(-1)], has_audio: true, script: '',
    brief: ['## What you owe', '- The **10 km** you promised for three days ago. It is still open.', '- Chapter 4 of the thesis, due in two days. You have written 6 of 14 pages.', '',
      '## What you did', '- Up at 5:10, four days in a row.', '- Called your mother back. Kept.', '',
      '## Today', '- 09:00 Supervisor meeting', '- 18:30 Rain stops. That is your window for the run.', '',
      '## Your order', 'Four pages before lunch. Shoes on at 18:30, not 18:45.'].join('\n') };
  const answers = [
    ["I'm skipping the run tonight", ['Third time this week. Look at the list:', '', '- **Tuesday:** rain. You ran in rain in November.', '- **Thursday:** a late meeting. It ended at 17:40.', '- **Today:** tired.', '',
      'Being tired is information, not a decision. Here is the deal: shoes on, ten minutes out the door. If it is still a no after ten minutes, turn around and tell me so.', '', 'I moved the 10 km to **tonight, 18:30**. What time are you leaving?'].join('\n')],
    ['Plan my exam week', 'Five exams, six days. Hardest one first.'], ['Where does my money go?', 'Food delivery. Eleven times this month.']];
  const steps = [['Bash', 'Searching memory for running', 'goggins search running', 'commitments.md:3 Run 10 km'], ['Read', 'Reading commitments.md', 'commitments.md', '3 open, 2 late'], ['Edit', 'Writing commitments.md', 'commitments.md', 'ok']]
    .map(([tool, label, input, output]) => ({ tool, label, input, output, state: 'done' }));
  const asked = {};
  const activity = [
      { ts: now + 60, actor: 'coordinator', action: 'started', detail: 'Remember I run in the evening', task_id: 'a' },
      { ts: now + 65, actor: 'memory', action: 'committed', detail: 'a'.repeat(40), task_id: 'a' },
      { ts: now + 65, actor: 'memory', action: 'changed', detail: 'core.md, projects/marathon.md', task_id: 'a' },
      { ts: now + 70, actor: 'coordinator', action: 'started', detail: 'I called my mother back', task_id: 'b' },
      { ts: now + 75, actor: 'memory', action: 'committed', detail: 'c'.repeat(40), task_id: 'b' },
      { ts: now + 75, actor: 'memory', action: 'changed', detail: 'commitments.md, people/mum.md', task_id: 'b' }];
  const daemon = {
    '/commitments': () => ({ today: day(0), items: [
      { line: 3, status: 'open', text: 'Run **10 km**', due: day(-3), closed: null },
      { line: 4, status: 'open', text: 'Answer the landlord', due: day(-1), closed: null },
      { line: 5, status: 'open', text: 'Finish chapter 4 of the thesis', due: day(2), closed: null },
      { line: 6, status: 'open', text: 'No phone in bed until the exams are over', due: day(21), closed: null }] }),
    '/memory/core.md': () => '# Core\n\n- Finish the degree.\n- Run a marathon in spring.\n- Stop moving the hard thing to **tomorrow**.\n',
    '/memory': () => ['commitments.md', 'core.md', 'decisions.md', 'growth.md', 'money.md', `journal/${day(0)}.md`, `journal/${day(-1)}.md`, 'people/mum.md', 'people/supervisor.md', 'projects/marathon.md', 'projects/thesis.md'],
    '/brief': () => brief,
    '/schedules': () => [
      { id: 's1', title: 'Weekly weigh-in', calendar: 'Mon *-*-* 07:00:00', prompt: 'Ask me my weight and compare it with last week.', enabled: true, next: now + 86400, created: now },
      { id: 's2', title: 'Thesis check', calendar: '*-*-* 21:00:00', prompt: 'Ask how many pages I wrote today. Do not accept "some".', enabled: true, next: now + 7200, created: now }],
    '/approvals': () => [],
  };
  window.__TAURI__.core.invoke = async (cmd, args) => {
    if (cmd !== 'daemon_request') return mock(cmd, args);
    const p = args.path.split('?')[0];
    if (args.method === 'GET' && daemon[p]) return daemon[p]();
    if (args.method === 'GET' && p.startsWith('/jobs/') && p.endsWith('/steps')) return steps;
    const r = await mock(cmd, args);
    // The chat reads which model answered from here.
    if (p === '/activity') return [...r.filter((x) => x.task_id in asked), ...activity];
    if (p === '/ask') asked[r.id] = args.body.text;
    if (p === '/sync') return { ...r, brief, chats: [] };
    if (p.startsWith('/jobs/')) return { ...r, answer: answers.find(([q]) => q === asked[r.id])[1], work: 'Ran 2 commands, changed 1 file', finished: r.started + 14 };
    return r;
  };
}

const browser = await chromium.launch();
async function app(scheme, mobile) {
  const ctx = await browser.newContext({ locale: 'en-US', timezoneId: 'Europe/Paris', colorScheme: scheme, deviceScaleFactor: 2, isMobile: mobile, hasTouch: mobile, viewport: mobile ? { width: 390, height: 800 } : { width: 1280, height: 780 } });
  // A Friday at 17:10, so the images only change when the app does.
  await ctx.clock.setSystemTime(new Date('2027-01-15T17:10:00+01:00'));
  await ctx.addInitScript(mockTauri);
  await ctx.addInitScript(demo);
  const page = await ctx.newPage();
  await page.goto(url);
  const go = async (view) => {
    if (mobile) { await page.click('#menu-btn', T); await page.locator('#sidebar[data-open]').waitFor(T); }
    await page.click(`.nav [data-view="${view}"]`, T);
    await page.locator(`#view-${view}`).waitFor({ state: 'visible', ...T });
    await page.waitForTimeout(700);
  };
  const ask = async (text) => {
    await page.fill('#prompt-input', text);
    await page.locator('#prompt-input').press('Enter');
    await page.locator('#thread .m-byline').getByText('claude opus').waitFor({ timeout: 8000 });
    await page.waitForTimeout(700);
  };
  const shot = (name) => page.screenshot({ path: `${out}/${name}.png` });
  return { ctx, page, go, ask, shot };
}
const webp = (name, ...args) => {
  execFileSync('magick', [...args, '-quality', '88', `${out}/${name}.webp`]);
};
const png = (n) => `${out}/${n}.png`;

for (const scheme of ['light', 'dark']) {
  const { ctx, page, go, ask, shot } = await app(scheme, false);
  await go('chat');
  for (const q of ['Where does my money go?', 'Plan my exam week', "I'm skipping the run tonight"]) {
    if (await page.locator('#thread .m-byline').count()) await page.locator('#sidebar').getByRole('button', { name: 'New chat' }).first().click(T);
    await ask(q);
  }
  await shot('chat');
  webp(`chat-${scheme}`, png('chat'));
  await go('today');
  await shot('today');
  webp(`today-${scheme}`, png('today'));
  await ctx.close();
}

{
  const { ctx, go, ask, shot } = await app('dark', true);
  await go('today'); await shot('p1');
  await go('chat'); await ask("I'm skipping the run tonight"); await shot('p2');
  await go('show'); await shot('p3');
  await ctx.close();
  // Round corners and a gap between the phones, on nothing.
  const round = (n) => ['(', png(n), '(', '+clone', '-alpha', 'extract', '-fill', 'black', '-colorize', '100', '-fill', 'white', '-draw', 'roundrectangle 0,0,779,1599,56,56', ')', '-alpha', 'off', '-compose', 'CopyOpacity', '-composite', '-compose', 'over', '-bordercolor', 'none', '-border', '30x0', ')'];
  webp('phone', '-background', 'none', ...['p1', 'p2', 'p3'].flatMap(round), '+append');
}

{
  const ctx = await browser.newContext({ deviceScaleFactor: 2, viewport: { width: 1280, height: 400 } });
  const page = await ctx.newPage();
  await page.goto(url);
  const word = readFileSync(`${root}/app/src/index.html`, 'utf8').match(/<symbol id="wordmark"[^>]*>(.*?)<\/symbol>/)[1];
  await page.evaluate((w) => {
    document.body.innerHTML = `<div id="b"><svg viewBox="0 0 396 198">${w}</svg><p>It remembers what you said you would do.</p></div>`;
    const css = { b: 'position:fixed;inset:0;background:#FFBE0B;color:#151514;display:flex;align-items:center;gap:72px;padding:0 88px;border-radius:28px', svg: 'height:220px;fill:currentColor;flex:none', p: "font:800 52px/1.12 Overpass;margin:0;max-width:11em;color:#151514" };
    for (const [k, v] of Object.entries(css)) document.querySelector(k === 'b' ? '#b' : `#b ${k}`).style.cssText = v;
    document.documentElement.style.background = document.body.style.background = 'transparent';
  }, word);
  await page.waitForTimeout(500);
  await page.screenshot({ path: png('banner'), omitBackground: true });
  webp('banner', png('banner'));
}

for (const n of ['chat', 'today', 'p1', 'p2', 'p3', 'banner']) rmSync(png(n));
await browser.close();
server.close();
