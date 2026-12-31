// Headless check of what the chat and Settings took from learn-app, on the phone and on desktop: `node app/tests/chat.mjs`.
import { chromium, SHOTS, VIEWPORTS, openApp, check, assert, T, finish } from './mock.mjs';

const browser = await chromium.launch();
await Promise.all(VIEWPORTS.map(async (vp) => {
  const g = vp.label;
  const { ctx, page, errors, go, openChats } = await openApp(browser, vp);
  const input = page.locator('#prompt-input');
  const agent = page.locator('#thread [data-author="agent"]');
  const human = page.locator('#thread [data-author="human"]');
  const answered = () => agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
  const send = async (text) => { await input.fill(text); await input.press('Enter'); await answered(); };
  const row = (text) => page.locator('#chats-list .chat-row', { hasText: text });
  const act = async (text, action) => { await row(text).locator('[data-action="more"]').click(T); await row(text).locator(`[data-action="${action}"]`).click(T); };
  const fits = async () => {
    const wide = await page.evaluate(() => [...document.querySelectorAll('body *')]
      .filter((e) => e.checkVisibility({ visibilityProperty: true }) && !e.parentElement.closest('pre, .table-scroll') && e.getBoundingClientRect().right > innerWidth + 1)
      .map((e) => e.id || e.className || e.tagName));
    assert(!wide.length, `past the right edge: ${wide.slice(0, 5)}`);
  };

  await check(g, 'today: a window with no reset time shows none', async () => {
    await page.locator('#quota dt', { hasText: 'weekly' }).waitFor(T);
    const text = await page.locator('#quota').innerText();
    assert(!/Invalid/.test(text) && /weekly left$/m.test(text) && /5 hours left · resets/.test(text), text);
  });

  await check(g, 'today: no quota card without agy', async () => {
    await page.evaluate(() => { window.__noAgy = true; });
    await go('chat');
    await go('today');
    await page.locator('#quota').waitFor({ state: 'hidden', ...T });
    assert(!await page.getByRole('heading', { name: 'Subscription' }).isVisible(), 'the empty card shows');
  });

  await go('chat');
  await check(g, 'a table renders as one and scrolls inside its message', async () => {
    await send('Réveil à 6 h');
    assert((await agent.last().locator('th').allInnerTexts()).join() === 'Day,Run', 'no header cells');
    assert(await agent.last().locator('td strong').getByText('6').count(), 'no inline Markdown in a cell');
    await fits();
  });
  await check(g, 'Ask again keeps the earlier answer, one step away', async () => {
    await page.evaluate(() => { window.__fail = 1; });
    await agent.last().locator('[data-action="again"]').click(T);
    await agent.last().getByText('agy quota').waitFor(T);
    await agent.last().locator('[data-action="earlier"]').click(T);
    await agent.last().locator('h3', { hasText: 'Plan' }).waitFor(T);
    await agent.last().getByText('1 of 2').waitFor(T);
    await agent.last().locator('[data-action="later"]').click(T);
    await agent.last().getByText('agy quota').waitFor(T);
    await agent.last().locator('[data-action="retry"]').click(T);
    await answered();
    assert((await human.count()) === 1 && (await agent.count()) === 1, 'asking again added messages');
  });
  await check(g, 'only the last turn offers Edit and Ask again', async () => {
    await send('second');
    for (const action of ['edit', 'again']) {
      const n = await page.locator(`#thread [data-action="${action}"]`).count();
      assert(n === 1, `${n} ${action} buttons`);
    }
  });
  await check(g, 'editing the last message replaces it and its reply, and a relaunch does not bring them back', async () => {
    await human.last().locator('[data-action="edit"]').click(T);
    await page.locator('#edit-bar').waitFor({ state: 'visible', ...T });
    await page.screenshot({ path: `${SHOTS}/${g}-editing.png` });
    await send('second, corrected');
    const texts = async () => (await human.locator('.m-prose').allInnerTexts()).join('|');
    assert((await texts()) === 'Réveil à 6 h|second, corrected', await texts());
    assert(await page.locator('#edit-bar').isHidden(), 'still editing');
    const { history } = await page.evaluate(() => window.__lastAsk);
    assert(history.length === 2, `sent ${history.length} earlier turns`);
    await page.reload();
    await answered();
    await page.waitForTimeout(300);
    assert((await texts()) === 'Réveil à 6 h|second, corrected', `after a relaunch: ${await texts()}`);
  });
  await check(g, 'cancelling an edit gives back the draft it interrupted', async () => {
    await input.fill('my draft');
    await human.last().locator('[data-action="edit"]').click(T);
    await input.press('Escape');
    assert((await input.inputValue()) === 'my draft', await input.inputValue());
    assert(await page.locator('#edit-bar').isHidden(), 'still editing');
  });
  await check(g, 'a draft stays with its chat and survives a relaunch', async () => {
    await page.click('#chat-new', T);
    assert((await input.inputValue()) === '', 'the draft followed into the new chat');
    await openChats();
    await row('Réveil').locator('.chat-pick').click(T);
    await page.reload();
    await page.waitForFunction(() => document.getElementById('prompt-input').value === 'my draft', null, T);
    await input.fill('');
  });
  await check(g, 'chats are found by title or message, accents aside', async () => {
    await page.click('#chat-new', T);
    await send('buy shoes');
    await openChats();
    await page.fill('#chats-search', 'reveil');
    assert((await page.locator('#chats-list .chat-row').count()) === 1, 'title not matched alone');
    await page.fill('#chats-search', 'corrected');
    await row('Réveil').locator('.chat-snippet', { hasText: 'second, corrected' }).waitFor(T);
    await page.fill('#chats-search', 'zzz');
    await page.locator('#chats-list').getByText('No chats match.').waitFor(T);
    await page.locator('#chats-search').press('Escape');
    assert(await page.locator('#chats-panel').isVisible(), 'Escape in the search closed the list');
    assert((await page.locator('#chats-list .chat-row').count()) === 2, 'Escape did not clear the search');
  });
  await check(g, 'a chat can be pinned and renamed', async () => {
    await act('Réveil', 'pin');
    const labels = await page.locator('#chats-list .chats-group').allInnerTexts();
    assert(labels.join() === 'Pinned,Today', labels.join());
    await act('buy shoes', 'rename');
    await page.locator('#chats-list input').fill('Shoes');
    await page.locator('#chats-list input').press('Enter');
    await row('Shoes').waitFor(T);
    assert((await page.locator('#chat-title').innerText()) === 'Shoes', 'the open chat kept its old title');
    await act('Shoes', 'rename');
    await page.locator('#chats-list input').fill('nope');
    await page.locator('#chats-list input').press('Escape');
    await row('Shoes').waitFor(T);
    await row('Shoes').locator('[data-action="more"]').click(T);
    await fits();
    await page.screenshot({ path: `${SHOTS}/${g}-chats.png` });
    await page.reload();
    await openChats();
    assert((await page.locator('#chats-list .chats-group').first().innerText()) === 'Pinned', 'pin lost');
    await page.keyboard.press('Escape');
  });

  await check(g, 'settings: theme and reading size apply at once and after a relaunch', async () => {
    const look = () => page.evaluate(() => ({
      scheme: getComputedStyle(document.documentElement).colorScheme,
      size: parseFloat(getComputedStyle(document.querySelector('#thread .m-prose')).fontSize),
      line: parseFloat(getComputedStyle(document.querySelector('#thread .m-prose')).lineHeight),
    }));
    const { size } = await look();
    await go('settings');
    await page.selectOption('#theme', 'light', T);
    await page.selectOption('#text-size', '1.3', T);
    await page.selectOption('#leading', '1.8', T);
    const wanted = (l) => l.scheme === 'light' && Math.abs(l.size - size * 1.3) < 0.1 && Math.abs(l.line - l.size * 1.8) < 0.5;
    assert(wanted(await look()), JSON.stringify(await look()));
    await fits();
    await page.screenshot({ path: `${SHOTS}/${g}-settings.png`, fullPage: true });
    await page.reload();
    await page.locator('#thread .m-prose').first().waitFor({ state: 'attached', ...T });
    assert(wanted(await look()), `after a relaunch ${JSON.stringify(await look())}`);
    await go('chat');
    await page.evaluate(() => { document.getElementById('thread-scroll').scrollTop = 0; });
    await page.screenshot({ path: `${SHOTS}/${g}-light-chat.png` });
  });
  await check(g, 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
  await check(g, 'chat: on a phone held sideways, Mic and Send stay on screen, with the keyboard open too', async () => {
    for (const height of [387, 165]) {
      await page.setViewportSize({ width: 875, height });
      const bottom = await page.locator('.composer-actions').evaluate((e) => e.getBoundingClientRect().bottom);
      const top = await page.locator('#prompt-input').evaluate((e) => e.getBoundingClientRect().top);
      assert(top >= 0 && bottom <= height, `composer spans ${top} to ${bottom} of ${height}`);
      const last = page.locator('.nav [data-view="settings"]');
      await last.scrollIntoViewIfNeeded(T);
      assert((await last.boundingBox()).y + 1 < height, 'Settings cannot be reached');
    }
    // With the banner up it cannot all fit: a swipe reaches the rest.
    await page.setViewportSize({ width: 875, height: 387 });
    await page.evaluate(() => {
      document.querySelector('.banner').hidden = false;
      document.getElementById('setup-text').textContent = 'Cannot reach Goggins. '.repeat(8);
    });
    const below = () => page.evaluate(() => document.querySelector('.composer-actions').getBoundingClientRect().bottom - innerHeight);
    assert(await below() > 1, 'the banner no longer pushes the composer: this check tests nothing');
    await page.mouse.move(600, 60);
    await page.mouse.wheel(0, 600);
    await page.waitForTimeout(300);
    assert(await below() < 1, `Send stays ${await below()} px below the screen`);
    await page.evaluate(() => { document.querySelector('.banner').hidden = true; });
    await page.setViewportSize(vp.opts.viewport);
  });
  await ctx.close();
}));
await finish(browser);
