// Headless UI check of the app frontend against a mocked Tauri bridge, at the owner's phone (360 dp) and on desktop.
// Run from anywhere: `node app/tests/ui.mjs`, or one size alone with `360` or `1280` after it. Screenshots go to /tmp/goggins-ui/.
import { chromium, SHOTS, VIEWPORTS, openApp, check, assert, T, finish } from './mock.mjs';

const VIEWS = ['today', 'chat', 'memory', 'activity', 'schedules', 'agents', 'settings'];

// Visible elements whose right edge passes the viewport, as short selectors; content a scroller clips does not count.
const overflow = (page) => page.evaluate(() => {
  const name = (e) => e.tagName.toLowerCase() + (e.id ? `#${e.id}` : '') + [...e.classList].map((c) => `.${c}`).join('');
  const w = innerWidth;
  const out = [...document.querySelectorAll('body *')].filter((e) => e.checkVisibility({ visibilityProperty: true }))
    .map((e) => [e, e.getBoundingClientRect()]).filter(([, r]) => r.width > 0 && r.right > w + 1)
    .filter(([e]) => !e.parentElement.closest('pre, .table-scroll'))
    .map(([e, r]) => `${name(e)} right=${Math.round(r.right)}`);
  return { scroll: document.scrollingElement.scrollWidth, w, out: out.slice(0, 8) };
});

