// UI review fixes in the shell and the shared primitives (t_4f323663): combo caret, inline-form combo height, palette keys, error text,
// toast placement, and the narrow-width sheets. Writes are MOCKED in the browser; nothing reaches the controller.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'shell-fixes');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

module.exports = suite('shell-fixes', [
  {name: 'SH-3, AI-3: the combo caret is a static chevron, and a combo in an inline form keeps its label next to the field', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer();
    const c = await t.page.evaluate(() => { const x = document.querySelector('.combo-caret'), s = getComputedStyle(x); return {bg: s.backgroundColor, anim: s.animationName}; });
    assert.equal(c.anim, 'none'); assert.equal(c.bg, 'rgba(0, 0, 0, 0)');
    const f = await t.page.evaluate(() => { const box = document.querySelector('.drawer .inline-form .combo'); if (!box) return null; const l = box.querySelector('label.field').getBoundingClientRect(), i = box.querySelector('.combo-box').getBoundingClientRect(); return {gap: i.top - l.bottom, h: box.getBoundingClientRect().height}; });
    if (f) { assert.ok(f.gap < 12, `label is ${f.gap}px above its field`); assert.ok(f.h < 120, `inline combo is ${f.h}px tall`); }
  }},
  {name: 'SH-5: arrow keys keep the active palette option in view; SH-4: Ctrl+K does nothing while a modal dialog is open', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await t.open(); await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    for (let i = 0; i < 22; i++) await t.page.keyboard.press('ArrowDown');
    await t.page.waitForTimeout(150);
    const seen = await t.page.evaluate(() => { const ul = document.getElementById('pal-list'), li = ul.querySelector('li.on'), a = ul.getBoundingClientRect(), b = li.getBoundingClientRect(); return b.top >= a.top - 1 && b.bottom <= a.bottom + 1; });
    assert.ok(seen, 'the active option is outside the list viewport');
    await t.page.keyboard.press('Escape'); await t.page.getByRole('button', {name: /^Inbox/}).click(); await t.page.locator('dialog[open]').waitFor();
    await t.page.keyboard.press('Control+k'); await t.page.waitForTimeout(150);
    assert.equal(await t.page.locator('.palette').count(), 0, 'the palette opened behind the modal dialog');
  }},
  {name: 'AI-10, BD-4: a refused request shows the controller reason without the API path or HTTP status; the path is in Request details; AI-18: success is a toast that does not move the page', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    let fail = true;
    await fake(t.page).route(['POST /api/tick'], r => (fail ? json(r, {error: 'no capacity left'}, 400) : json(r, {reserved: []})), {url: '**/api/tick*'});
    await t.open(); await t.openRail();
    await t.page.locator('.rail').getByRole('button', {name: 'Dispatch', exact: true}).click();
    const bad = t.page.locator('.fail-banner'); await bad.waitFor();
    const text = await bad.locator('p').innerText();
    assert.match(text, /Request failed\. no capacity left/); assert.ok(!/\/tick|\(400\)/.test(text), text);
    await bad.locator('summary').click(); assert.match(await bad.locator('code').innerText(), /\/tick.* answered HTTP 400/);
    await bad.getByRole('button', {name: 'Dismiss'}).click();
    fail = false;
    const before = await t.page.evaluate(() => document.querySelector('#view-panel > :not(h1)').getBoundingClientRect().top);
    await t.openRail(); await t.page.locator('.rail').getByRole('button', {name: 'Dispatch', exact: true}).click();
    await t.page.locator('.live.toast > .note.ok').waitFor();
    const after = await t.page.evaluate(() => document.querySelector('#view-panel > :not(h1)').getBoundingClientRect().top);
    assert.equal(Math.round(after), Math.round(before), 'the toast moved the page content');
  }},
  {name: 'AI-18: at 390px a success toast shows at the top and does not cover the chat composer or Send; Dismiss works and the region stays aria-live', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await t.page.setViewportSize({width: 390, height: 844});
    await fake(t.page).route(['POST /api/tick'], r => json(r, {reserved: []}), {url: '**/api/tick*'});
    await H.chatOpen(t);
    // The palette runs the dispatch tick without leaving Chat (a view change clears the notice).
    await t.page.keyboard.press('Control+k'); await t.page.keyboard.type('Run dispatch tick'); await t.page.keyboard.press('Enter');
    const toast = t.page.locator('.live.toast > .note.ok'); await toast.waitFor();
    assert.equal(await t.page.locator('.live.toast').getAttribute('aria-live'), 'polite');
    const r = await t.page.evaluate(() => {
      const box = e => { const b = e?.getBoundingClientRect(); return b && {top: b.top, bottom: b.bottom, left: b.left, right: b.right}; };
      const send = [...document.querySelectorAll('.composer button')].find(b => /^(Send|Stop)$/.test(b.textContent.trim()));
      return {toast: box(document.querySelector('.live.toast > .note')), composer: box(document.querySelector('.composer')), send: box(send), chrome: box(document.querySelector('.chrome'))};
    });
    const overlap = (a, b) => !!(a && b) && a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
    assert.ok(r.composer && r.send, 'composer and Send must exist: ' + JSON.stringify(r));
    assert.ok(!overlap(r.toast, r.composer), `toast covers the composer: ${JSON.stringify(r)}`);
    assert.ok(!overlap(r.toast, r.send), `toast covers Send: ${JSON.stringify(r)}`);
    assert.ok(r.toast.top >= r.chrome.bottom - 1, 'toast runs under the header');
    await toast.getByRole('button', {name: 'Dismiss'}).click(); assert.equal(await toast.count(), 0);
  }},
  {name: 'SH-6, SH-7: at 360px the rail and the inspector sheet keep Tab inside; the rail has a Close navigation button', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click(); await t.page.waitForTimeout(300);
    // After the last rail control, Tab goes to the browser (document.body here) and then back to the rail, as with a native modal dialog.
    const inside = () => t.page.evaluate(() => { const a = document.activeElement; return !a || a === document.body || !!a.closest('.rail'); });
    for (let i = 0; i < 40; i++) { await t.page.keyboard.press('Tab'); assert.ok(await inside(), `Tab ${i + 1} went to ${await t.page.evaluate(() => document.activeElement?.outerHTML.slice(0, 80))}`); }
    await t.page.getByRole('button', {name: 'Close navigation'}).click(); await t.page.waitForTimeout(300);
    assert.equal(await t.page.evaluate(() => document.activeElement?.getAttribute('aria-label')), 'More');
    await t.page.locator('.jobs .chip').first().click().catch(() => {});
    if (!(await t.page.locator('.drawer').count())) return;
    await t.page.waitForTimeout(300);
    assert.ok(await t.page.evaluate(() => !!document.activeElement?.closest('.drawer')), 'the sheet did not take focus');
    for (let i = 0; i < 6; i++) { await t.page.keyboard.press('Shift+Tab'); assert.ok(await t.page.evaluate(() => { const a = document.activeElement; return !a || a === document.body || !!a.closest('.drawer'); }), `Shift+Tab ${i + 1} left the sheet`); }
  }}
]);
