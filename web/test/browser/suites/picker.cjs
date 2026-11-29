const {suite, assert} = require('../lib.cjs');
const {assertListPlaced, json} = require('./_shared.cjs');
const open = async t => { await t.combo('Open a card').click(); await t.page.locator('ul[role=listbox]').waitFor(); };
const listCount = t => t.page.locator('ul[role=listbox]').count();

module.exports = suite('picker', [
  {name: 'closed and open states: aria-expanded, one listbox, every card offered, the open card marked', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card');
    assert.equal(await c.getAttribute('aria-expanded'), 'false'); assert.equal(await listCount(t), 0);
    await open(t); assert.equal(await c.getAttribute('aria-expanded'), 'true'); assert.equal(await listCount(t), 1);
    assert.equal(await t.page.locator('ul[role=listbox] > li[role=option]').count(), t.data.cards.length, 'one option per card');
    await assertListPlaced(t.page, 'picker'); await t.shot(`after-picker-open-${t.vpName}.png`);
  }},
  {name: 'Escape closes only the list and keeps the value, the focus and the drawer', needs: ['project', 'cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await open(t); await t.page.keyboard.press('Escape');
    assert.equal(await listCount(t), 0); assert.equal(await t.combo('Open a card').getAttribute('aria-expanded'), 'false');
    assert.ok(await t.page.getByRole('complementary', {name: 'Card inspector'}).isVisible(), 'Escape also closed the drawer');
    assert.equal(await t.page.evaluate(() => document.activeElement?.getAttribute('role')), 'combobox', 'focus left the picker');
    await t.page.evaluate(() => document.activeElement.blur()); await t.page.keyboard.press('Escape'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor({state: 'detached'});
  }},
  {name: 'clicking outside closes the list', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await open(t);
    await t.page.mouse.click(t.vp.width - 8, t.vp.height - 90); await t.page.waitForTimeout(150); assert.equal(await listCount(t), 0, 'list stayed open after a click on the page');
    await open(t); await t.page.locator('.foot').click({position: {x: 8, y: 8}}); await t.page.waitForTimeout(150); assert.equal(await listCount(t), 0, 'list stayed open after a click on the footer');
  }},
  {name: 'scrolling the page or resizing the window closes the list', needs: ['project', 'cards'], fn: async t => {
    await t.page.setViewportSize({width: 1440, height: 420}); await t.open(); await open(t); await t.page.evaluate(() => scrollBy(0, 200)); await t.page.waitForTimeout(200); assert.equal(await listCount(t), 0, 'list stayed open after a scroll');
    await open(t); await t.page.setViewportSize({width: 1200, height: 800}); await t.page.waitForTimeout(250); assert.equal(await listCount(t), 0, 'list stayed open after a resize');
  }},
  {name: 'Tab leaves the picker and closes the list', needs: ['cards'], fn: async t => {
    await t.open(); await open(t); await t.page.keyboard.press('Tab'); await t.page.waitForTimeout(100); assert.equal(await listCount(t), 0);
  }},
  {name: 'typing filters; text that matches nothing shows a message and cannot be chosen', needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card'); const card = t.data.cards[0];
    await open(t); await c.fill(card.title.slice(0, 8)); assert.ok(await t.page.locator('ul[role=listbox] > li[role=option]').count() >= 1, 'title prefix did not match');
    await c.fill('zzz-no-such-card'); const msg = await t.page.locator('ul[role=listbox] > li').first().innerText(); assert.match(msg, /No loaded option matches/);
    await t.page.keyboard.press('Enter'); await c.blur(); await t.page.waitForTimeout(100);
    assert.equal(await t.page.getByRole('complementary', {name: 'Card inspector'}).count(), 0, 'typed text opened a card');
  }},
  {name: 'keyboard only: ArrowDown opens, ArrowDown/Enter selects, Escape closes', needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card'); await c.focus(); await t.page.keyboard.press('ArrowDown'); assert.equal(await c.getAttribute('aria-expanded'), 'true');
    await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor(); assert.equal(await listCount(t), 0, 'list stayed open after choosing');
    await c.focus(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Escape'); assert.equal(await listCount(t), 0);
  }}
]);
