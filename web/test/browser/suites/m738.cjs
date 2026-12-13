// M7.38: fireworks when a card is completed. The board read (GET /api/board) is passed through page.route with chosen cards forced to a
// status, so a test can move a card to done between two polls without writing anything to the controller. The battery turns the
// celebration off (lib.cjs); these tests set `celebrate: true` to turn it on, except the "setting off" test.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm738');
const {json} = require('./_shared.cjs');
const {noOverflow, cc} = require('./orchestrator.cjs').helpers;

const COUNT_SHOWS = () => {
  window.__fw = {shows: 0};
  new MutationObserver(ms => { for (const m of ms) for (const n of m.addedNodes) if (n.nodeType === 1 && n.matches?.('canvas[data-fireworks]')) window.__fw.shows++; })
    .observe(document, {childList: true, subtree: true});
};

// Routes the board through a stateful override. Returns {targets, flip(status...), served()}.
async function board(t, {n = 1, start = 'review', hidden = false} = {}) {
  const targets = t.data.cards.filter(c => !['done', 'archived'].includes(c.status)).slice(0, n);
  if (targets.length < n) throw new Skip(`needs ${n} cards that are not done`);
  const over = Object.fromEntries(targets.map(c => [c.id, start]));
  const st = {flipped: false, after: 0};
  await t.page.addInitScript(COUNT_SHOWS);
  await fake(t.page).route(['GET /api/board'], async r => {
    const real = await (await r.fetch()).json();
    const flipped = st.flipped;
    real.cards = (real.cards ?? []).map(c => (over[c.id] ? {...c, status: over[c.id]} : c));
    if (flipped && hidden) await t.page.evaluate(() => { Object.defineProperty(document, 'hidden', {configurable: true, get: () => true}); document.dispatchEvent(new Event('visibilitychange')); });
    await json(r, real);
    if (flipped) st.after++;
  }, {url: /\/api\/board\?/});
  return {
    targets,
    async flip(status = 'done') { for (const c of targets) over[c.id] = status; st.flipped = true; st.after = 0; },
    async served(k = 1) { for (let i = 0; i < 200 && st.after < k; i++) await t.page.waitForTimeout(100); assert.ok(st.after >= k, 'the board was not read again after the change'); await t.page.waitForTimeout(400); }
  };
}

const canvas = t => t.page.locator('canvas[data-fireworks]');
const toast = t => t.page.locator('[data-celebrate-toast]');
const shows = t => t.page.evaluate(() => window.__fw?.shows ?? 0);
const lit = t => canvas(t).evaluate(c => { const d = c.getContext('2d').getImageData(0, 0, c.width, c.height).data; let n = 0; for (let i = 3; i < d.length; i += 64) if (d[i] > 0) n++; return n; });
const PREFS = o => { try { const k = 'entropy.operator.v2'; const v = JSON.parse(localStorage.getItem(k) || '{}'); localStorage.setItem(k, JSON.stringify({...v, ...o})); } catch { /* ignore */ } };

