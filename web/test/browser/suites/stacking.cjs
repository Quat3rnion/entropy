const {suite, assert, rectOf, overlapArea, coveredShare} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'stacking');
const {assertListPlaced, rects, assertDisjoint, fakeRun, json} = require('./_shared.cjs');
const ALL = ['desktop', 'laptop', 'tablet', 'portrait', 'mobile'];

module.exports = suite('stacking', [
  {name: 'header, job strip, rail, drawer and footer rectangles do not overlap', viewports: ALL, fn: async t => {
    await t.open(); assertDisjoint(await rects(t.page));
    if (t.data.cards.length) { await t.openDrawer(); await t.page.waitForTimeout(200); const r = await rects(t.page);
      if (t.vp.width > 760) assertDisjoint(r); else assertDisjoint(r, ['foot', 'drawer']); }
    await t.shot(`after-layout-${t.vpName}.png`);
  }},
  {name: 'every header, strip and footer control is the topmost element at its centre', viewports: ALL, fn: async t => {
    await t.open();
    const bad = await t.page.evaluate(() => {
      const strip = document.querySelector('.jobs .chips')?.getBoundingClientRect(), out = [];
      for (const el of document.querySelectorAll('.topbar button, .topbar input, .topbar [role=tab], .jobs .chip, .foot a, .foot button')) {
        const r = el.getBoundingClientRect(), cs = getComputedStyle(el); if (cs.visibility === 'hidden' || cs.display === 'none' || r.width < 1) continue;
        const x = r.left + r.width / 2, y = r.top + r.height / 2; if (x < 0 || x > innerWidth || y < 0 || y > innerHeight) continue;
        const inStrip = el.classList.contains('chip'); if (inStrip && strip && (x < strip.left || x > strip.right)) continue;
        const nav = el.closest('.nav'); if (nav) { const n = nav.getBoundingClientRect(); if (x < n.left || x > n.right) continue; }
        const top = document.elementFromPoint(x, y); if (!top || !(el === top || el.contains(top) || top.contains(el))) out.push(`${el.tagName}.${el.className || el.id || el.textContent.trim().slice(0, 20)} covered by ${top?.tagName}.${top?.className}`);
      }
      return out;
    });
    assert.deepEqual(bad, []);
  }},
  {name: '--chrome-h and --foot-h equal the real header and footer heights at every width', fn: async t => {
    await t.open();
    for (const w of [1440, 1181, 1100, 900, 761, 700, 500, 360]) {
      await t.page.setViewportSize({width: w, height: 800}); await t.page.waitForTimeout(350);
      const m = await t.page.evaluate(() => {
        const cs = getComputedStyle(document.documentElement), c = document.querySelector('.chrome').getBoundingClientRect(), f = document.querySelector('.foot').getBoundingClientRect();
        const rail = document.querySelector('.rail'), rr = rail.getBoundingClientRect(), rs = getComputedStyle(rail);
        return {varC: parseFloat(cs.getPropertyValue('--chrome-h')), varF: parseFloat(cs.getPropertyValue('--foot-h')), chrome: c.height, chromeBottom: c.bottom, foot: f.height, railTop: rr.top, railPos: rs.position, railVisible: rs.visibility !== 'hidden' && rr.right > 0, sw: document.documentElement.scrollWidth};
      });
      assert.ok(Math.abs(m.varC - m.chrome) <= 1, `${w}px: --chrome-h ${m.varC} vs header ${m.chrome}`);
      assert.ok(Math.abs(m.varF - m.foot) <= 1, `${w}px: --foot-h ${m.varF} vs footer ${m.foot}`);
      if (w > 760 && m.railVisible) assert.ok(Math.abs(m.railTop - m.chromeBottom) <= 1, `${w}px: rail top ${m.railTop} is not at the header bottom ${m.chromeBottom}`);
      assert.ok(m.sw <= w, `${w}px: horizontal overflow ${m.sw}`);
    }
  }},
  {name: '--chrome-h follows the job strip appearing (mocked live run)', needs: ['project'], fn: async t => {
    let live = false;
    await fake(t.page).route(['GET /api/runs'], r => json(r, live ? [fakeRun(1)] : []));
    await t.open(); const before = await t.page.evaluate(() => ({h: document.querySelector('.chrome').getBoundingClientRect().height, strip: !!document.querySelector('.jobs')}));
    if (before.strip) return; // real running cards already show the strip; nothing to toggle
    live = true; await t.page.waitForSelector('.jobs', {timeout: 12000});
    await t.page.waitForTimeout(300);
    const after = await t.page.evaluate(() => ({h: document.querySelector('.chrome').getBoundingClientRect().height, v: parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--chrome-h')), railTop: document.querySelector('.rail').getBoundingClientRect().top, bottom: document.querySelector('.chrome').getBoundingClientRect().bottom}));
    assert.ok(after.h > before.h, `chrome did not grow (${before.h} -> ${after.h})`);
    assert.ok(Math.abs(after.v - after.h) <= 1, `--chrome-h ${after.v} vs ${after.h}`);
    if (t.vp.width > 760) assert.ok(Math.abs(after.railTop - after.bottom) <= 1, 'rail did not follow the header');
  }, allowResourceErrors: true},
  {name: 'card select list is portaled, opaque, topmost and inside the viewport', viewports: ['desktop', 'tablet', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.combo('Open a card').click();
    await assertListPlaced(t.page, 'card select'); await t.shot(`after-picker-${t.vpName}.png`);
  }},
  {name: 'picker list stays on top while the drawer is open', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await t.combo('Open a card').click(); await assertListPlaced(t.page, 'picker with drawer');
    await t.shot(`after-picker-drawer-${t.vpName}.png`);
  }},
  {name: 'card select list stays on top and clear of the footer, with and without the drawer', viewports: ['desktop', 'tablet', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.combo('Open a card').click(); await assertListPlaced(t.page, 'card select'); await t.page.keyboard.press('Escape');
    // Between 761 and 1180px the drawer floats over the right of the board by design (the select sits under it), so only the 3-column layout is exercised.
    if (t.vp.width > 1180) { await t.openDrawer(); await t.combo('Open a card').click(); await assertListPlaced(t.page, 'card select with drawer'); }
  }},
  {name: 'a combo near the bottom of the viewport flips above instead of hiding under the footer', needs: ['cards'], fn: async t => {
    await t.page.setViewportSize({width: 1440, height: 420}); await t.open(); await t.page.evaluate(() => scrollTo(0, 0));
    const box = await t.combo('Open a card').boundingBox();
    await t.combo('Open a card').click(); const info = await assertListPlaced(t.page, 'short viewport');
    assert.ok(info.bottom <= info.footTop + 1 && info.top >= 0, `list ${info.top}-${info.bottom} (control at ${Math.round(box.y)})`);
  }},
  {name: 'command palette is above the header, the drawer and the footer', viewports: ['desktop', 'mobile'], fn: async t => {
    await t.open(); if (t.data.cards.length) await t.openDrawer();
    await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    const cov = await t.page.evaluate(coveredShare, '.palette'); assert.equal(cov.ok, cov.total, 'palette is covered: ' + cov.bad.join(', '));
    const under = await t.page.evaluate(() => [[10, 10], [innerWidth - 10, 10], [innerWidth / 2, innerHeight - 6]].map(([x, y]) => document.elementFromPoint(x, y)?.className));
    assert.ok(under.every(c => /scrim|palette/.test(c)), 'modal backdrop does not cover header and footer: ' + under.join(' | '));
    await t.shot(`after-palette-${t.vpName}.png`);
    await t.page.keyboard.press('Escape'); await t.page.locator('.palette').waitFor({state: 'detached'});
  }},
  {name: 'rail slide-over is above its scrim and the drawer at 360px', viewports: ['mobile'], fn: async t => {
    await t.open(); if (t.data.cards.length) { await t.openDrawer(); await t.page.getByRole('button', {name: 'Close inspector'}).click(); }
    await t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click(); await t.page.waitForTimeout(300);
    const cov = await t.page.evaluate(coveredShare, '.rail'); assert.equal(cov.ok, cov.total, 'rail covered by ' + cov.bad.join(', '));
    const x = await t.page.evaluate(() => document.elementFromPoint(innerWidth - 6, 20)?.className); assert.match(x, /rail-scrim/, 'scrim does not cover the page behind the rail');
    const sw = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(sw <= 360);
    await t.shot('after-rail-open-mobile.png');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300);
    assert.equal(await t.page.evaluate(() => getComputedStyle(document.querySelector('.rail')).visibility), 'hidden', 'Escape did not close the rail');
  }},
  {name: 'drawer stays between the header and the footer when floating, and above content as a sheet', viewports: ['tablet', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer(); const r = await rects(t.page);
    assert.ok(r.drawer && r.foot, 'drawer and footer must both be visible');
    assert.ok(r.drawer.bottom <= r.foot.top + 1, `drawer bottom ${r.drawer.bottom} runs under the footer ${r.foot.top}`);
    if (t.vpName === 'tablet') assert.ok(r.drawer.top >= r.header.bottom - 1 || r.drawer.top >= (r.jobs ? r.jobs.bottom : r.header.bottom) - 1, 'drawer runs under the header');
    const cov = await t.page.evaluate(coveredShare, '.drawer'); assert.equal(cov.ok, cov.total, 'drawer covered by ' + cov.bad.join(', '));
    // The sheet makes the footer inert (SH-6), and inert elements are not hit-testable. Check the paint order without it.
    await t.page.evaluate(() => { document.querySelector('.foot').inert = false; });
    const foot = await t.page.evaluate(coveredShare, '.foot'); assert.ok(foot.ok >= foot.total - 1, 'footer is covered by ' + foot.bad.join(', '));
    await t.shot(`after-drawer-${t.vpName}.png`);
  }},
  {name: 'scrolled content never paints over the sticky header or footer (table header z-index)', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.page.setViewportSize({width: t.vp.width, height: 420}); await t.open(); await t.page.evaluate(() => scrollTo(0, 600)); await t.page.waitForTimeout(200);
    const r = await t.page.evaluate(() => {
      const top = document.elementFromPoint(innerWidth / 2, 4), bot = document.elementFromPoint(innerWidth / 2, innerHeight - 4);
      return {top: !!top?.closest('.chrome'), bot: !!bot?.closest('.foot'), y: scrollY};
    });
    assert.ok(r.y > 0, 'page did not scroll'); assert.ok(r.top, 'header is covered while scrolled'); assert.ok(r.bot, 'footer is covered while scrolled');
  }},
  {name: 'the document ends at the sticky footer: hidden text in clipped rows adds no phantom scroll space', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.page.setViewportSize({width: t.vp.width, height: 420}); await t.open(); await t.page.evaluate(() => scrollTo(0, 99999)); await t.page.waitForTimeout(200);
    const r = await t.page.evaluate(() => { const f = document.querySelector('.foot').getBoundingClientRect(); return {gap: innerHeight - f.bottom, doc: document.documentElement.scrollHeight, body: document.body.getBoundingClientRect().height, sy: scrollY}; });
    assert.ok(Math.abs(r.gap) <= 1, `footer is ${r.gap}px above the bottom of the viewport at maximum scroll (document ${r.doc}, body ${r.body})`);
    assert.ok(r.doc - Math.round(r.body) <= 1, `document is ${r.doc - r.body}px taller than the page body`);
  }},
  {name: 'many job chips and a 120 character project name do not break the header (mocked)', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const long = 'A very long project name that keeps going and going so that the picker and the header have to cope with it 1234567890';
    await fake(t.page).route(['GET /api/projects'], r => json(r, t.data.projects.map((p, i) => i === 0 ? {...p, name: long} : p)));
    // SH-1: a run on a card that is not loaded is not a job chip, so the strip is filled with live sessions.
    const at = new Date().toISOString();
    await fake(t.page).route(['GET /api/sessions'], r => json(r, Array.from({length: 14}, (_, i) => ({id: `ses-mock-${i}`, agent: 'worker', project: t.data.projectId, profile_id: 'general', goal: `Mocked live session with a rather long goal ${i}`, status: 'running', created_at: at, updated_at: at}))));
    await t.open(); await t.page.waitForFunction(() => document.querySelectorAll('.jobs .chip').length >= 14, null, {timeout: 12000});
    const m = await t.page.evaluate(() => ({sw: document.documentElement.scrollWidth, chrome: document.querySelector('.chrome').getBoundingClientRect().height, jobs: document.querySelector('.jobs').getBoundingClientRect().height, strip: (() => { const c = document.querySelector('.jobs .chips'); return {sw: c.scrollWidth, cw: c.clientWidth}; })()}));
    assert.ok(m.sw <= t.vp.width, `page overflows: ${m.sw}`); assert.ok(m.chrome < 230, `header grew to ${m.chrome}px`); assert.ok(m.jobs < 60, `job strip wrapped to ${m.jobs}px`); assert.ok(m.strip.sw > m.strip.cw, 'chips should scroll inside the strip');
    assertDisjoint(await rects(t.page));
    const pn = await t.page.evaluate(() => { const b = document.querySelector('.proj-now'), r = b.getBoundingClientRect(); return {right: r.right, w: r.width, over: b.scrollWidth > b.clientWidth + 1 && getComputedStyle(b.querySelector('.pn')).overflow !== 'hidden'}; }); assert.ok(pn.right <= t.vp.width, 'project display leaves the viewport'); assert.ok(pn.w <= 362, 'project display is wider than 360px: ' + pn.w); await t.shot(`after-long-names-${t.vpName}.png`);
    const c = await t.page.evaluate(coveredShare, '.chrome'); assert.ok(c.ok >= c.total - 1, 'chrome is covered by ' + c.bad.join(', '));
  }},
  {name: 'usage ring stays hit-testable and inside its panel (mocked session and usage)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const s = {id: 'ses-mock-1', agent: 'worker', project: t.data.projectId, profile_id: 'general', goal: 'Mocked session for the ring', status: 'running', created_at: new Date().toISOString(), updated_at: new Date().toISOString()};
    await fake(t.page).route(['GET /api/sessions'], r => json(r, [s]));
    await fake(t.page).route(['GET /api/usage'], r => json(r, {records: 3, input_tokens: 1000, output_tokens: 200, cache_read_tokens: 3000, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 10}));
    for (const u of ['transcript', 'injections']) await fake(t.page).route(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], r => json(r, []), {url: `**/api/sessions/ses-mock-1/${u}`});
    await t.open({view: 'sessions'});
    await t.page.locator('[data-session-row="ses-mock-1"] .rowbtn').click(); await t.page.locator('.ring').first().waitFor(); await t.page.waitForFunction(() => document.querySelector('.ring b')?.textContent !== 'n/a', null, {timeout: 8000});
    const r = await t.page.evaluate(() => { const ring = document.querySelector('.ring'), b = ring.querySelector('b'), rr = ring.getBoundingClientRect(), br = b.getBoundingClientRect();
      const top = document.elementFromPoint(br.left + br.width / 2, br.top + br.height / 2); return {inside: br.left >= rr.left && br.right <= rr.right, hit: top === b || ring.contains(top), text: b.textContent}; });
    assert.ok(r.inside && r.hit, JSON.stringify(r)); assert.equal(r.text, '75%');
    await t.shot(`after-ring-${t.vpName}.png`);
  }}
]);
