const {suite, assert} = require('../lib.cjs');

const KONAMI = ['ArrowUp', 'ArrowUp', 'ArrowDown', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'ArrowLeft', 'ArrowRight', 'b', 'a'];
const dialog = t => t.page.getByRole('dialog', {name: 'Easter egg: dancing fireman'});

async function run(t, shot) {
  await t.open();
  assert.equal(await dialog(t).count(), 0, 'the egg must never open by itself');
  const theme = t.page.getByRole('button', {name: 'Dark', exact: true});
  const anchor = (await theme.isVisible()) ? theme : t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true});
  await anchor.focus();
  for (const k of KONAMI) await t.page.keyboard.press(k);
  await dialog(t).waitFor();
  assert.match(await dialog(t).innerText(), /Did someone call 911\?/);
  assert.equal(await dialog(t).getByRole('button', {name: 'Close'}).evaluate(el => el === document.activeElement), true, 'focus moves into the egg');
  const box = await dialog(t).locator('.egg-panel').boundingBox();
  assert.ok(box.x >= 0 && box.x + box.width <= t.vp.width + 1, 'panel fits the viewport');
  await t.page.waitForTimeout(400);
  await t.shot(shot);
  await t.page.keyboard.press('Escape');
  await dialog(t).waitFor({state: 'detached'});
  assert.equal(await anchor.evaluate(el => el === document.activeElement), true, 'focus returns where it was');
}

module.exports = suite('egg', [
  {name: 'egg konami opens the fireman, Escape closes it and restores focus', viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => run(t, `egg-${t.vpName}.png`)},
  {name: 'egg reduced motion shows a still pose', reducedMotion: true, noWaitRows: true, fn: async t => {
    await t.open();
    for (const k of KONAMI) await t.page.keyboard.press(k);
    await dialog(t).waitFor();
    const anim = await dialog(t).locator('.upper').evaluate(el => getComputedStyle(el).animationName);
    assert.equal(anim, 'none');
    await t.shot('egg-reduced.png');
    await t.page.mouse.click(5, 5);
    await dialog(t).waitFor({state: 'detached'});
  }},
  {name: 'egg seven quick clicks on the header logo open it; a click closes it', noWaitRows: true, fn: async t => {
    await t.open();
    const logo = t.page.locator('.topbar .brand img');
    for (let i = 0; i < 6; i++) await logo.click();
    assert.equal(await dialog(t).count(), 0, 'six clicks are not enough');
    await logo.click();
    await dialog(t).waitFor();
    await t.page.mouse.click(10, 10);
    await dialog(t).waitFor({state: 'detached'});
  }},
  {name: 'egg keys typed in a text field do nothing', noWaitRows: true, fn: async t => {
    await t.open();
    const input = t.page.locator('input:visible, textarea:visible').first();
    if (!(await input.count())) return;
    await input.focus();
    for (const k of KONAMI) await t.page.keyboard.press(k);
    await t.page.waitForTimeout(200);
    assert.equal(await dialog(t).count(), 0);
  }}
]);
