// t_c5c14e97: the desktop app has no OS title bar. With a stub `window.entropyDesktop` (a fake bridge that records commands) the header
// is the title bar: drag region, double-click, caption buttons above dialogs, resize bands and the desktop update badge.
// Without the bridge (a normal browser) none of it exists.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const version = '999.0.0', tag = 'v' + version;
const release = {version, tag, prerelease: false, url: 'https://github.com/Quat3rnion/entropy/releases/tag/' + tag};
const result = r => ({status: 'ok', release: r, checked_at: new Date().toISOString()});

const stub = ([installed, confirm]) => {
  const sent = [];
  let maximized = false, titleBar = false;
  const state = () => dispatchEvent(new CustomEvent('entropy-desktop-state', {detail: {maximized, titleBar}}));
  const send = (cmd, edge) => sent.push(edge ? cmd + ':' + edge : cmd);
  const api = Object.freeze({desktop: true, platform: 'linux', version: installed, get maximized() { return maximized; }, get titleBar() { return titleBar; },
    // The app confirms the registration with a state event, as the native side does. Without confirm it keeps the OS title bar.
    setTitleBar: on => { send('setTitleBar:' + on); if (confirm) setTimeout(() => { titleBar = on === true; state(); }, 30); },
    drag: () => send('drag'), minimize: () => send('minimize'), close: () => send('close'), resize: e => send('resize', e),
    toggleMaximize: () => { send('toggleMaximize'); maximized = !maximized; state(); }});
  Object.defineProperty(window, 'entropyDesktop', {value: api});
  window.__sent = sent;
};
async function desktop(t, installed = '0.2.2', confirm = true) {
  await t.ctx.addInitScript(stub, [installed, confirm]);
  await controller(t.page, 'titlebar').json('GET /api/updates', result(release));
  await t.open();
  if (confirm) { await t.page.locator('[data-caption]').first().waitFor(); assert.deepEqual(await sent(t), ['setTitleBar:true']); }
}
const sent = t => t.page.evaluate(() => window.__sent.splice(0));

