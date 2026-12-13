// Plan 2.16: shared controls under a soft keyboard, selection drags, focus return and Escape (Combo.svelte, Dialog.svelte).
// A real Android soft keyboard shrinks the visual viewport and scrolls the focused field into view. Headless Chromium shows the
// same events as a height-only viewport change and a layout scroll; the Android check itself is manual (see the card evidence).
// Reads that the page needs are mocked by the shared fake controller; nothing is written.
const {suite, assert} = require('../lib.cjs');
const {assertListPlaced} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const list = t => t.page.locator('ul[role=listbox]');
const focusIs = (loc) => loc.evaluate(e => e === document.activeElement);
async function agentEditor(t) {
  await H.agentAuth(t, 'admin'); H.fakeAgents(t); H.fakeProviders(t, H.PV);
  await H.cc(t, 'Agents');
  const add = t.page.getByRole('button', {name: 'Add global agent'}); await add.click();
  const dlg = t.page.getByRole('dialog', {name: 'Add global agent'}); await dlg.waitFor();
  return {add, dlg};
}
// The list sits next to the field: under it, or above it when it flipped.
async function nextToField(t, box) {
  const g = await t.page.evaluate(() => { const l = document.querySelector('ul[role=listbox]').getBoundingClientRect(), f = document.activeElement.closest('.combo').querySelector('.combo-box').getBoundingClientRect(); return {lt: l.top, lb: l.bottom, ft: f.top, fb: f.bottom}; });
  assert.ok(Math.abs(g.lt - g.fb - 4) <= 1.5 || Math.abs(g.ft - g.lb - 4) <= 1.5, `${box}: the list is not next to its field: ${JSON.stringify(g)}`);
}

// The open list is inside the visible area (a list in a dialog is not a child of <body>, so assertListPlaced does not apply).
async function assertListInView(t) {
  const r = await t.page.evaluate(() => { const l = document.querySelector('ul[role=listbox]').getBoundingClientRect(); return {top: l.top, bottom: l.bottom, vh: visualViewport.height + visualViewport.offsetTop}; });
  assert.ok(r.top >= 0 && r.bottom <= r.vh + 1, `the list leaves the visible area: ${JSON.stringify(r)}`);
}

