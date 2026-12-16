const {suite, assert, VIEWS} = require('../lib.cjs');
const {assertDisjoint, rects} = require('./_shared.cjs');

// Elements that stick out of the viewport and are not clipped by a scrolling or clipping ancestor.
const escapes = vw => {
  const out = [];
  for (const el of document.body.querySelectorAll('*')) {
    const cs = getComputedStyle(el); if (cs.display === 'none' || cs.visibility === 'hidden') continue;
    if (el.closest('.sr, .skip, svg, [aria-hidden=true]') && !el.matches('.combo-list')) continue;
    const cd = el.closest('details:not([open])'); if (cd && !el.closest('summary')) continue; // closed details are not rendered
    const r = el.getBoundingClientRect(); if (r.width < 1 || r.right <= vw + 1) continue;
    let a = el.parentElement, contained = false;
    while (a && a !== document.documentElement) { const o = getComputedStyle(a); if (/(auto|scroll|hidden|clip)/.test(o.overflowX) && a.getBoundingClientRect().right <= vw + 1) { contained = true; break; } a = a.parentElement; }
    if (!contained) out.push(`${el.tagName}.${String(el.className).slice(0, 30)} right=${Math.round(r.right)}`);
  }
  return out.slice(0, 8);
};

module.exports = suite('a11y', [
  {name: 'first Tab stop is a visible skip link that moves focus to main', viewports: ['desktop', 'mobile'], fn: async t => {
    await t.open(); await t.page.keyboard.press('Tab');
    const s = await t.page.evaluate(() => { const e = document.activeElement, r = e.getBoundingClientRect(); return {cls: e.className, top: r.top, text: e.textContent.trim(), z: getComputedStyle(e).zIndex}; });
    assert.equal(s.cls, 'skip'); assert.ok(s.top >= 0, 'skip link is off screen when focused'); assert.match(s.text, /Skip to content/);
    const top = await t.page.evaluate(() => { const r = document.activeElement.getBoundingClientRect(); return document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)?.className; }); assert.equal(top, 'skip', 'skip link is covered by ' + top);
    await t.shot(`after-skip-${t.vpName}.png`); await t.page.keyboard.press('Enter'); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'main');
  }},
  {name: 'tabbing through the page: every stop shows a focus indicator and is never covered by the header or footer', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); const bad = [], seen = new Set();
    for (let i = 0; i < 70; i++) {
      await t.page.keyboard.press('Tab'); await t.page.waitForTimeout(30);
      const f = await t.page.evaluate(() => {
        const e = document.activeElement; if (!e || e === document.body) return null; const cs = getComputedStyle(e), r = e.getBoundingClientRect();
        const cx = Math.min(Math.max(r.left + r.width / 2, 1), innerWidth - 1), cy = Math.min(Math.max(r.top + r.height / 2, 1), innerHeight - 1), top = document.elementFromPoint(cx, cy);
        return {cover: `${top?.tagName}.${top?.className} at ${cx},${cy}`, name: `${e.tagName}${e.id ? '#' + e.id : ''}.${String(e.className).slice(0, 24)} "${(e.getAttribute('aria-label') || e.textContent || e.placeholder || '').trim().slice(0, 24)}"`,
          outline: cs.outlineStyle !== 'none' && parseFloat(cs.outlineWidth) > 0, shadow: cs.boxShadow !== 'none', visible: r.width > 0 && r.height > 0, covered: !(top && (top === e || e.contains(top) || top.contains(e))), vis: cs.visibility};
      });
      if (!f) continue; if (seen.has(f.name)) continue; seen.add(f.name);
      if (!f.visible || f.vis === 'hidden') bad.push('invisible focus target ' + f.name);
      if (!f.outline && !f.shadow) bad.push('no focus indicator on ' + f.name);
      if (f.covered) bad.push('covered while focused: ' + f.name + ' by ' + f.cover);
    }
    assert.ok(seen.size >= 15, 'only ' + seen.size + ' distinct tab stops reached'); assert.deepEqual(bad, []); console.log(`#   ${seen.size} distinct tab stops checked`);
    await t.shot(`after-focus-${t.vpName}.png`);
  }},
  {name: 'no positive tabindex; every button and control has an accessible name', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); for (const v of VIEWS) { await t.go(v); await t.page.waitForTimeout(150);
      const r = await t.page.evaluate(() => ({pos: [...document.querySelectorAll('[tabindex]')].filter(e => Number(e.getAttribute('tabindex')) > 0).length,
        unnamed: [...document.querySelectorAll('button, [role=tab], [role=combobox], input:not([type=hidden]), select, textarea, a[href]')].filter(e => e.offsetParent !== null || getComputedStyle(e).position === 'fixed')
          .filter(e => { const l = e.labels && [...e.labels].map(x => x.textContent).join(''); return !(e.getAttribute('aria-label') || e.getAttribute('aria-labelledby') || e.getAttribute('title') || l?.trim() || e.textContent.trim() || e.placeholder); }).map(e => `${e.tagName}.${e.className}`)}));
      assert.equal(r.pos, 0, v + ': positive tabindex'); assert.deepEqual(r.unnamed, [], v + ': controls without a name'); }
  }},
  {name: 'landmarks: one main, a banner, a labelled workspace nav, a labelled footer', viewports: ['desktop'], fn: async t => {
    await t.open(); assert.equal(await t.page.getByRole('main').count(), 1); assert.equal(await t.page.getByRole('banner').count(), 1);
    assert.equal(await t.page.getByRole('navigation', {name: 'Workspace'}).count(), 1); assert.equal(await t.page.getByRole('contentinfo', {name: 'Health'}).count(), 1);
    assert.equal(await t.page.getByRole('navigation', {name: 'Views'}).count(), 1, 'the view navigation is not one labelled nav'); assert.equal(await t.page.locator('.topbar [role=tab], .topbar [data-view]').count(), 0, 'view tabs are still in the header');
  }},
  {name: 'rail navigation: arrow keys move focus and Enter opens a view; "/" focuses search; Ctrl+K opens the palette and Enter navigates', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    await t.open(); await t.page.locator('#view-board').focus(); await t.page.keyboard.press('ArrowDown');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'view-plans');
    assert.equal(await t.page.locator('#view-board').getAttribute('aria-current'), 'page');
    await t.page.keyboard.press('ArrowDown');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'view-chat'); assert.equal(await t.page.locator('#view-chat').getAttribute('aria-current'), null, 'an arrow opened the view'); await t.page.keyboard.press('Enter');
    assert.equal(await t.page.locator('#view-chat').getAttribute('aria-current'), 'page'); await t.page.keyboard.press('ArrowUp');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'view-plans');
    await t.page.keyboard.press('ArrowUp'); await t.page.keyboard.press('Enter'); await t.page.locator('main').click({position: {x: 5, y: 5}}); await t.page.keyboard.press('/');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'search');
    await t.page.keyboard.press('Control+k'); const pal = t.page.locator('.palette'); await pal.waitFor(); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox', 'palette did not take focus');
    await t.page.keyboard.press('Tab'); assert.ok(await pal.evaluate(e => e.contains(document.activeElement)), 'focus escaped the palette'); await t.page.keyboard.type('queue'); await t.page.keyboard.press('Enter');
    await pal.waitFor({state: 'detached'}); assert.equal(await t.page.locator('#view-queue').getAttribute('aria-current'), 'page');
  }},
  {name: 'Escape closes the palette first, then the rail, then the drawer', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    await t.page.keyboard.press('Escape'); await t.page.locator('.palette').waitFor({state: 'detached'}); assert.ok(await t.page.getByRole('complementary', {name: 'Card inspector'}).isVisible(), 'the drawer closed with the palette');
    await t.page.locator('main').click({position: {x: 5, y: 5}}); await t.page.keyboard.press('Escape'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor({state: 'detached'});
  }},
  {name: 'reduced motion: animations and transitions are effectively off', viewports: ['desktop', 'mobile'], reducedMotion: true, fn: async t => {
    await t.open(); const r = await t.page.evaluate(() => { const d = s => { const e = document.querySelector(s); if (!e) return null; const c = getComputedStyle(e); return {a: parseFloat(c.animationDuration), t: parseFloat(c.transitionDuration)}; };
      return {body: d('body'), btn: d('.btn'), shape: d('[data-status=running] .shape'), rail: d('.rail'), mq: matchMedia('(prefers-reduced-motion: reduce)').matches}; });
    assert.ok(r.mq, 'reduced motion was not emulated'); for (const k of ['body', 'btn', 'shape', 'rail']) if (r[k]) { assert.ok(r[k].a < 0.001, `${k} animation ${r[k].a}s`); assert.ok(r[k].t < 0.001, `${k} transition ${r[k].t}s`); }
  }},
  {name: 'with motion allowed the same controls do animate (guards against the rule always being on)', viewports: ['desktop'], fn: async t => {
    await t.open(); const tr = await t.page.evaluate(() => parseFloat(getComputedStyle(document.querySelector('.btn')).transitionDuration)); assert.ok(tr >= 0.1, 'button transition is ' + tr + 's');
  }},
  {name: 'no horizontal overflow and nothing escapes the viewport in any view at 360px', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await t.open(); const check = async w => { const sw = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(sw <= 360, `${w}: scrollWidth ${sw}`); const e = await t.page.evaluate(escapes, 360); assert.deepEqual(e, [], `${w}: elements outside the viewport`); };
    await check('board'); for (const v of VIEWS.slice(1)) { await t.go(v); await t.page.waitForTimeout(350); await check(v); }
    await t.go('sessions'); for (const id of ['traces', 'runs', 'broadcast']) { await t.page.locator('#st-' + id).click(); await t.page.waitForTimeout(250); await check('sessions/' + id); }
    await t.go('settings'); for (const s of ['Security', 'Project location', 'Agents', 'Tool permissions', 'Providers', 'Usage']) { await t.page.locator('.cc-nav').getByRole('button', {name: s}).click(); await t.page.waitForTimeout(200); await check('settings/' + s); }
  }},
  {name: 'no overflow at 360px with the rail open, the drawer open, a list open and the palette open', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); const sw = async w => { assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= 360, w + ' overflows'); };
    await t.openRail(); await sw('rail'); await t.openCreateForm(); for (const m of ['Import', 'Clone remote']) { await t.createForm().getByRole('button', {name: m}).click(); await sw(m); }
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); await t.go('board'); // M7.36: the create form is on the Projects page
    await t.combo('Open a card').click(); await sw('combo'); await t.page.keyboard.press('Escape');
    await t.openDrawer(); await sw('drawer'); for (const tab of ['Workflow', 'Links', 'Workspace', 'Patch', 'Checks', 'Activity', 'Publish', 'Knowledge']) { await t.inspect(new RegExp('^' + tab)); await sw('drawer/' + tab); }
    await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor(); await sw('palette');
  }},
  {name: 'light theme keeps the same geometry, no overlaps and no overflow', viewports: ['desktop', 'mobile'], fn: async t => {
    await t.open(); const dark = await rects(t.page); const hd = await t.page.evaluate(() => document.querySelector('.chrome').getBoundingClientRect().height);
    if (t.vp.width <= 760) { await t.openRail(); await t.page.getByRole('group', {name: 'Theme'}).last().getByRole('button', {name: 'Light'}).click(); await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300); }
    else await t.page.getByRole('group', {name: 'Theme'}).getByRole('button', {name: 'Light'}).click();
    await t.page.waitForTimeout(200); assert.equal(await t.page.evaluate(() => document.documentElement.dataset.theme), 'light');
    assertDisjoint(await rects(t.page)); const h2 = await t.page.evaluate(() => document.querySelector('.chrome').getBoundingClientRect().height); assert.ok(Math.abs(h2 - hd) <= 1, `header height changed ${hd} -> ${h2}`);
    assert.ok(await t.page.evaluate(w => document.documentElement.scrollWidth <= w, t.vp.width)); await t.shot(`after-light-${t.vpName}.png`);
    await t.page.reload(); assert.equal(await t.page.evaluate(() => document.documentElement.dataset.theme), 'light', 'theme did not persist');
  }}
]);
