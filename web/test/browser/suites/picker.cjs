const {suite, assert} = require('../lib.cjs');
const {assertListPlaced, json} = require('./_shared.cjs');
const open = async t => { await t.combo('Project').click(); await t.page.locator('ul[role=listbox]').waitFor(); };
const listCount = t => t.page.locator('ul[role=listbox]').count();

module.exports = suite('picker', [
  {name: 'closed and open states: aria-expanded, one listbox, selected project shown', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); const c = t.combo('Project');
    assert.equal(await c.getAttribute('aria-expanded'), 'false'); assert.equal(await listCount(t), 0);
    const name = t.data.projects.find(p => p.id === t.data.projectId).name; assert.equal(await c.inputValue(), name);
    await open(t); assert.equal(await c.getAttribute('aria-expanded'), 'true'); assert.equal(await listCount(t), 1);
    assert.equal(await t.page.locator('ul[role=listbox] > li[role=option]').count(), t.data.projects.length, 'one option per controller project');
    assert.equal(await t.page.locator('ul[role=listbox] > li[aria-selected=true]').count(), 1, 'exactly the open project is marked selected');
    await assertListPlaced(t.page, 'picker'); await t.shot(`after-picker-open-${t.vpName}.png`);
  }},
  {name: 'Escape closes only the list and keeps the value, the focus and the drawer', needs: ['project', 'cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await open(t); await t.page.keyboard.press('Escape');
    assert.equal(await listCount(t), 0); assert.equal(await t.combo('Project').getAttribute('aria-expanded'), 'false');
    assert.ok(await t.page.getByRole('complementary', {name: 'Card inspector'}).isVisible(), 'Escape also closed the drawer');
    assert.equal(await t.page.evaluate(() => document.activeElement?.getAttribute('role')), 'combobox', 'focus left the picker');
    await t.page.evaluate(() => document.activeElement.blur()); await t.page.keyboard.press('Escape'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor({state: 'detached'});
  }},
  {name: 'clicking outside closes the list', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await open(t);
    await t.page.mouse.click(t.vp.width - 8, t.vp.height - 90); await t.page.waitForTimeout(150); assert.equal(await listCount(t), 0, 'list stayed open after a click on the page');
    await open(t); await t.page.locator('.foot').click({position: {x: 8, y: 8}}); await t.page.waitForTimeout(150); assert.equal(await listCount(t), 0, 'list stayed open after a click on the footer');
  }},
  {name: 'scrolling the page or resizing the window closes the list', needs: ['project', 'cards'], fn: async t => {
    await t.page.setViewportSize({width: 1440, height: 420}); await t.open(); await open(t); await t.page.evaluate(() => scrollBy(0, 200)); await t.page.waitForTimeout(200); assert.equal(await listCount(t), 0, 'list stayed open after a scroll');
    await open(t); await t.page.setViewportSize({width: 1200, height: 800}); await t.page.waitForTimeout(250); assert.equal(await listCount(t), 0, 'list stayed open after a resize');
  }},
  {name: 'Tab leaves the picker and closes the list', needs: ['project'], fn: async t => {
    await t.open(); await open(t); await t.page.keyboard.press('Tab'); await t.page.waitForTimeout(100); assert.equal(await listCount(t), 0);
  }},
  {name: 'typing filters; text that matches nothing shows a message and cannot be chosen', needs: ['project'], fn: async t => {
    await t.open(); const c = t.combo('Project'); const p = t.data.projects.find(p => p.id === t.data.projectId);
    await open(t); await c.fill(p.id.replace(/^prj-/, '').slice(0, 6)); assert.ok(await t.page.locator('ul[role=listbox] > li[role=option]').count() >= 1, 'short id did not match');
    await c.fill('zzz-no-such-project'); const msg = await t.page.locator('ul[role=listbox] > li').first().innerText(); assert.match(msg, /No loaded option matches/);
    await t.page.keyboard.press('Enter'); await c.blur(); await t.page.waitForTimeout(100);
    assert.equal(await c.inputValue(), p.name, 'typed text became the value'); assert.equal(new URL(t.page.url()).searchParams.get('project'), p.id);
  }},
  {name: 'empty controller: select is disabled, shows the reason, never opens a rectangle (mocked)', viewports: ['desktop', 'mobile'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.route('**/api/projects', r => r.request().method() === 'GET' ? json(r, []) : r.continue());
    await t.open({project: ''}); const c = t.combo('Project');
    assert.ok(await c.isDisabled()); await c.click({force: true}).catch(() => {}); await t.page.keyboard.press('ArrowDown');
    assert.equal(await listCount(t), 0, 'an empty list opened'); assert.equal(await c.getAttribute('aria-expanded'), 'false');
    assert.match(await t.page.locator('.picker .hint').innerText(), /no projects yet/);
    await t.shot(`after-picker-empty-${t.vpName}.png`);
  }},
  {name: 'while loading: select is disabled and no list opens (delayed projects response)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let release; const gate = new Promise(r => { release = r; });
    await t.page.route('**/api/projects', async r => { if (r.request().method() !== 'GET') return r.continue(); await gate; return r.continue(); });
    await t.page.goto(t.BASE); await t.page.locator('.topbar').waitFor(); const c = t.combo('Project');
    assert.ok(await c.isDisabled(), 'select is enabled while loading'); await c.click({force: true}).catch(() => {}); assert.equal(await listCount(t), 0, 'a list opened while loading');
    assert.match(await t.page.locator('.picker .hint').innerText(), /Loading/); await t.shot('after-picker-loading.png');
    release(); if (t.data.projects.length) await t.page.waitForFunction(() => { const i = document.querySelector('.topbar .combo input'); return i && !i.disabled; }, null, {timeout: 8000});
  }},
  {name: 'failed project read: select shows the error and stays closed (mocked 500, no remembered projects)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.page.route('**/api/projects', r => r.request().method() === 'GET' ? json(r, {error: 'database is locked'}, 500) : r.continue());
    await t.open({project: ''}); const c = t.combo('Project');
    assert.ok(await c.isDisabled()); assert.match(await t.page.locator('.picker .hint').innerText(), /Could not load: .*database is locked/); assert.equal(await listCount(t), 0);
    await t.shot('after-picker-error.png');
  }},
  {name: 'keyboard only: ArrowDown opens, ArrowDown/Enter selects, Escape closes', needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card'); await c.focus(); await t.page.keyboard.press('ArrowDown'); assert.equal(await c.getAttribute('aria-expanded'), 'true');
    await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor(); assert.equal(await listCount(t), 0, 'list stayed open after choosing');
    await c.focus(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Escape'); assert.equal(await listCount(t), 0);
  }}
]);
