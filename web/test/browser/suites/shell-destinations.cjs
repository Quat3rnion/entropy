// 2.13: shell destinations stay findable. In icons-only mode the desktop rail keeps the project actions (Dispatch, Commands,
// Close project). The command palette knows "settings" as another name for Control Center and lists its sections and
// subsections, and a chosen section takes keyboard focus. The phone menu shows a scroll cue while more of it is below.
// Everything here only reads from the controller; closing a project is local to the browser.
const {suite, assert} = require('../lib.cjs');

const actions = t => t.rail().getByRole('group', {name: 'Project actions'});
const active = t => t.page.evaluate(() => { const e = document.activeElement; return e ? (e.getAttribute('aria-label') || e.id || e.tagName) : ''; });
const railWidth = async t => (await t.rail().boundingBox()).width;
async function iconsOnly(t) {
  await t.rail().getByRole('button', {name: 'Icons only'}).click();
  assert.ok(await railWidth(t) < 80, 'the rail did not collapse');
}
const options = t => t.page.locator('#pal-list [role=option]').allInnerTexts();
async function choose(t, label) {
  const labels = await options(t), i = labels.indexOf(label);
  assert.ok(i >= 0, `"${label}" is not offered: ${labels.join(' | ')}`);
  for (let n = 0; n < i; n++) await t.page.keyboard.press('ArrowDown');
  assert.equal(await t.page.locator('#pal-list li.on').innerText(), label);
  await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor({state: 'detached'});
}

