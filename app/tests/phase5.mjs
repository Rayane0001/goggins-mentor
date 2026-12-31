// Phase 5 UI checks: offline capture replay, approvals, offline morning show player, incoming call overlay, chat sync.
import { chromium, SHOTS, VIEWPORTS, openApp, check, assert, T, finish } from './mock.mjs';

const overflow = (page) => page.evaluate(() => {
  const w = innerWidth;
  const out = [...document.querySelectorAll('body *')].filter((e) => e.checkVisibility({ visibilityProperty: true }))
    .map((e) => [e, e.getBoundingClientRect()]).filter(([, r]) => r.width > 0 && r.right > w + 1)
    .filter(([e]) => !e.parentElement.closest('pre, .table-scroll'))
    .map(([e, r]) => `${e.tagName}#${e.id} right=${Math.round(r.right)}`);
  return { scroll: document.scrollingElement.scrollWidth, w, out: out.slice(0, 8) };
});

const browser = await chromium.launch();
for (const vp of VIEWPORTS.filter((v) => !process.argv[2] || v.label === process.argv[2])) {
  const g = vp.label;
  const { ctx, page, errors, go } = await openApp(browser, vp);

  await check(g, 'the mark rests between moves while Goggins works, and the composer keeps its height', async () => {
    await go('chat');
    const height = () => page.locator('#chat-form').evaluate((f) => f.offsetHeight);
    await page.locator('#engine select').first().waitFor(T);
    const before = await height();
    await page.evaluate(() => localStorage.setItem('hold', '1'));
    await page.fill('#prompt-input', 'work');
    await page.locator('#prompt-input').press('Enter');
    await page.locator('#thread .mark-live').waitFor(T);
    assert((await height()) === before, `composer ${before} → ${await height()}`);
    const frames = await page.evaluate(async () => {
      let n = 0;
      const ask = window.requestAnimationFrame;
      window.requestAnimationFrame = (f) => { n += 1; return ask(f); };
      await new Promise((r) => setTimeout(r, 3000));
      window.requestAnimationFrame = ask;
      return n;
    });
    assert(frames > 0 && frames < 60, `${frames} frames in 3 s`);
    await page.evaluate(() => localStorage.removeItem('hold'));
    await page.locator('#thread .m-byline').getByText('claude opus').waitFor(T);
    await go('today');
  });

  await check(g, 'offline capture queues and delivers exactly once on reconnect', async () => {
    await page.evaluate(() => { window.__offline = true; window.__captures = []; });
    await page.fill('#capture-input', 'Offline note 5km run');
    await page.click('#capture-form button[type="submit"]', T);
    await page.locator('#capture-status').getByText('Saved offline').waitFor(T);
    assert((await page.evaluate(() => window.__captures.length)) === 0, 'sent while offline');
    await page.evaluate(() => { window.__offline = false; window.dispatchEvent(new Event('online')); });
    await page.waitForTimeout(300);
    const caps = await page.evaluate(() => window.__captures);
    assert(caps.length === 1 && caps[0] === 'Offline note 5km run', `captures=${JSON.stringify(caps)}`);
  });

  await check(g, 'today: what is owed counts, ticks, and goes back when refused', async () => {
    const owed = page.locator('#today-owed');
    const row = page.locator('#today-commitments li', { hasText: '10 km' });
    await owed.getByText('2 owed').waitFor(T);
    const head = () => page.locator('#view-today .view-head').evaluate((h) => getComputedStyle(h).backgroundColor);
    await page.waitForFunction(() => getComputedStyle(document.querySelector('#view-today .view-head')).backgroundColor === 'rgb(255, 190, 11)', null, T);
    assert(await row.locator('.owed-note').getByText('13 days late').count(), 'no lateness');
    assert((await page.locator('#today-commitments li').count()) === 3, 'an old kept commitment is shown');
    await page.evaluate(() => { window.__stale = true; });
    await row.locator('.tick').click(T);
    await page.locator('#today-status').getByText('changed since this screen loaded').waitFor(T);
    assert((await owed.innerText()).toLowerCase() === '2 owed', 'a refused tick stays');
    await page.evaluate(() => { window.__stale = false; });
    await row.locator('.tick').click(T);
    await page.locator('#today-commitments li[data-state="done"]').waitFor(T);
    await owed.getByText('1 owed').waitFor(T);
    await page.evaluate(() => { window.__offline = true; });
    await page.locator('#today-commitments li', { hasText: 'Call the bank' }).locator('.tick').click(T);
    await owed.getByText('All paid').waitFor(T);
    await page.waitForTimeout(700);
    assert((await head()) === 'rgba(0, 0, 0, 0)', `the head is still ${await head()} once all is paid`);
    await page.locator('#today-status').getByText('Saved on this device').waitFor(T);
    await page.evaluate(() => { window.__offline = false; window.dispatchEvent(new Event('online')); });
    await page.waitForFunction(() => window.__commitments.find((c) => c.line === 5).status === 'kept', null, T);
    const aside = await page.locator('.today').evaluate((t) => t.scrollWidth - t.clientWidth);
    assert(aside <= 0, `Today slides sideways by ${aside}px`);
    const top = (sel) => page.locator(sel).evaluate((e) => e.getBoundingClientRect());
    assert((await top('#today-refresh')).top < (await top('#today-owed')).bottom, 'Refresh fell under the headline');
    await page.screenshot({ path: `${SHOTS}/${g}-today-paid.png` });
  });

  await check(g, 'show view caches brief and plays audio offline', async () => {
    await go('show');
    await page.locator('#show-brief').getByText('Accountability checked').waitFor(T);
    await page.locator('#show-play').waitFor({ state: 'visible', ...T });
    await page.locator('#show-time').getByText('/ 00:00').waitFor(T);
    await page.click('#show-play', T);
    await page.waitForFunction(() => document.querySelector('#show-brief').style.getPropertyValue('--heard') === '100%', null, T);
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `overflow ${JSON.stringify(o)}`);
    await page.screenshot({ path: `${SHOTS}/${g}-show.png` });
    await page.evaluate(() => { window.__offline = true; });
    await page.click('#show-refresh', T);
    await page.locator('#show-meta').getByText('Cached for offline playback').waitFor(T);
    assert(await page.locator('#show-audio').getAttribute('src'), 'missing offline audio src');
    await page.evaluate(() => { window.__offline = false; });
  });

  await check(g, 'approvals view shows attention card and resolves with one tap', async () => {
    await go('approvals');
    await page.locator('.approval-card[data-state="attention"]').getByText('Run skill send-note').waitFor(T);
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `overflow ${JSON.stringify(o)}`);
    await page.screenshot({ path: `${SHOTS}/${g}-approvals.png` });
    await page.locator('.approval-card button', { hasText: 'Approve' }).click(T);
    await page.locator('.approval-card[data-state="verified"]').getByText('executed').waitFor(T);
  });

  await check(g, 'incoming call overlay opens on call notification and Answer acks + speaks', async () => {
    await page.evaluate(() => {
      document.dispatchEvent(new CustomEvent('goggins-notifications', {
        detail: [{ id: 'call-42', kind: 'call', title: 'Goggins', body: 'Time to run.' }],
      }));
    });
    await page.locator('#call-overlay').waitFor({ state: 'visible', ...T });
    await page.waitForTimeout(400);
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `overflow ${JSON.stringify(o)}`);
    await page.screenshot({ path: `${SHOTS}/${g}-call.png` });
    await page.click('#call-answer', T);
    await page.locator('#call-overlay').waitFor({ state: 'hidden', ...T });
    await page.waitForTimeout(200);
    const acked = await page.evaluate(() => window.__ackedNotifs || []);
    assert(acked.includes('call-42'), `acked=${JSON.stringify(acked)}`);
  });

  await check(g, 'cross-device chat sync pulls remote chat from /sync', async () => {
    await page.evaluate(() => {
      window.__remoteChats = [{
        id: 'remote-99',
        title: 'From Phone',
        updated: Date.now() + 5000,
        messages: [{ role: 'human', key: 'r/1', text: 'Synced hello', time: Date.now() }],
      }];
      window.dispatchEvent(new Event('online'));
    });
    await page.waitForTimeout(300);
    const stored = await page.evaluate(() => JSON.parse(localStorage.getItem('goggins.chats') || '[]'));
    assert(stored.some((c) => c.id === 'remote-99' && c.title === 'From Phone'), `chats=${JSON.stringify(stored)}`);
  });

  await check(g, 'memory: names to read, what is always read first, daily files newest first', async () => {
    await go('memory');
    await page.locator('#memory-list button').first().waitFor(T);
    const rows = await page.locator('#memory-list button').allInnerTexts();
    assert(/^Core\s+Read first/.test(rows[0]) && rows[1] === 'Commitments', rows.join(' | '));
    const days = await page.locator('#memory-list button[data-path^="journal/"]').evaluateAll((bs) => bs.map((b) => b.dataset.path));
    assert(days.join() === 'journal/2025-12-28.md,journal/2025-12-27.md', days.join());
    assert(!rows.some((r) => /\.md|2025-/.test(r)), rows.join(' | '));
  });
  await check(g, 'agents: an engine opens in place, stays open while edited, and saves', async () => {
    await go('agents');
    const engine = page.locator('#agents-roles .road > li').first();
    await engine.getByText('Opus, high effort').waitFor(T);
    assert(!(await engine.locator('select').first().isVisible()), 'editor open before a tap');
    await page.screenshot({ path: `${SHOTS}/${g}-agents.png` });
    await engine.locator('summary').click(T);
    await engine.locator('[data-key="0.0.effort"]').selectOption('low', T);
    await engine.getByText('Opus, low effort').waitFor(T);
    assert(await engine.locator('select').first().isVisible(), 'editor closed by its own change');
    await page.screenshot({ path: `${SHOTS}/${g}-agents-open.png` });
    await page.click('#agents-save', T);
    await page.locator('#agents-saved').waitFor({ state: 'visible', ...T });
    assert(await page.evaluate(() => window.__putSettings.roles[0].chain[0].effort) === 'low', 'effort not saved');
    await page.evaluate(() => { delete window.__putSettings; });
  });
  await check(g, 'privacy toggle names active provider and persists', async () => {
    await go('settings');
    assert((await page.locator('#full-rights-btn').getAttribute('aria-pressed')) === 'true', 'full rights unset, as in an older install, should show on');
    await page.click('#full-rights-btn', T);
    assert((await page.evaluate(() => window.__prefs?.full_rights)) === 'false', 'full_rights pref not saved');
    await page.locator('#screen-privacy-hint').getByText('Anthropic').waitFor(T);
    await page.evaluate(() => { window.__prefsFail = true; });
    await page.click('#full-rights-btn', T);
    await page.locator('#full-rights-hint').getByText('The disk is full').waitFor(T);
    assert((await page.locator('#full-rights-btn').getAttribute('aria-pressed')) === 'false', 'a refused save left the switch on');
    await page.evaluate(() => { window.__prefsFail = false; });
    await page.click('#screen-privacy-btn', T);
    assert((await page.evaluate(() => window.__prefs?.screen_enabled)) === 'false', 'pref not saved');
  });

  await check(g, 'pairing starts the phone\'s background service at once', async () => {
    await page.evaluate(() => { window.GogginsAndroid = { configureSync: (url, token) => { window.__sync = [url, token]; } }; });
    if (!await page.locator('#connection').evaluate((d) => d.open)) await page.click('#connection summary', T);
    await page.click('#settings-form [type="submit"]', T);
    await page.waitForFunction(() => window.__sync?.[1] === 'tok', null, T);
    await page.evaluate(() => { delete window.GogginsAndroid; });
  });

  await check(g, 'phone messages: Android is asked first, and the next tap syncs', async () => {
    await page.evaluate(() => {
      let asked = 0;
      window.__reads = 0;
      window.GogginsAndroid = {
        askPhoneSources: () => asked++ === 0, drainNotifications: () => '[]', readCallLog: () => '[]',
        readSms: () => { window.__reads += 1; return '[]'; },
      };
      document.getElementById('android-sources-field').hidden = false;
    });
    await page.click('#android-sync-btn', T);
    await page.locator('#android-sources-status').getByText('tap Sync again').waitFor(T);
    assert(await page.evaluate(() => window.__reads) === 0, 'read before Android answered');
    await page.click('#android-sync-btn', T);
    await page.locator('#android-sources-status').getByText('No new SMS').waitFor(T);
    await page.evaluate(() => { delete window.GogginsAndroid; });
  });

  await check(g, 'no console or page errors', async () => {
    assert(!errors.length, errors.join(' | '));
  });

  await ctx.close();
}

await finish(browser);
