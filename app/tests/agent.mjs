// Headless check of what makes the chat an agent's: its steps, queue, files, approvals, palette and schedules: `node app/tests/agent.mjs`.
import { chromium, SHOTS, VIEWPORTS, openApp, check, assert, T, finish } from './mock.mjs';

const browser = await chromium.launch();
await Promise.all(VIEWPORTS.map(async (vp) => {
  const g = vp.label;
  const { ctx, page, errors, go, openChats } = await openApp(browser, vp);
  const input = page.locator('#prompt-input');
  const agent = page.locator('#thread [data-author="agent"]');
  const human = page.locator('#thread [data-author="human"]');
  const queue = page.locator('#queue .queue-row');
  const press = async (text) => { await input.fill(text); await input.press('Enter'); };
  const answered = () => agent.last().locator('.m-byline').getByText('claude opus').waitFor(T);
  const send = async (text) => { await press(text); await answered(); };
  const hold = (on) => page.evaluate((v) => { if (v) { localStorage.setItem('hold', '1'); window.__polls = 0; } else localStorage.removeItem('hold'); }, on);
  const lastAsk = () => page.evaluate(() => window.__lastAsk);
  const shot = (name) => page.screenshot({ path: `${SHOTS}/${g}-${name}.png` });

  await go('chat');
  await check(g, 'steps: one line sums them up and unfolds the command, its output and the edit', async () => {
    await send('do it');
    const work = agent.last().locator('.work');
    await work.locator('.work-label').getByText('Ran 1 command, changed 1 file in 1 min').waitFor(T);
    assert(!(await work.locator('.step').count()), 'steps shown before asking');
    await work.locator('.work-head').click(T);
    await work.locator('.step summary', { hasText: 'Running ls' }).click(T);
    await work.locator('.step-in', { hasText: 'ls -la' }).waitFor(T);
    await work.locator('.step-out', { hasText: 'core.md' }).waitFor(T);
    await work.locator('.step summary', { hasText: 'Writing core.md' }).click(T);
    assert((await work.locator('.step-diff .is-removed').innerText()) === '- Wake at 6', 'no removed line');
    assert((await work.locator('.step-diff .is-added').innerText()) === '+ Wake at 5', 'no added line');
    await shot('steps');
  });
  await check(g, 'a second message goes on from the job before it', async () => {
    const before = await page.evaluate(() => JSON.parse(localStorage.getItem('goggins.chats'))[0].messages.at(-1).id);
    await send('and then');
    assert((await lastAsk()).after === before, `after ${(await lastAsk()).after}, wanted ${before}`);
  });
  await check(g, 'Ask again starts from the words, not from the session that holds the old answer', async () => {
    await agent.last().locator('[data-action="again"]').click(T);
    await answered();
    assert((await lastAsk()).after === null, `after ${(await lastAsk()).after}`);
  });
  await check(g, 'queue: messages sent while it works wait above the composer, each editable or removable', async () => {
    await hold(true);
    await press('long job');
    await agent.last().locator('.step').first().waitFor(T);
    await press('then this');
    await press('drop me');
    await press('fix me');
    await queue.nth(2).waitFor(T);
    assert(!(await human.filter({ hasText: 'then this' }).count()), 'a waiting message is already in the thread');
    await shot('queue');
    await queue.filter({ hasText: 'drop me' }).getByTitle('Remove').click(T);
    await queue.filter({ hasText: 'fix me' }).getByTitle('Edit').click(T);
    assert((await input.inputValue()) === 'fix me', `composer holds ${await input.inputValue()}`);
    assert((await queue.count()) === 1, `${await queue.count()} still wait`);
    await page.locator('#queue-btn').click(T);
    await queue.nth(1).waitFor(T);
  });
  await check(g, 'queue: Send now stops the job being done and starts the message', async () => {
    await queue.first().getByTitle('Send now').click(T);
    await human.last().getByText('then this').waitFor(T);
    assert((await queue.count()) === 1, `${await queue.count()} wait`);
  });
  await check(g, 'queue: Stop ends everything and gives the waiting words back', async () => {
    await page.click('#send-btn', T);
    await agent.last().getByText('Stopped.').waitFor(T);
    assert(await page.locator('#queue').isHidden(), 'the queue is still there');
    assert((await input.inputValue()) === 'fix me', `composer holds ${await input.inputValue()}`);
    await hold(false);
    await input.fill('');
  });
  await check(g, 'queue: once a reply ends the next message starts by itself', async () => {
    await hold(true);
    await press('one');
    await agent.last().locator('.step').first().waitFor(T);
    await press('two');
    await queue.first().waitFor(T);
    await hold(false);
    await human.last().getByText('two').waitFor(T);
    await answered();
    assert(await page.locator('#queue').isHidden(), 'the queue is still there');
  });
  await check(g, 'files: a picked and a pasted file go with the message, a removed one does not', async () => {
    const file = (name) => ({ name, mimeType: 'text/plain', buffer: Buffer.from('hello') });
    await page.setInputFiles('#attach-input', [file('plan.txt'), file('wrong.txt')]);
    await page.locator('#attached .chip').nth(1).waitFor(T);
    await page.getByLabel('Remove wrong.txt').click(T);
    await page.evaluate(() => {
      const data = new DataTransfer();
      data.items.add(new File(['x'], 'shot.png', { type: 'image/png' }));
      document.getElementById('prompt-input').dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }));
    });
    await page.locator('#attached .chip', { hasText: 'shot.png' }).waitFor(T);
    await page.waitForFunction(() => !document.getElementById('attached').textContent.includes('Sending'), null, T);
    await shot('files');
    await send('read these');
    assert((await lastAsk()).attachments.join() === '/data/attachments/1/plan.txt,/data/attachments/1/shot.png', JSON.stringify((await lastAsk()).attachments));
    assert((await human.last().locator('.chip').count()) === 2, 'the message does not show its files');
    assert(await page.locator('#attached').isHidden(), 'the files stayed in the composer');
  });
  await check(g, 'files: one over 11 MB is refused by name', async () => {
    await page.setInputFiles('#attach-input', { name: 'film.mp4', mimeType: 'video/mp4', buffer: Buffer.alloc(11 * 1024 * 1024 + 1) });
    await page.locator('#attach-status').getByText('film.mp4 is over 11 MB').waitFor(T);
    await send('without it');
    assert(await page.locator('#attach-status').isHidden(), 'the refusal stayed after the next message');
  });
  await check(g, 'an approval shows under the reply that asked for it and is decided there', async () => {
    await page.evaluate(() => {
      window.__approvals = [{ id: 'app-9', task_id: null, kind: 'skill', sensitivity: 'message', title: 'Send the note', detail: 'To charlie.', payload: '{}', status: 'pending', result: null, created: 0 }];
    });
    await hold(true);
    await press('send it');
    await agent.last().locator('.step').first().waitFor(T);
    await page.evaluate(() => { window.__approvals[0].task_id = JSON.parse(localStorage.getItem('goggins.chats'))[0].messages.at(-1).id; });
    await hold(false);
    const asked = agent.last().locator('.msg-approvals');
    await asked.getByText('Send the note').waitFor(T);
    await shot('approval');
    await asked.getByRole('button', { name: /^(Approve|Allow|Send)/ }).first().click(T);
    await asked.getByText('Send the note').waitFor({ state: 'detached', ...T });
    assert((await page.evaluate(() => window.__approvals[0].status)) === 'executed', 'not approved');
  });
  await check(g, 'an answer landing in another chat marks it unread until it is opened', async () => {
    await hold(true);
    await press('slow one');
    await agent.last().locator('.step').first().waitFor(T);
    await page.click('#chat-new', T);
    await openChats();
    const row = page.locator('#chats-list .chat-pick').filter({ hasText: 'do it' });
    assert((await row.getAttribute('data-state')) === 'working', `state ${await row.getAttribute('data-state')}`);
    await hold(false);
    await page.locator('#chats-list .chat-pick[data-state="unread"]').waitFor(T);
    await row.click(T);
    await openChats();
    assert(!(await row.getAttribute('data-state')), 'still unread once open');
    await page.keyboard.press('Escape');
  });
  await check(g, 'a failed ask synced while it was pending does not come back beside itself', async () => {
    await page.evaluate(() => { window.__fail = 1; });
    await press('will fail');
    await page.locator('#thread [data-author="agent"][data-state="error"]').last().waitFor(T);
    const count = await agent.count();
    await page.evaluate(async () => {
      const chat = JSON.parse(localStorage.getItem('goggins.chats'))[0];
      const failed = chat.messages.at(-1);
      const was = { ...failed, ended: false, status: 'pending', text: '' };
      (await import('./sync.js')).mergeRemoteChats([{ ...chat, updated: Date.now() + 1000, messages: [...chat.messages.slice(0, -1), was] }]);
    });
    assert((await agent.count()) === count, `${await agent.count()} replies, ${count} before`);
  });
  await check(g, 'the news of a deletion landing after its undo does not delete the chat again', async () => {
    const kept = await page.evaluate(async () => {
      const s = await import('./store.js');
      const { mergeRemoteChats } = await import('./sync.js');
      const c = s.chats[0];
      const at = s.drop(c);
      const news = { id: c.id, deleted: true, edited: s.deleted.at(-1).at, updated: c.updated, messages: [] };
      s.restore(c, at);
      mergeRemoteChats([news]);
      return s.chats.includes(c);
    });
    assert(kept, 'the undone chat is gone');
  });
  await check(g, 'links open outside the app, only web ones, and lists nest', async () => {
    const seen = await page.evaluate(async () => {
      const { renderText } = await import('./core.js');
      const box = document.createElement('div');
      renderText(box, 'See https://example.org/a and [docs](https://example.org/b), [bad](javascript:alert(1)).\n\n- one\n  - inner\n- two');
      return { links: [...box.querySelectorAll('a')].map((a) => a.getAttribute('href')), nested: box.querySelectorAll('li ul li').length, top: box.querySelectorAll(':scope > ul > li').length };
    });
    assert(seen.links.join() === 'https://example.org/a,https://example.org/b', seen.links.join());
    assert(seen.nested === 1 && seen.top === 2, JSON.stringify(seen));
  });

  await check(g, 'a long chat title leaves room for its menu', async () => {
    await page.click('#chat-new', T);
    await send('Plan my whole week and move the gym to Tuesday');
    await openChats();
    const out = await page.locator('#chats-list').evaluate((list) => [...list.querySelectorAll('button')].filter((b) => b.getBoundingClientRect().right > list.getBoundingClientRect().right + 1).length);
    assert(!out, `${out} buttons past the edge of the list`);
    await shot('long-title');
    await page.keyboard.press('Escape');
  });

  await check(g, 'palette: finds a chat, a screen and a place in memory', async () => {
    if (vp.mobile) { await page.click('#menu-btn', T); await page.click('#palette-btn', T); } else await page.keyboard.press('Control+k');
    const options = page.locator('#palette-list [role="option"]');
    await options.first().waitFor(T);
    await page.fill('#palette-input', 'wake');
    await options.filter({ hasText: 'Mornings' }).waitFor(T);
    await shot('palette');
    await page.fill('#palette-input', 'sched');
    await options.filter({ hasText: 'Schedules' }).waitFor(T);
    await page.keyboard.press('Enter');
    await page.locator('#view-schedules').waitFor({ state: 'visible', ...T });
    assert(!(await page.locator('#palette').isVisible()), 'the palette stayed open');
  });
  await check(g, 'schedules: one is added, paused, run and removed', async () => {
    const rows = page.locator('#schedules-list .schedule');
    await rows.first().getByText('Every Monday at 07:00').waitFor(T);
    await page.locator('#schedule-new > summary').click(T);
    await page.fill('#schedule-prompt', 'Check the bank');
    await page.selectOption('#schedule-days', 'Mon..Fri', T);
    await page.fill('#schedule-time', '18:30');
    await shot('schedule-form');
    await page.click('#schedule-save', T);
    const added = rows.filter({ hasText: 'Check the bank' });
    await added.getByText('Monday to Friday at 18:30').waitFor(T);
    await added.locator('.sw').click(T);
    await added.getByText('Paused').waitFor(T);
    await added.getByRole('button', { name: 'Run now' }).click(T);
    await added.getByRole('button', { name: 'Running' }).waitFor(T);
    await shot('schedules');
    await added.getByRole('button', { name: 'Remove' }).click(T);
    await added.getByRole('button', { name: 'Confirm remove' }).click(T);
    await added.waitFor({ state: 'detached', ...T });
  });
  await check(g, 'memory: a search shows the places that match, and clearing it the files', async () => {
    await go('memory');
    await page.fill('#memory-search', 'wake');
    await page.locator('#memory-found').getByText('Mornings').waitFor(T);
    await shot('memory-search');
    await page.fill('#memory-search', 'zzz');
    await page.locator('#memory-found').getByText(/Nothing|No /).waitFor(T);
    await page.fill('#memory-search', '');
    await page.locator('#memory-list').waitFor({ state: 'visible', ...T });
  });
  await check(g, 'nothing runs past the right edge on the new screens', async () => {
    for (const view of ['chat', 'schedules', 'memory']) {
      await go(view);
      const wide = await page.evaluate(() => [...document.querySelectorAll('body *')]
        .filter((e) => e.checkVisibility({ visibilityProperty: true }) && !e.parentElement.closest('pre, .table-scroll') && e.getBoundingClientRect().right > innerWidth + 1).map((e) => e.id || e.className || e.tagName));
      assert(!wide.length, `${view}: ${wide.slice(0, 5)}`);
    }
  });
  await check(g, 'no console or page errors', () => assert(!errors.length, errors.slice(0, 5).join(' | ')));
  await ctx.close();
}));
await finish(browser);
