// Pill tab rows (t_6310847e): the 8px WebKitGTK overlay-scrollbar room (GitHub issue #3) belongs only to a row that really scrolls.
// A row whose tabs fit keeps the track's symmetric 2px and stays vertically centered; the card inspector's wrapped drawer rows keep 2px.
const {suite, assert} = require('../lib.cjs');

module.exports = suite('pillnav', [
  {name: 'pillnav: a tab row that fits is vertically centered with no extra bottom gap', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'sessions'});
    const nav = t.page.getByRole('tablist', {name: 'Session tools'});
    await nav.waitFor();
    await t.shot('pillnav-fitting-desktop.png');
    const geo = await nav.evaluate(el => {
      const tabs = [...el.querySelectorAll('[role=tab]')];
      const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
      return {labels: tabs.map(b => b.textContent.trim()), top: tabs[0].getBoundingClientRect().top - r.top,
        bottom: r.bottom - tabs[tabs.length - 1].getBoundingClientRect().bottom,
        padTop: cs.paddingTop, padBottom: cs.paddingBottom, overflowing: el.classList.contains('overflowing'), scrolls: el.scrollWidth > el.clientWidth};
    });
    assert.deepEqual(geo.labels, ['Sessions', 'Traces', 'Runs', 'Broadcast'], 'this is the session tools nav');
    assert.ok(!geo.scrolls && !geo.overflowing, 'four short tabs fit, so the row does not scroll');
    assert.equal(geo.padTop, geo.padBottom, 'the track keeps its symmetric padding');
    assert.equal(geo.padBottom, '2px', 'a fitting row keeps the track padding, not the scrollbar room');
    assert.ok(Math.abs(geo.top - geo.bottom) <= 0.5, `the pills are centered: ${geo.top}px above, ${geo.bottom}px below`);
  }},
  {name: 'pillnav: a tab row narrowed until it scrolls keeps its scrollbar room and every label', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'sessions'});
    const nav = t.page.getByRole('tablist', {name: 'Session tools'});
    await nav.waitFor();
    // Narrow the window until the row really scrolls; font metrics decide, so the test never assumes a width. Four short tabs fit
    // even at 360px, so the stress widths below are what actually makes the row overflow.
    let scrolls = false;
    const diag = [];
    for (const w of [360, 320, 280, 260, 240]) {
      await t.page.setViewportSize({width: w, height: 900});
      await t.page.waitForTimeout(200);
      const m = await nav.evaluate(el => ({row: el.clientWidth + '/' + el.scrollWidth, main: el.closest('.main')?.clientWidth,
        stack: el.closest('.stack')?.clientWidth, doc: document.documentElement.scrollWidth, iw: innerWidth}));
      diag.push(`vw${w}: row ${m.row} main ${m.main} stack ${m.stack} doc ${m.doc}/${m.iw}`);
      scrolls = await nav.evaluate(el => el.scrollWidth > el.clientWidth);
      if (scrolls) break;
    }
    assert.ok(scrolls, 'the row overflows and scrolls at the narrowest width | ' + diag.join(' | '));
    await t.shot('pillnav-overflowing-narrow.png');
    const geo = await nav.evaluate(el => {
      const last = [...el.querySelectorAll('[role=tab]')].pop();
      el.scrollLeft = el.scrollWidth;
      const lr = el.getBoundingClientRect(), tr = last.getBoundingClientRect();
      return {overflowing: el.classList.contains('overflowing'), padBottom: getComputedStyle(el).paddingBottom,
        inside: tr.left >= lr.left - 0.5 && tr.right <= lr.right + 0.5 && tr.top >= lr.top - 0.5 && tr.bottom <= lr.bottom + 0.5};
    });
    assert.equal(geo.overflowing, true, 'the overflowing class marks a row that scrolls');
    assert.equal(geo.padBottom, '8px', 'the scrollbar room is reserved under the labels');
    assert.ok(geo.inside, 'the last label stays fully inside the track at the end of the scroll');
  }},
  {name: 'pillnav: the five card inspector tabs fit in one desktop row with 2px track padding and wrap as needed', needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer();
    const nav = t.page.getByRole('tablist', {name: 'Card detail'});
    await nav.waitFor();
    await t.shot('pillnav-drawer-desktop.png');
    const geo = await nav.evaluate(el => {
      const cs = getComputedStyle(el);
      return {padTop: cs.paddingTop, padBottom: cs.paddingBottom, wrap: cs.flexWrap,
        rows: new Set([...el.querySelectorAll('[role=tab]')].map(b => Math.round(b.getBoundingClientRect().top))).size};
    });
    assert.equal(geo.padTop, '2px', 'the drawer keeps the track padding');
    assert.equal(geo.padBottom, geo.padTop, 'the drawer track stays symmetric');
    assert.equal(geo.wrap, 'wrap', 'the drawer tabs wrap into rows');
    assert.equal(geo.rows, 1, 'the five primary groups fit in one row');
    await nav.getByRole('tab', {name: 'Activity'}).click();
    assert.equal(await t.page.getByRole('tablist', {name: 'Activity sections'}).getByRole('tab').count(), 3);
  }},
]);