module.exports = suite('m738', [
  {name: '2.15 completion notice does not cover chat controls', viewports: ['mobile','narrow','tablet'], needs: ['project','cards'], celebrate: true, reducedMotion: true, fn: async t => {
    const b = await board(t);
    await t.open({view: 'chat'});
    await t.page.locator('.composer').first().waitFor();
    await b.flip(); await b.served();
    await toast(t).waitFor();
    const overlaps = await toast(t).evaluate(el => {
      const a = el.getBoundingClientRect();
      return [...document.querySelectorAll('.composer, [data-jump-latest], .fail-banner')].some(control => {
        const b = control.getBoundingClientRect();
        return b.width && b.height && a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
      });
    });
    await t.shot(`completion-chat-${t.vpName}.png`);
    assert.equal(overlaps, false);
  }},
  {name: '2.15 completion links open Overview and stay clear of the inspector', viewports: ['mobile','narrow','tablet'], needs: ['project','cards'], celebrate: true, reducedMotion: true, fn: async t => {
    const b = await board(t);
    await t.open();
    await b.flip(); await b.served();
    const link = toast(t).getByRole('link').first();
    const href = new URL(await link.getAttribute('href'), t.page.url());
    assert.equal(href.searchParams.get('card'), b.targets[0].id);
    assert.equal(href.searchParams.get('project'), t.data.projectId);
    assert.equal(href.searchParams.get('tab'), 'overview');
    await link.focus();
    // A browser can create a background tab without a popup opener. Verify
    // the app leaves modified clicks alone, then load the copied address.
    assert.equal(await link.evaluate(a => {
      let handled;
      window.addEventListener('click', event => { handled = event.defaultPrevented; event.preventDefault(); }, {once: true});
      a.dispatchEvent(new MouseEvent('click', {bubbles: true, cancelable: true, ctrlKey: true}));
      return handled;
    }), false);
    const other = await t.ctx.newPage();
    try {
      await other.goto(href.href);
      await other.locator('#insp-overview[aria-selected=true]').waitFor();
      assert.equal(await other.locator('#insp-title').innerText(), b.targets[0].title);
      assert.equal(new URL(other.url()).searchParams.get('card'), b.targets[0].id);
    } finally { await other.close(); }
    await t.page.bringToFront();
    await link.click();
    await t.page.locator('#insp-overview[aria-selected=true]').waitFor();
    assert.equal(await toast(t).count(), 0);
  }},
  {name: 'm738 a refresh that moves a card to done fires the canvas and the toast; clicks pass through; the canvas is removed', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], celebrate: true, fn: async t => {
    const b = await board(t);
    await t.open();
    const title = b.targets[0].title;
    assert.equal(await shows(t), 0, 'nothing celebrates at load');
    await b.flip();
    await canvas(t).waitFor({timeout: 9000});
    const box = await canvas(t).evaluate(c => { const cs = getComputedStyle(c), r = c.getBoundingClientRect(); return {pe: cs.pointerEvents, pos: cs.position, z: cs.zIndex, w: r.width, h: r.height, cw: c.width, dpr: devicePixelRatio, hidden: c.getAttribute('aria-hidden')}; });
    assert.equal(box.pe, 'none'); assert.equal(box.pos, 'fixed'); assert.equal(box.z, '65', 'z-index is --z-celebrate'); assert.equal(box.hidden, 'true');
    assert.ok(Math.abs(box.w - t.vp.width) <= 1 && Math.abs(box.h - t.vp.height) <= 1, `canvas covers the viewport: ${box.w}x${box.h}`);
    assert.equal(box.cw, Math.round(t.vp.width * Math.min(box.dpr, 2)), 'backing store follows the device pixel ratio, capped at 2');
    await t.page.waitForTimeout(650);
    assert.ok(await lit(t) > 20, 'the canvas draws bursts');
    await t.shot(`m738-night-${t.vpName}.png`);
    // Clicks pass through the running show: hit testing skips the canvas, and a real click on a row under it opens the card.
    assert.notEqual(await t.page.evaluate(() => document.elementFromPoint(innerWidth / 2, innerHeight / 2)?.tagName), 'CANVAS');
    assert.equal(await canvas(t).count(), 1, 'the show is still running');
    await t.page.locator('table.data').getByRole('button', {name: title, exact: true}).first().click({timeout: 1500});
    await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
    assert.match(await toast(t).innerText(), new RegExp(`Card done:\\s*${title.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}`));
    assert.equal(await toast(t).evaluate(el => el.closest('[aria-live]')?.getAttribute('aria-live')), 'polite');
    const tb = await toast(t).boundingBox();
    assert.ok(tb.x >= 0 && tb.x + tb.width <= t.vp.width + 0.5, 'toast fits the viewport');
    if (t.vpName === 'mobile') await noOverflow(t);
    await canvas(t).waitFor({state: 'detached', timeout: 6000});
    assert.equal(await shows(t), 1);
    // The toast links to the card.
    if (t.vpName === 'mobile' && await t.page.getByRole('complementary', {name: 'Card inspector'}).count()) await t.page.keyboard.press('Escape');
    await toast(t).getByRole('link', {name: title}).click();
    await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
    assert.equal(await toast(t).count(), 0, 'opening the card closes the toast');
  }},
  {name: 'm738 cards already done at load do not celebrate', needs: ['project', 'cards'], celebrate: true, fn: async t => {
    const b = await board(t, {start: 'done'});
    await t.open();
    await b.flip('done'); // same status: a later read
    await b.served(1);
    assert.equal(await shows(t), 0); assert.equal(await toast(t).count(), 0);
  }},
  {name: 'm738 two cards done in one refresh give one show and an "N cards done" toast', needs: ['project', 'cards'], celebrate: true, fn: async t => {
    const b = await board(t, {n: 2});
    await t.open();
    await b.flip();
    await canvas(t).waitFor({timeout: 9000});
    assert.equal(await canvas(t).getAttribute('data-bursts'), '4', 'two cards: more bursts than one');
    await toast(t).waitFor();
    assert.match(await toast(t).innerText(), /2 cards done/);
    assert.equal(await toast(t).getByRole('link').count(), 2);
    await canvas(t).waitFor({state: 'detached', timeout: 6000});
    assert.equal(await shows(t), 1, 'one show');
  }},
  {name: 'm738 reduced motion shows only the toast', reducedMotion: true, needs: ['project', 'cards'], celebrate: true, fn: async t => {
    const b = await board(t);
    await t.open();
    await b.flip();
    await toast(t).waitFor({timeout: 9000});
    await t.page.waitForTimeout(300);
    assert.equal(await shows(t), 0, 'no canvas under reduced motion');
    await t.shot('m738-reduced.png');
  }},
  {name: 'm738 a hidden tab skips the show', needs: ['project', 'cards'], celebrate: true, fn: async t => {
    const b = await board(t, {hidden: true});
    await t.open();
    await b.flip();
    await b.served(1);
    assert.equal(await shows(t), 0);
  }},
  {name: 'm738 the setting off shows nothing; Control Center Display turns it on and keeps it', needs: ['project', 'cards'], noWaitRows: true, fn: async t => {
    const b = await board(t);
    await t.open();
    await b.flip();
    await b.served(1);
    assert.equal(await shows(t), 0); assert.equal(await toast(t).count(), 0);
    await cc(t, 'Display');
    const box = t.page.getByRole('checkbox', {name: 'Celebrate completed cards'});
    await box.waitFor();
    assert.equal(await box.isChecked(), false, 'off in the battery');
    await box.focus(); await t.page.keyboard.press('Space');
    assert.equal(await box.isChecked(), true);
    assert.equal(await t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2')).celebrate), true);
    await cc(t, 'Display');
    assert.equal(await t.page.getByRole('checkbox', {name: 'Celebrate completed cards'}).isChecked(), true, 'kept across a reload');
    await t.shot('m738-setting.png');
  }},
  {name: 'm738 firehouse: siren and helmet burst', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], celebrate: true, fn: async t => {
    await t.page.addInitScript(PREFS, {themeDark: 'firehouse-night', theme: 'dark', themeFollow: false});
    // The frame clock can precede performance.now() at show startup by a frame.
    await t.page.addInitScript(() => {
      const raf = window.requestAnimationFrame.bind(window);
      window.requestAnimationFrame = cb => raf(time => cb(time - 16));
    });
    const b = await board(t);
    await t.open();
    assert.equal(await t.page.evaluate(() => document.documentElement.dataset.themeId), 'firehouse-night');
    await b.flip();
    await canvas(t).waitFor({timeout: 9000});
    await t.page.waitForTimeout(700);
    assert.ok(await lit(t) > 20, `no fireworks: ${JSON.stringify(t.errors)}`);
    await t.shot(`m738-firehouse-${t.vpName}.png`);
    await canvas(t).waitFor({state: 'detached', timeout: 6000});
  }}
]);
module.exports.helpers = {board, canvas, PREFS};