const browser = await chromium.launch();
for (const vp of VIEWPORTS.filter((v) => !process.argv[2] || v.label === process.argv[2])) {
  const g = vp.label;
  const { ctx, page, errors, go, openChats } = await openApp(browser, vp);

  for (const view of VIEWS) {
    await check(g, `${view}: opens${vp.mobile ? ' through the Menu drawer' : ''}`, () => go(view));
    await page.waitForTimeout(300);
    await check(g, `${view}: no horizontal overflow`, async () => {
      const o = await overflow(page);
      assert(o.scroll <= o.w && !o.out.length, `scrollWidth=${o.scroll} viewport=${o.w} ${o.out.join(', ')}`);
    });
    await page.screenshot({ path: `${SHOTS}/${g}-${view}.png` });
  }

  const input = page.locator('#prompt-input');
  const agent = page.locator('#thread [data-author="agent"]');
  const human = page.locator('#thread [data-author="human"]');
  const sendText = async (text) => { await input.fill(text); await input.press('Enter'); };
  const lastReply = () => agent.last().locator(':scope > .m-prose');
  await go('chat');

  await check(g, 'chat: Enter sends and the reply renders Markdown', async () => {
    await sendText('What do I do today?');
    await human.last().getByText('What do I do today?').waitFor(T);
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    for (const sel of [':is(h3, h4, h1, h2)', 'ul > li', 'strong', 'code']) {
      assert(await lastReply().locator(sel).count(), `no ${sel} in the reply`);
    }
  });
  await page.screenshot({ path: `${SHOTS}/${g}-chat-reply.png` });
  await check(g, 'chat: composer inside the viewport after a long reply', async () => {
    const r = await page.locator('#chat-form').boundingBox();
    const { width, height } = page.viewportSize();
    assert(r && r.y >= 0 && r.y + r.height <= height + 1 && r.x + r.width <= width + 1, `composer box ${JSON.stringify(r)}`);
  });
  await check(g, 'chat: no horizontal overflow with a reply', async () => {
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `scrollWidth=${o.scroll} ${o.out.join(', ')}`);
  });
  if (vp.mobile) await check(g, 'chat: buttons at least 24px tall', async () => {
    const small = await page.$$eval('#view-chat button', (bs) => bs.filter((b) => b.checkVisibility())
      .map((b) => [b.id || b.className || b.textContent.trim(), b.getBoundingClientRect().height]).filter(([, h]) => h < 24));
    assert(!small.length, small.map(([n, h]) => `${n}=${h}px`).join(', '));
  });
  await check(g, 'chat: a failed job shows an error block', async () => {
    await page.evaluate(() => { window.__fail = 1; });
    await sendText('Fail please');
    await page.locator('#thread [data-author="agent"][data-state="error"]').last().getByText('agy quota').waitFor(T);
  });
  await check(g, 'chat: mic with no model shows the download button', async () => {
    await page.click('#mic-btn', T);
    await page.locator('#voice-bar').waitFor({ state: 'visible', ...T });
    await page.locator('#voice-download').waitFor({ state: 'visible', ...T });
  });

  const n = 'new chat ' + g;
  await check(n, 'fenced code as pre > code, numbered list as ol', async () => {
    await sendText('again');
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    assert(await lastReply().locator('pre > code').count(), 'no pre > code');
    assert(await lastReply().locator('ol > li').count(), 'no ol > li');
  });
  await check(n, 'every message has a copy action', async () => {
    const total = await page.locator('#thread [data-author]').count();
    const withCopy = await page.locator('#thread [data-author]:has(.msg-actions [data-action="copy"])').count();
    assert(total && withCopy === total, `${withCopy} of ${total} messages have copy`);
  });
  await check(n, 'the last human message can be edited', async () => {
    await input.fill('');
    await human.last().locator('[data-action="edit"]').click(T);
    assert((await input.inputValue()) === 'again', `composer holds "${await input.inputValue()}"`);
    await input.fill('');
  });
  await check(n, 'a failed reply offers retry, which resends', async () => {
    await page.evaluate(() => { window.__fail = 1; });
    await sendText('flaky');
    await page.locator('#thread [data-action="retry"]').last().click(T);
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    assert(!(await agent.last().getAttribute('data-state')), 'last reply still in error');
  });
  await check(n, 'retry after a lost connection waits for the same job instead of asking again', async () => {
    await page.evaluate(() => { window.__drop = 1; });
    await sendText('lost');
    const before = await page.evaluate(() => window.__asks);
    await page.locator('#thread [data-action="retry"]').last().click(T);
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    const asks = await page.evaluate(() => window.__asks);
    assert(asks === before, `asked ${asks - before} more time(s)`);
  });
  await check(n, 'a reply pending when the app closes resumes on the next launch', async () => {
    await page.evaluate(() => localStorage.setItem('hold', '1'));
    await sendText('pending');
    await agent.last().locator('.m-status[data-state="thinking"], .step').first().waitFor(T);
    await page.evaluate(() => localStorage.removeItem('hold'));
    await page.reload();
    await go('chat');
    await agent.last().locator('h3').getByText('Plan').waitFor(T);
  });
  await check(n, 'while it works the reply shows its steps and draft, and Stop ends it', async () => {
    await page.evaluate(() => { localStorage.setItem('hold', '1'); window.__polls = 0; });
    await sendText('stop me');
    await agent.last().locator('.step[data-state="running"]').getByText('Reading commitments.md').waitFor(T);
    await lastReply().getByText('You said six.').waitFor(T);
    await page.screenshot({ path: `${SHOTS}/${g}-working.png` });
    const drift = await page.evaluate(() => [...document.querySelectorAll('#thread [data-author="human"]')].at(-1).getBoundingClientRect().top
      - document.getElementById('thread-scroll').getBoundingClientRect().top);
    assert(Math.abs(drift) < 2, `the question slid ${Math.round(drift)}px from the top while the reply updated`);
    const send = page.locator('#send-btn');
    assert((await send.textContent()) === 'Stop', `button reads ${await send.textContent()}`);
    await sendText('');
    assert(!(await page.evaluate(() => window.__stopped)), 'Enter stopped the reply');
    await send.click(T);
    await lastReply().getByText('Stopped. Nothing it was in the middle of writing was kept.').waitFor(T);
    await agent.last().locator('[data-action="retry"]').waitFor(T);
    assert((await send.textContent()) === 'Send', 'button still reads Stop');
    await page.evaluate(() => { localStorage.removeItem('hold'); window.__stopped = null; });
    await input.fill('');
  });
  await check(n, 'jump to latest appears when scrolled up and scrolls down', async () => {
    const scroller = page.locator('#thread-scroll');
    await scroller.evaluate((s) => { s.scrollTop = 0; s.dispatchEvent(new Event('scroll')); });
    await page.locator('#jump-latest').waitFor({ state: 'visible', ...T });
    await page.click('#jump-latest', T);
    await page.waitForFunction(() => { const s = document.getElementById('thread-scroll'); return s.scrollHeight - s.scrollTop - s.clientHeight < 8; }, null, T);
  });
  await check(n, 'the thread persists in localStorage and survives a reload', async () => {
    const before = await human.count();
    const saved = await page.evaluate(() => localStorage.getItem('goggins.chats'));
    assert(saved && saved.includes('What do I do today?'), 'goggins.chats missing or without the thread');
    await page.reload();
    await go('chat');
    await page.waitForTimeout(200);
    assert((await human.count()) === before, `${await human.count()} human messages after reload, ${before} before`);
  });
  await check(n, 'New chat clears the thread', async () => {
    await page.click('#chat-new', T);
    assert(!(await page.locator('#thread [data-author]').count()), 'thread not empty');
    assert(await page.locator('#chat-empty').isVisible(), '#chat-empty hidden');
  });
  await check(n, 'starters fill the composer', async () => {
    await page.locator('#chat-empty .starter').first().click(T);
    assert((await input.inputValue()).trim(), 'composer still empty');
  });
  await check(n, 'the composer grows with multi-line input', async () => {
    await input.fill('');
    const h0 = (await input.boundingBox()).height;
    await input.fill('one\ntwo\nthree\nfour\nfive\nsix');
    await page.waitForTimeout(100);
    const h1 = (await input.boundingBox()).height;
    assert(h1 > h0, `height ${h0} → ${h1}`);
    await input.fill('');
  });

  // ── shell checks ──
  const visible = (sel) => page.locator(sel).isVisible();
  await check(g, 'today: each card names its file once and wiki-links are links', async () => {
    await go('today');
    await page.locator('#today-core a.wiki').first().waitFor(T);
    const core = await page.locator('#view-today').getByText('Core', { exact: true }).count();
    assert(core === 1, `"Core" shown ${core} times`);
    const text = await page.locator('#today-core').innerText();
    assert(!/\[\[(?!code)/.test(text), `raw brackets in "${text}"`);
  });
  await check(g, 'today: a wiki-link opens its file in Memory, Back returns', async () => {
    await page.locator('#today-core a.wiki', { hasText: 'Someone' }).click(T);
    await page.locator('#memory-file h2', { hasText: 'Someone With A Long Name' }).waitFor(T);
    if (vp.mobile) assert(!(await visible('#memory-list')), 'list still shown beside the file on the phone');
    await page.goBack();
    if (vp.mobile) {
      await page.locator('#memory-list').waitFor({ state: 'visible', ...T });
      assert(!(await visible('#memory-file')), 'file still shown after Back');
    }
    await page.goBack();
    await page.locator('#view-today').waitFor({ state: 'visible', ...T });
  });
  await check(g, 'memory: no "on the left" on any screen', async () => {
    await go('memory');
    assert(!(await page.locator('#view-memory').innerText()).includes('on the left'), 'says on the left');
  });
  if (vp.mobile) await check(g, 'back: closes the drawer first, then returns a screen', async () => {
    await go('activity');
    await page.click('#menu-btn', T);
    await page.goBack();
    await page.locator('#sidebar:not([data-open])').waitFor({ state: 'attached', ...T });
    assert(await visible('#view-activity'), 'Back left Activity while closing the drawer');
    await page.goBack();
    await page.locator('#view-memory').waitFor({ state: 'visible', ...T });
  });
  await check(g, 'activity: newest first', async () => {
    await go('activity');
    await page.locator('#activity-log li').first().waitFor(T);
    const last = await page.locator('#activity-log li').last().innerText();
    assert(last.includes('Started'), `oldest entry not last: ${last}`);
  });
  await check(g, 'activity: a change is named by its files, never by its hash', async () => {
    const text = await page.locator('#activity-log').innerText();
    assert(/Core, Bob, Journal \(.*2025.*\),? and Taxonomy/.test(text) && text.split('I now run at 7').length === 2, text.slice(0, 300));
    assert(text.includes('Changed Core and Bob') && !/aaaaaaa|memory changed/i.test(text), text.slice(0, 200));
  });
  await check(g, 'activity: Undo asks to confirm, and a conflict reads as a sentence', async () => {
    const undo = page.locator('#activity-log button', { hasText: 'Undo' }).first();
    await undo.click(T);
    await page.locator('#activity-log button', { hasText: 'Confirm undo' }).waitFor(T);
    assert(!(await page.evaluate(() => window.__undos)), 'one tap already undid');
    await page.evaluate(() => { window.__undoConflict = 1; });
    await page.locator('#activity-log button', { hasText: 'Confirm undo' }).click(T);
    const err = await page.locator('#activity-log .m-error').innerText(T);
    assert(/conflicts/.test(err) && !/git|HTTP/.test(err), `error: ${err}`);
    await page.evaluate(() => { window.__undoConflict = 0; });
  });
  await check(g, 'unpaired: Refresh and Send say why', async () => {
    await page.evaluate(() => localStorage.removeItem('goggins.apiToken'));
    await page.click('#activity-refresh', T);
    await page.locator('#setup-banner[data-fresh]').waitFor(T);
    assert(/not paired/.test(await page.locator('#setup-text').innerText()), 'banner without the reason');
    await go('chat');
    await input.fill('hello');
    await input.press('Enter');
    await page.locator('#setup-banner[data-fresh]').waitFor(T);
    const thread = page.locator('#thread');
    await thread.locator('[data-author="human"]').last().getByText('hello').waitFor(T);
    const reply = thread.locator('[data-author="agent"][data-state="error"]').last();
    await reply.locator('[data-action="retry"]').waitFor(T);
    await page.screenshot({ path: `${SHOTS}/${g}-unpaired-send.png` });
    await reply.locator('[data-action="connect"]').click(T);
    await page.locator('#view-settings').waitFor({ state: 'visible', ...T });
  });
  await check(g, 'connection: a server address that is not one is refused, not saved', async () => {
    await page.fill('#server-url', 'not an address');
    await page.fill('#api-token', 'tok');
    await page.click('#settings-form [type="submit"]', T);
    await page.locator('#settings-error').getByText('Allowed server addresses').waitFor(T);
    assert(await page.evaluate(() => localStorage.getItem('goggins.serverUrl') !== 'not an address'), 'saved anyway');
    assert(await page.evaluate(() => !localStorage.getItem('goggins.apiToken')), 'key saved with a bad address');
  });
  await check(g, 'connection: a refused key is not saved, the right one hides the banner', async () => {
    await page.fill('#server-url', 'http://127.0.0.1:7717');
    await page.fill('#api-token', 'wrong');
    await page.click('#settings-form [type="submit"]', T);
    await page.locator('#settings-error').getByText('refused').waitFor(T);
    assert(await visible('#setup-banner'), 'banner hidden by a wrong key');
    assert(await page.evaluate(() => !localStorage.getItem('goggins.apiToken')), 'refused key saved');
    await page.fill('#api-token', 'tok');
    await page.click('#settings-form [type="submit"]', T);
    await page.locator('#settings-saved').waitFor({ state: 'visible', ...T });
    assert(!(await visible('#setup-banner')), 'banner still shown once paired');
    await go('chat'); await go('settings');
    assert(!(await visible('#server-url')), 'connection still open once paired');
  });
  if (vp.mobile) await check(g, 'keyboard open: the top bar and composer stay on screen', async () => {
    await go('chat');
    await page.setViewportSize({ width: 360, height: 400 });
    await input.focus();
    await page.waitForTimeout(200);
    const bar = await page.locator('.topbar').boundingBox();
    const form = await page.locator('#chat-form').boundingBox();
    const scrolled = await page.evaluate(() => document.scrollingElement.scrollTop + document.scrollingElement.scrollHeight - innerHeight);
    await page.setViewportSize(vp.opts.viewport);
    assert(bar.y >= 0 && bar.y < 2, `top bar at ${bar.y}`);
    assert(form.y + form.height <= 401, `composer bottom ${form.y + form.height}`);
    assert(scrolled <= 0, `document scrolls by ${scrolled}`);
  });

  // ── chat checks ──
  const c = 'chats ' + g;
  await go('chat');
  await page.click('#chat-new', T);
  await check(c, 'New chat keeps the previous chat, which the list reopens', async () => {
    await sendText('first chat question');
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    await page.click('#chat-new', T);
    assert(!(await page.locator('#thread [data-author]').count()), 'new chat not empty');
    await openChats();
    await page.locator('#chats-list .chat-pick', { hasText: 'first chat question' }).click(T);
    await human.last().getByText('first chat question').waitFor(T);
    assert((await page.locator('#chat-title').textContent()).includes('first chat question'), 'title not shown');
  });
  await check(c, 'a second message sends the earlier turns as history', async () => {
    await sendText('follow-up');
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    const ask = await page.evaluate(() => window.__lastAsk);
    assert(ask.text === 'follow-up' && ask.history.length === 2 && ask.history[0].text === 'first chat question', JSON.stringify(ask).slice(0, 120));
  });
  await check(c, 'after a send the question stays at the top while the reply grows beneath it', async () => {
    const top = await human.last().evaluate((b) => b.getBoundingClientRect().top - document.getElementById('thread-scroll').getBoundingClientRect().top);
    assert(Math.abs(top) < 30, `question ${Math.round(top)}px from the top`);
  });
  await check(c, 'a wide code block scrolls inside its message', async () => {
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `scrollWidth=${o.scroll} ${o.out.join(', ')}`);
    const pre = await lastReply().locator('pre').last().evaluate((e) => [e.scrollWidth, e.clientWidth]);
    assert(pre[0] > pre[1], `pre does not scroll ${pre}`);
  });
  await check(c, 'deleting a chat offers Undo, which brings it back', async () => {
    await openChats();
    const before = await page.locator('#chats-list .chat-row').count();
    const row = page.locator('#chats-list .chat-row', { hasText: 'first chat question' });
    await row.locator('[data-action="more"]').click(T);
    const del = row.locator('[data-action="delete"]');
    await del.click(T);
    assert((await del.innerText()) === 'Confirm delete', 'delete did not ask');
    await page.screenshot({ path: `${SHOTS}/${g}-delete-confirm.png` });
    assert((await page.locator('#chats-list .chat-row').count()) === before, 'deleted without asking');
    await del.click(T);
    await page.locator('#toast').waitFor({ state: 'visible', ...T });
    assert((await page.locator('#chats-list .chat-row').count()) === before - 1, 'chat not removed');
    await page.click('#toast-undo', T);
    await human.last().getByText('follow-up').waitFor(T);
    await openChats();
    assert((await page.locator('#chats-list .chat-row').count()) === before, 'chat not restored');
    await page.keyboard.press('Escape');
  });
  await check(c, 'the model and effort show in the chat and change from there', async () => {
    await page.locator('#engine-model').waitFor({ state: 'visible', ...T });
    assert(await page.inputValue('#engine-model') === 'claude|opus', 'model not shown');
    assert(await page.inputValue('#engine-effort') === 'high', 'effort not shown');
    const put = (model, effort) => page.waitForFunction(([m, e]) => {
      const c = window.__putSettings?.roles[0].chain[0];
      return c?.model === m && (c?.effort ?? null) === e;
    }, [model, effort], T).catch(async () => {
      throw new Error(`saved ${JSON.stringify(await page.evaluate(() => window.__putSettings?.roles[0].chain[0]))}, wanted ${model} ${effort}`);
    });
    await page.selectOption('#engine-effort', 'medium', T);
    await put('opus', 'medium');
    // agy's per-effort variants show as one model with its own efforts.
    const models = await page.locator('#engine-model option').allInnerTexts();
    assert(!models.some((t) => /-(high|low)$|\((High|Low|XHigh)\)/.test(t)) && models.includes('Gemini 4 Hydrogen'), `models: ${models}`);
    await page.selectOption('#engine-model', 'agy|gemini-4-hydrogen', T);
    await put('gemini-4-hydrogen-high', null);
    const efforts = await page.locator('#engine-effort option').allInnerTexts();
    assert(efforts.join() === 'Low,High,Extra high', `efforts: ${efforts}`);
    await page.selectOption('#engine-effort', 'low', T);
    await put('gemini-4-hydrogen-low', null);
    await page.selectOption('#engine-model', 'agy|claude-opus-5-5', T);
    await put('claude-opus-5-5-low', null);
    await page.selectOption('#engine-model', 'agy|gemini-pro-orchestrator', T);
    await put('gemini-pro-orchestrator', null);
    await page.locator('#engine-effort').waitFor({ state: 'detached', ...T });
    // Every select shows its whole text, and nothing of the picker covers the thread.
    const cut = await page.evaluate(() => [...document.querySelectorAll('#engine select')].filter((s) => s.checkVisibility()).map((s) => {
      const c = document.createElement('canvas').getContext('2d');
      const st = getComputedStyle(s);
      c.font = st.font;
      return [s.id, c.measureText(s.selectedOptions[0].text).width, s.clientWidth - parseFloat(st.paddingLeft) - parseFloat(st.paddingRight)];
    }).filter(([, text, room]) => text > room + 1));
    assert(!cut.length, `cut: ${JSON.stringify(cut)}`);
    const o = await overflow(page);
    assert(o.scroll <= o.w && !o.out.length, `scrollWidth=${o.scroll} ${o.out.join(', ')}`);
    await page.screenshot({ path: `${SHOTS}/engine-${g}.png` });
    await page.selectOption('#engine-model', 'claude|opus', T);
    await put('opus', 'high');
    await page.locator('#engine-effort').waitFor({ state: 'visible', ...T });
  });
  await check(c, 'after a long reply the thread scrolls to its very end', async () => {
    await sendText('a long one');
    await agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
    const gap = await page.evaluate(() => {
      const box = document.getElementById('thread-scroll');
      box.scrollTop = box.scrollHeight;
      const last = [...document.querySelectorAll('#thread [data-author]')].at(-1);
      return box.getBoundingClientRect().bottom - last.getBoundingClientRect().bottom;
    });
    assert(gap > -2 && gap < 80, `reply ends ${Math.round(gap)}px above the bottom`);
  });
  await check(c, 'a message whose save Android lost comes back from the daemon with its answer', async () => {
    await page.evaluate(() => localStorage.setItem('hold', '1'));
    await sendText('sent just before the kill');
    await agent.last().locator('.m-status[data-state="thinking"], .step').first().waitFor(T);
    // The kill: the chat as it was saved before this message.
    await page.evaluate(() => {
      const chats = JSON.parse(localStorage.getItem('goggins.chats'));
      const id = localStorage.getItem('goggins.currentChat');
      localStorage.setItem('goggins.chats', JSON.stringify(chats.filter((x) => x.id !== id)));
      localStorage.removeItem('hold');
    });
    await page.reload();
    await go('chat');
    await openChats();
    await page.locator('#chats-list .chat-pick', { hasText: 'first chat question' }).click(T);
    await human.last().getByText('sent just before the kill').waitFor(T);
    await agent.last().locator('h3').getByText('Plan').waitFor(T);
  });

  // ── the tester's fourth review ──
  const t = 'review4 ' + g;
  await check(t, 'two changes to the same files read differently in Activity', async () => {
    await go('activity');
    const rows = await page.locator('#activity-log li > div').allInnerTexts();
    const changes = rows.filter((r) => r.startsWith('Changed'));
    assert(changes.length === 2 && new Set(changes).size === 2, `rows: ${changes.join(' | ')}`);
  });
  await check(t, 'every visible button and select is at least 44px tall at 360 dp', async () => {
    if (!vp.mobile) return;
    const small = [];
    for (const view of VIEWS) {
      await go(view);
      small.push(...await page.$$eval('#view-' + view + ' :is(button, select), .topbar button', (bs) => bs.filter((b) => b.checkVisibility())
        .map((b) => [b.id || b.textContent.trim().slice(0, 20), Math.round(b.getBoundingClientRect().height)]).filter(([, h]) => h < 44)));
    }
    assert(!small.length, small.map(([n, h]) => `${n}=${h}px`).join(', '));
  });
  await check(t, 'from Memory, Back steps through every screen opened', async () => {
    await go('today'); await go('chat'); await go('memory');
    await page.goBack();
    await page.locator('#view-chat').waitFor({ state: 'visible', ...T });
    await page.goBack();
    await page.locator('#view-today').waitFor({ state: 'visible', ...T });
  });
  await check(t, 'after a kill the app opens the chat it was in', async () => {
    await go('chat');
    await page.reload();
    await page.locator('#view-chat').waitFor({ state: 'visible', ...T });
  });
  await check(t, 'Jump to latest stays away from the last reply near the bottom', async () => {
    await go('chat');
    await page.evaluate(() => { const b = document.getElementById('thread-scroll'); b.scrollTop = b.scrollHeight - b.clientHeight - 60; b.dispatchEvent(new Event('scroll')); });
    await page.waitForTimeout(100);
    assert(await page.locator('#jump-latest').isHidden(), 'jump shown 60px from the bottom');
    await page.evaluate(() => { const b = document.getElementById('thread-scroll'); b.scrollTop = 0; b.dispatchEvent(new Event('scroll')); });
    await page.locator('#jump-latest').waitFor({ state: 'visible', ...T });
  });
  await check(t, 'the microphone says why it cannot record and what to do', async () => {
    await page.evaluate(() => {
      const orig = window.__TAURI__.core.invoke;
      window.__TAURI__.core.invoke = (cmd, a) => (cmd === 'voice_status' ? Promise.reject('no native voice') : orig(cmd, a));
      navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('Not supported', 'NotSupportedError'));
    });
    await page.click('#mic-btn', T);
    await page.locator('#voice-status', { hasText: 'cannot record sound' }).waitFor(T);
    assert(/type your message/.test(await page.locator('#voice-status').innerText()), 'no next step');
  });
  await check(t, 'a failed model list leaves a plain sentence, not the daemon text', async () => {
    await page.evaluate(() => { window.__noModels = true; });
    await go('today'); await go('chat');
    await page.locator('#engine-status', { hasText: 'could not list the models' }).waitFor(T);
    assert(!/agy models/.test(await page.locator('#view-chat').innerText()), 'raw daemon text shown');
    assert(await page.locator('#engine-model').isDisabled(), 'picker enabled without a model list');
    await page.evaluate(() => { window.__noModels = false; });
    await go('today'); await go('chat');
    await page.locator('#engine-status').waitFor({ state: 'hidden', ...T });
  });
  await check(t, 'a wrong key, then a good pairing, leaves no stale error behind', async () => {
    await page.evaluate(() => { localStorage.setItem('goggins.apiToken', 'bad'); window.__slowRefusal = 800; });
    await go('chat');
    await go('settings');
    if (!(await visible('#api-token'))) await page.click('#connection > summary', T);
    await page.fill('#api-token', 'tok');
    await page.click('#settings-form button[type="submit"]', T);
    await page.locator('#settings-saved').waitFor({ state: 'visible', ...T });
    await page.waitForTimeout(1000);
    assert(await page.locator('#setup-banner').isHidden(), `banner: ${await page.locator('#setup-text').innerText()}`);
    await go('chat');
    await page.locator('#engine-model').waitFor({ state: 'visible', ...T });
    assert(await page.locator('#engine-status').isHidden(), `status: ${await page.locator('#engine-status').innerText()}`);
    await page.evaluate(() => { window.__slowRefusal = 0; });
  });
  await check(t, 'unpaired, Today shows the Connect prompt and no empty cards', async () => {
    await page.evaluate(() => localStorage.removeItem('goggins.apiToken'));
    await page.evaluate(() => localStorage.setItem('goggins.view', 'today'));
    await page.evaluate(() => { window.__TAURI__.core.invoke = ((orig) => (cmd, a) => (cmd === 'local_daemon' ? Promise.reject('none') : orig(cmd, a)))(window.__TAURI__.core.invoke); });
    await go('today');
    await page.locator('#setup-banner').waitFor({ state: 'visible', ...T });
    assert(!(await page.locator('#view-today .card').first().isVisible()), 'cards shown unpaired');
    await page.screenshot({ path: `${SHOTS}/${g}-today-unpaired.png` });
    await page.evaluate(() => localStorage.setItem('goggins.apiToken', 'tok'));
    await go('chat');
  });

  await check(g, 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
  await ctx.close();
}
await finish(browser);