module.exports = suite('titlebar', [
  {name: 'desktop title bar: drag region, double-click, caption buttons and keyboard', viewports: ['desktop', 'mobile'], fn: async t => {
    await desktop(t);
    const p = t.page, bar = p.locator('header.topbar[data-titlebar]');
    await bar.waitFor();
    const caption = p.getByRole('group', {name: 'Window'});
    await caption.waitFor();
    // Caption buttons sit at the right end of the first header row with native widths, and do not cover header controls.
    const cap = await caption.boundingBox(), vw = t.vp.width;
    assert.ok(Math.abs(cap.x + cap.width - vw) <= 1 && cap.y === 0, 'captions at the top right');
    assert.equal(Math.round(cap.width), vw <= 760 ? 108 : 138);
    for (const sel of ['[data-inbox-btn]', '[data-user-btn]', '.proj-now']) {
      const b = await p.locator(sel).count() ? await p.locator(sel).first().boundingBox() : null;
      if (b) assert.ok(b.x + b.width <= cap.x || b.y >= cap.y + cap.height, `${sel} is not under the caption buttons`);
    }
    assert.ok(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no horizontal overflow');
    // Empty header space: press and move drags; a double-click toggles maximize. Controls stay controls.
    // Plain header text is a drag region: the brand, or the view name where the brand is hidden (phone width).
    const brand = await p.locator('.topbar .brand:visible, .topbar .view-name:visible, .topbar .grow').first().boundingBox();
    await p.mouse.move(brand.x + 4, brand.y + brand.height / 2); await p.mouse.down(); await p.mouse.move(brand.x + 40, brand.y + 20); await p.mouse.up();
    assert.deepEqual(await sent(t), ['drag']);
    await p.mouse.click(brand.x + 4, brand.y + brand.height / 2); assert.deepEqual(await sent(t), [], 'a click without movement is not a drag');
    await p.mouse.dblclick(brand.x + 4, brand.y + brand.height / 2);
    assert.deepEqual(await sent(t), ['toggleMaximize']);
    const max = p.locator('[data-cap=maximize]');
    assert.equal(await max.getAttribute('aria-label'), 'Restore');
    await p.locator('.proj-now').dblclick();
    assert.deepEqual(await sent(t), [], 'a button in the header is not a drag region');
    if (await p.getByRole('dialog', {name: 'Switch project'}).isVisible()) await p.keyboard.press('Escape');
    // Keyboard: the caption buttons are focusable and act on Enter.
    await max.focus(); await p.keyboard.press('Enter');
    assert.equal(await max.getAttribute('aria-label'), 'Maximize');
    await p.keyboard.press('Shift+Tab'); assert.equal(await p.evaluate(() => document.activeElement?.dataset.cap), 'minimize');
    await p.keyboard.press('Enter');
    await p.locator('[data-cap=close]').click();
    assert.deepEqual(await sent(t), ['toggleMaximize', 'minimize', 'close']);
    await p.locator('[data-cap=close]').hover();
    await p.waitForTimeout(200); // the hover colour has a short transition
    const red = await p.evaluate(() => { const d = document.createElement('i'); d.style.color = 'var(--bad)'; document.body.append(d); const v = getComputedStyle(d).color; d.remove(); return v; });
    assert.equal(await p.locator('[data-cap=close]').evaluate(e => getComputedStyle(e).backgroundColor), red, 'close turns red on hover');
    await t.shot(`titlebar-${t.vpName}.png`);
  }},
  {name: 'desktop title bar: resize bands at the edges, off while maximized', fn: async t => {
    await desktop(t);
    const p = t.page;
    await p.locator('[data-resize-bands]').waitFor({state: 'attached'});
    const {width, height} = t.vp;
    for (const [x, y, edge] of [[1, height / 2, 'w'], [width / 2, height - 1, 's'], [width - 1, height / 2, 'e'], [width / 3, 1, 'n'], [width - 2, height - 2, 'se'], [1, 1, 'nw']]) {
      assert.equal(await p.evaluate(([x, y]) => document.elementFromPoint(x, y)?.dataset.edge, [x, y]), edge, `band ${edge}`);
      await p.mouse.move(x, y); await p.mouse.down(); await p.mouse.up();
    }
    assert.deepEqual(await sent(t), ['resize:w', 'resize:s', 'resize:e', 'resize:n', 'resize:se', 'resize:nw']);
    // A band is only a few pixels: the point next to it is the page.
    assert.equal(await p.evaluate(() => document.elementFromPoint(8, innerHeight / 2)?.closest('[data-resize-bands]')), null);
    // The top-right corner belongs to the close button, not to a band.
    assert.equal(await p.evaluate(() => document.elementFromPoint(innerWidth - 2, 2)?.closest('[data-cap]')?.dataset.cap), 'close');
    await p.locator('[data-cap=maximize]').click(); await sent(t);
    assert.equal(await p.locator('[data-resize-bands]').count(), 0);
  }},
  {name: 'desktop title bar: caption buttons stay usable above a modal dialog and the narrow rail sheet', viewports: ['desktop', 'mobile'], fn: async t => {
    await desktop(t);
    const p = t.page;
    await p.locator('[data-inbox-btn]').click();
    const dlg = p.getByRole('dialog', {name: 'Inbox'}); await dlg.waitFor();
    const close = p.locator('[data-cap=close]:visible');
    assert.equal(await close.count(), 1, 'one visible set of caption buttons');
    const b = await close.boundingBox();
    assert.ok(await p.evaluate(([x, y]) => !!document.elementFromPoint(x, y)?.closest('[data-cap]'), [b.x + b.width / 2, b.y + b.height / 2]), 'caption on top of the dialog backdrop');
    await close.click();
    assert.deepEqual(await sent(t), ['close']);
    await t.shot(`titlebar-dialog-${t.vpName}.png`);
    await p.keyboard.press('Escape'); await dlg.waitFor({state: 'detached'});
    if (t.vp.width <= 760) {
      await t.openRail();
      const rc = await p.locator('.rail').boundingBox(), cap = await p.locator('[data-caption]').first().boundingBox();
      assert.ok(rc.y >= cap.y + cap.height - 1, 'the rail sheet starts below the caption buttons');
    }
  }},
  {name: 'desktop title bar: update badge for a newer desktop release opens the update details', viewports: ['desktop', 'mobile'], fn: async t => {
    await desktop(t);
    const p = t.page, badge = p.locator('[data-desktop-update]');
    await badge.waitFor();
    assert.match(await badge.getAttribute('aria-label'), /Desktop app update available: 999\.0\.0\. Installed: 0\.2\.2/);
    await badge.focus(); await p.keyboard.press('Enter');
    const section = p.getByRole('region', {name: 'Panel updates'});
    await section.waitFor();
    assert.ok(await section.getByRole('heading').evaluate(el => el === document.activeElement));
    assert.ok(await section.locator('[data-desktop-version]').getByText('0.2.2').isVisible());
    assert.equal(await section.getByRole('link', {name: 'Release notes on GitHub'}).getAttribute('href'), release.url);
    assert.ok(await section.getByRole('button', {name: 'Check now'}).isVisible());
  }},
  {name: 'desktop title bar: no badge when the desktop app is current', fn: async t => {
    await desktop(t, version);
    await t.page.locator('[data-caption]').waitFor();
    await t.page.waitForTimeout(300);
    assert.equal(await t.page.locator('[data-desktop-update]').count(), 0);
  }},
  {name: 'desktop title bar: an app that keeps the OS title bar gets no caption buttons, drag region or bands', fn: async t => {
    await desktop(t, '0.2.2', false);
    const p = t.page;
    await p.waitForTimeout(400);
    assert.deepEqual(await sent(t), ['setTitleBar:true'], 'the panel asks once');
    assert.equal(await p.locator('[data-titlebar], [data-caption], [data-resize-bands]').count(), 0);
    const brand = await p.locator('.topbar .brand').boundingBox();
    await p.mouse.move(brand.x + 4, brand.y + 8); await p.mouse.down(); await p.mouse.move(brand.x + 60, brand.y + 30); await p.mouse.up();
    await p.mouse.dblclick(brand.x + 4, brand.y + 8);
    assert.deepEqual(await sent(t), [], 'no window commands');
    // The update badge still works: it needs only the installed version.
    await p.locator('[data-desktop-update]').waitFor();
  }},
  {name: 'browser without the bridge: header unchanged, no captions, bands or desktop badge', viewports: ['desktop', 'mobile'], fn: async t => {
    await controller(t.page, 'titlebar').json('GET /api/updates', result(release));
    await t.open();
    const p = t.page;
    assert.equal(await p.locator('[data-titlebar]').count(), 0);
    assert.equal(await p.locator('[data-caption], [data-resize-bands], [data-desktop-update]').count(), 0);
    assert.equal(await p.evaluate(() => 'desktop' in document.documentElement.dataset), false);
    assert.equal(await p.locator('.topbar').evaluate(e => getComputedStyle(e).userSelect), 'auto');
    const pad = await p.locator('.topbar').evaluate(e => getComputedStyle(e).paddingRight);
    assert.ok(parseFloat(pad) <= 16, `header padding unchanged: ${pad}`);
  }},
]);