module.exports = suite('shared-controls', [
  {name: '2.16 combo: a soft keyboard (the viewport gets shorter) keeps the list open, inside the visible area; a width change still closes it', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card'); await c.click(); await list(t).waitFor();
    await t.page.setViewportSize({width: 360, height: 480}); await t.page.waitForTimeout(250);
    assert.equal(await list(t).count(), 1, 'the list closed when the keyboard opened');
    assert.equal(await c.getAttribute('aria-expanded'), 'true');
    await assertListPlaced(t.page, 'keyboard open'); await nextToField(t, 'keyboard open');
    await t.shot(`216-combo-keyboard-${t.vpName}.png`);
    await c.pressSequentially('Fix'); assert.ok(await list(t).locator('li[role=option]').count() >= 1, 'typing with the keyboard open shows no choice');
    await t.page.setViewportSize({width: 420, height: 480}); await t.page.waitForTimeout(250);
    assert.equal(await list(t).count(), 0, 'a width change (rotation, window resize) must still close the list');
    // The keyboard closes again (the viewport gets taller): a choice still works.
    await c.fill(''); await c.click(); await list(t).waitFor(); await t.page.setViewportSize({width: 420, height: 800}); await t.page.waitForTimeout(250);
    assert.equal(await list(t).count(), 1, 'the list closed when the keyboard closed');
    await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: '2.16 combo in a dialog: a layout scroll keeps the list next to its field; a wheel gesture closes it; Escape closes only the list, then the dialog, and focus returns', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (t.vp.width > 500) await t.page.setViewportSize({width: t.vp.width, height: 560}); // the editor fields scroll
    const {add, dlg} = await agentEditor(t);
    const c = dlg.getByRole('combobox', {name: 'Agent model'});
    // Put the field in the middle of the scroller, so that a small scroll keeps it in view.
    await t.page.evaluate(() => { const s = document.querySelector('.agent-editor-fields'), f = document.querySelector('[data-agent-model] .combo-box'); s.scrollTop += f.getBoundingClientRect().top - s.getBoundingClientRect().top - s.clientHeight / 2; });
    await t.page.waitForTimeout(200);
    await c.click(); await list(t).waitFor();
    // The browser scrolls the focused field into view when the keyboard opens: a scroll that the operator did not make.
    const moved = await t.page.evaluate(() => { const s = document.querySelector('.agent-editor-fields'), was = s.scrollTop; s.scrollTop = was >= 40 ? was - 40 : was + 40; return Math.abs(was - s.scrollTop); });
    assert.ok(moved > 0, 'precondition: the editor did not scroll');
    await t.page.waitForTimeout(200);
    assert.equal(await list(t).count(), 1, 'a layout scroll of the dialog closed the list');
    await nextToField(t, 'after the scroll');
    if (t.vp.width < 500) {
      await t.page.setViewportSize({width: t.vp.width, height: 460}); await t.page.waitForTimeout(250);
      assert.equal(await list(t).count(), 1, 'the list in the dialog closed when the keyboard opened');
      // Android Chrome then scrolls the focused field into view; headless Chromium does not, so do it here.
      await c.evaluate(e => e.scrollIntoView({block: 'nearest'})); await t.page.waitForTimeout(250);
      assert.equal(await list(t).count(), 1, 'the list in the dialog closed when the field was scrolled into view');
      assert.equal(await list(t).evaluate(l => getComputedStyle(l).visibility), 'visible');
      await nextToField(t, 'keyboard open'); await assertListInView(t);
    }
    await t.shot(`216-dialog-combo-${t.vpName}.png`);
    const head = await dlg.locator('.dialog-head').boundingBox();
    await t.page.mouse.move(head.x + 20, head.y + head.height / 2); await t.page.mouse.wheel(0, 120); await t.page.waitForTimeout(200);
    assert.equal(await list(t).count(), 0, 'a wheel gesture outside the list must close it');
    await c.click(); await list(t).waitFor(); await t.page.keyboard.press('Escape');
    assert.equal(await list(t).count(), 0); assert.ok(await dlg.isVisible(), 'Escape in the list also closed the dialog'); assert.ok(await focusIs(c), 'focus left the field');
    await t.page.keyboard.press('Escape'); await dlg.waitFor({state: 'detached'});
    assert.ok(await focusIs(add), 'focus did not return to Add global agent');
  }},
  {name: '2.16 dialog: a text selection dragged from a field onto the backdrop keeps the dialog; a press on the backdrop closes it', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakeChat(t, {}); await H.chatOpen(t);
    const plus = t.page.getByRole('button', {name: 'Attach or reference'});
    const open = async () => { await plus.click(); await t.page.getByRole('menuitem', {name: /^Reference a card/}).click(); const d = t.page.getByRole('dialog', {name: 'Reference a card'}); await d.waitFor(); return d; };
    const d = await open(); const q = d.getByRole('textbox', {name: 'Search cards'}); await q.fill('lease expiry selection text');
    const r = await q.boundingBox();
    await t.page.mouse.move(r.x + r.width - 6, r.y + r.height / 2); await t.page.mouse.down();
    await t.page.mouse.move(r.x + 4, r.y + r.height / 2, {steps: 4}); await t.page.mouse.move(3, t.vp.height - 3, {steps: 6}); await t.page.mouse.up();
    await t.page.waitForTimeout(200);
    assert.ok(await d.isVisible(), 'dragging a selection out of the field discarded the dialog');
    assert.equal(await q.inputValue(), 'lease expiry selection text');
    await t.shot(`216-dialog-drag-${t.vpName}.png`);
    // A press that starts and ends on the backdrop still closes it.
    await t.page.mouse.click(3, t.vp.height - 3); await d.waitFor({state: 'detached'});
  }},
  {name: '2.16 dialog: an opener that is gone when the dialog closes (a menu item) gives focus to its nearest control, not to the page', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakeChat(t, {}); await H.chatOpen(t);
    const plus = t.page.getByRole('button', {name: 'Attach or reference'});
    await plus.focus(); await t.page.keyboard.press('Enter'); await t.page.getByRole('menu', {name: 'Attach or reference'}).waitFor();
    await t.page.getByRole('menuitem', {name: /^Reference a card/}).focus(); await t.page.keyboard.press('Enter');
    const d = t.page.getByRole('dialog', {name: 'Reference a card'}); await d.waitFor();
    await t.page.keyboard.press('Escape'); await d.waitFor({state: 'detached'});
    assert.ok(await focusIs(plus), `focus went to ${await t.page.evaluate(() => document.activeElement?.outerHTML.slice(0, 80))}, not to the + button`);
  }},
  {name: '2.16 dialog: Escape while focus is on the page body closes only the dialog, not the card inspector under it', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    await t.open(); await t.openDrawer();
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    const btn = t.page.locator('[data-inbox-btn]'); await btn.click();
    const d = t.page.getByRole('dialog', {name: 'Inbox'}); await d.waitFor();
    await t.page.evaluate(() => document.activeElement?.blur()); // for example after the focused control was removed: focus is on the page body
    assert.equal(await t.page.evaluate(() => document.activeElement === document.body), true, 'precondition: focus is on the body');
    await t.page.keyboard.press('Escape'); await d.waitFor({state: 'detached'});
    assert.ok(await drawer.isVisible(), 'Escape closed the card inspector under the dialog too');
    assert.ok(await focusIs(btn), 'focus did not return to the Inbox button');
  }}
]);