module.exports = suite('shell-destinations', [
  {name: '2.13 icons-only rail: switch, close the project and open Providers by keyboard without expanding the rail', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await t.open(); await iconsOnly(t);
    const group = actions(t); await group.waitFor();
    for (const name of ['Dispatch', 'Commands', 'Close project']) {
      const b = group.getByRole('button', {name, exact: true}), box = await b.boundingBox();
      assert.ok(box && box.width >= 24 && box.height >= 24, `${name} is not visible: ${JSON.stringify(box)}`);
      // In view without scrolling the rail: the view list alone is taller than a 900px window.
      assert.ok(box.y >= 0 && box.y + box.height <= t.vp.height, `${name} is outside the window: ${JSON.stringify(box)}`);
      assert.ok(await b.getAttribute('title'), `${name} has no tooltip`);
    }
    await t.shot(`icons-actions-${t.vpName}.png`);
    // Switch: the header opens the switcher; Escape returns to it.
    const now = t.page.locator('.proj-now'); await now.focus(); await t.page.keyboard.press('Enter');
    const dialog = t.page.getByRole('dialog', {name: 'Switch project'}); await dialog.waitFor();
    await t.page.keyboard.press('Escape'); await dialog.waitFor({state: 'detached'});
    assert.ok(await now.evaluate(e => e === document.activeElement), 'Escape did not return focus to the header switcher');
    // Close the project from the collapsed rail. Focus goes to the switcher, the rail stays collapsed.
    await group.getByRole('button', {name: 'Close project', exact: true}).focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => !new URL(location.href).searchParams.get('project'));
    assert.match(await now.getAttribute('aria-label'), /^No project open/);
    assert.ok(await now.evaluate(e => e === document.activeElement), `focus after Close project: ${await active(t)}`);
    assert.equal(await group.getByRole('button', {name: 'Close project'}).count(), 0, 'Close project stayed without a project');
    assert.ok(await group.getByRole('button', {name: 'Dispatch', exact: true}).isDisabled(), 'Dispatch is enabled without a project');
    assert.ok(await railWidth(t) < 80, 'closing the project expanded the rail');
    // Commands from the collapsed rail; Escape gives focus back to the button.
    const commands = group.getByRole('button', {name: 'Commands', exact: true});
    await commands.focus(); await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor();
    assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox');
    await t.page.keyboard.press('Escape'); await t.page.locator('.palette').waitFor({state: 'detached'});
    assert.ok(await commands.evaluate(e => e === document.activeElement), `Escape returned focus to ${await active(t)}`);
    // Open Providers: the section is current and has keyboard focus.
    // The first visit may take longer than a dozen frames on a cold connection.
    await t.page.route('**/assets/SettingsView-*.js', async route => {
      await new Promise(resolve => setTimeout(resolve, 500));
      await route.continue();
    });
    await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor();
    await t.page.keyboard.type('settings prov');
    await choose(t, 'Control Center: Providers');
    await t.page.locator('[data-cc-context] strong').filter({hasText: /^Providers$/}).waitFor();
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'cc-panel', `focus is on ${await active(t)}`);
    assert.ok(await railWidth(t) < 80, 'opening Providers expanded the rail');
    await t.shot(`icons-providers-${t.vpName}.png`);
  }},
  {name: '2.13 palette: "settings" finds Control Center first, then its sections; a subsection opens with focus on it', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    await t.page.keyboard.type('settings');
    const labels = await options(t);
    assert.equal(labels[0], 'Go to Control Center', `first match: ${labels[0]}`);
    for (const l of ['Control Center: Providers', 'Control Center: Health']) assert.ok(labels.includes(l), `${l} is missing: ${labels.join(' | ')}`);
    await t.shot(`palette-settings-${t.vpName}.png`);
    await t.page.keyboard.press('Control+a'); await t.page.keyboard.type('run budget');
    await choose(t, 'Control Center: Run budget');
    await t.page.waitForFunction(() => document.activeElement?.id === 'run-budget-settings');
    assert.match(await t.page.locator('[data-cc-context] strong').innerText(), /^Project workflow$/);
    // A plain section from inside Control Center also takes focus.
    await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    await t.page.keyboard.type('control center: display');
    await choose(t, 'Control Center: Display');
    await t.page.waitForFunction(() => document.activeElement?.id === 'cc-panel');
    assert.match(await t.page.locator('[data-cc-context] strong').innerText(), /^Display$/);
  }},
  {name: '2.13 phone menu: a cue shows while more of the menu is below and goes away at the end', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openRail();
    const cue = t.page.locator('[data-rail-cue]');
    const fits = await t.page.evaluate(() => { const r = document.querySelector('.rail'); return r.scrollHeight <= r.clientHeight + 8; });
    assert.ok(!fits, 'the seeded phone menu fits without scrolling; the cue cannot be checked');
    await t.page.waitForFunction(() => document.querySelector('[data-rail-cue]')?.dataset.railCue === 'on');
    assert.ok(await cue.getByText('More below').isVisible(), 'the cue text is not visible');
    const box = await t.page.evaluate(() => { const r = document.querySelector('.rail').getBoundingClientRect(), c = document.querySelector('[data-rail-cue] > span').getBoundingClientRect(); return {rail: r.bottom, cue: c.bottom, left: c.left, right: c.right, railLeft: r.left, railRight: r.right}; });
    assert.ok(Math.abs(box.cue - box.rail) <= 2, `the cue is not at the bottom of the menu: ${JSON.stringify(box)}`);
    assert.ok(box.left >= box.railLeft - 1 && box.right <= box.railRight + 1, `the cue leaves the menu: ${JSON.stringify(box)}`);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= t.vp.width, 'the page scrolls sideways');
    await t.shot(`phone-menu-cue-${t.vpName}.png`);
    // Keyboard: Tab to the last control scrolls the menu to its end; the cue goes away.
    await t.page.locator('.rail-foot button').last().focus();
    await t.page.waitForFunction(() => document.querySelector('[data-rail-cue]')?.dataset.railCue === 'off');
    await cue.getByText('More below').waitFor({state: 'hidden', timeout: 2000}); // it fades out in 150 ms
    await t.shot(`phone-menu-end-${t.vpName}.png`);
    await t.page.evaluate(() => { document.querySelector('.rail').scrollTop = 0; });
    await t.page.waitForFunction(() => document.querySelector('[data-rail-cue]')?.dataset.railCue === 'on');
  }}
]);
