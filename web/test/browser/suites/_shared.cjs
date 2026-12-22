const {assert, rectOf, overlapArea, coveredShare} = require('../lib.cjs');

// The open listbox (portaled to <body>) must be opaque, on top of whatever is under it, inside the viewport
// and clear of the health footer.
async function assertListPlaced(page, label = 'list') {
  const info = await page.evaluate(() => {
    const l = document.querySelector('ul[role=listbox]'); if (!l) return null;
    const cs = getComputedStyle(l), r = l.getBoundingClientRect(), f = document.querySelector('.foot')?.getBoundingClientRect();
    const alpha = (cs.backgroundColor.match(/rgba?\(([^)]+)\)/)?.[1].split(',')[3]);
    return {parentIsBody: l.parentElement === document.body, position: cs.position, z: cs.zIndex, alpha: alpha === undefined ? 1 : Number(alpha),
      left: r.left, right: r.right, top: r.top, bottom: r.bottom, vw: innerWidth, vh: innerHeight, footTop: f ? f.top : innerHeight, items: l.querySelectorAll('li').length};
  });
  assert.ok(info, `${label}: no listbox is open`);
  assert.ok(info.parentIsBody, `${label}: listbox must be portaled to <body> (it sits inside a backdrop-filter stacking context otherwise)`);
  assert.equal(info.position, 'fixed', `${label}: position`);
  assert.equal(info.alpha, 1, `${label}: background must be opaque, alpha ${info.alpha}`);
  assert.ok(Number(info.z) >= 60, `${label}: z-index ${info.z} is below the popover layer`);
  assert.ok(info.left >= 0 && info.right <= info.vw + 0.5, `${label}: horizontally outside the viewport (${info.left}..${info.right} of ${info.vw})`);
  assert.ok(info.top >= 0 && info.bottom <= info.footTop + 1, `${label}: overlaps the footer or leaves the viewport (bottom ${info.bottom}, footer top ${info.footTop})`);
  assert.ok(info.items > 0, `${label}: empty floating rectangle`);
  const cov = await page.evaluate(coveredShare, 'ul[role=listbox]');
  assert.equal(cov.ok, cov.total, `${label}: ${cov.total - cov.ok}/${cov.total} sample points are covered by another layer: ${cov.bad.join(', ')}`);
  return info;
}

const rects = (page) => page.evaluate((rectOfSrc) => {
  const rectOf = new Function('return ' + rectOfSrc)();
  const out = {}; for (const [k, s] of Object.entries({header: '.topbar', jobs: '.jobs', rail: '.rail', drawer: '.drawer', foot: '.foot'})) out[k] = rectOf(s);
  return out;
}, rectOf.toString());

function assertDisjoint(r, names = ['header', 'jobs', 'rail', 'drawer', 'foot'], tol = 2) {
  for (let i = 0; i < names.length; i++) for (let j = i + 1; j < names.length; j++) {
    const a = r[names[i]], b = r[names[j]]; if (!a || !b) continue;
    const area = overlapArea(a, b);
    // Sub-pixel rounding of sticky offsets (a page scrolled by a fraction of a pixel) is not an overlap: both depths must exceed 1px.
    const w = Math.min(a.right, b.right) - Math.max(a.left, b.left), h = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
    assert.ok(area <= tol || w <= 1 || h <= 1, `${names[i]} and ${names[j]} overlap by ${Math.round(area)}px2: ${JSON.stringify(a)} vs ${JSON.stringify(b)}`);
  }
}

const fakeRun = (i, now = new Date().toISOString()) => ({id: `run-mock-${i}`, card_id: `card-mock-${i}`, attempt_id: `attempt-mock-${i}`, worker: `worker-with-a-rather-long-name-${i}`, state: 'active', terminal: null, last_heartbeat: now, failures: 0});
const {roles} = require('../../../../target/entropy-contracts/controller-route-hints.json');
const json = (route, body, status = 200) => {
  if (new URL(route.request().url()).pathname === '/api/auth/state' && body?.principal && !body.route_hints) {
    body = {...body, route_hints: roles[body.principal.role]?.hints ?? null};
  }
  return route.fulfill({status, contentType: 'application/json', body: JSON.stringify(body)});
};

// The Stats answer the project chip reads. totals.cost is the controller's Cost object
// (crates/harness/src/stats.rs); `total` is null when nothing was priced. `legacy: true`
// sends the old scalar that older controllers answered. Both group arrays are present.
const projectStats = ({cost = 0, requests = 0, unpriced_requests = 0, legacy = false} = {}) => ({
  totals: {
    cost: legacy ? cost : {input: null, output: null, cache_read: null, cache_write: null, reasoning: null, total: cost},
    requests, unpriced_requests, priced_requests: requests - unpriced_requests, api_equivalent_cost: null
  },
  by_model: [], by_provider: []
});

// What the controller answers for a card with no spend and no running attempt (read from a scratch controller, main a4a58af).
// Catch-all card fixtures answer these two typed reads with the real shapes.
const NO_SPEND = {spend: {known_usd: 0, priced_calls: 0, unpriced_calls: 0}, warning: false, paused: null, unsaved_child_edits: false, limits: {limit_usd: null}, paused_attempts_with_edits: 0, parent_remaining_usd: null, paused_children_with_edits: 0};
const emptyCardRead = route => route.op?.key === 'GET /api/cards/{id}/spending' ? json(route, NO_SPEND)
  : route.op?.key === 'GET /api/cards/{card}/run-stream' ? route.fulfill({status: 204, body: ''}) : null;

async function explanation(scope, label, text) {
  const button = scope.getByRole('button', {name: label, exact: true});
  await button.click();
  const note = scope.locator(`[id="${await button.getAttribute('aria-controls')}"]`);
  await note.waitFor();
  assert.match(await note.innerText(), text);
  await button.press('Escape');
  await note.waitFor({state: 'hidden'});
}

// Switch to the light theme through the palette, for a second screenshot of the same view.
async function light(t) {
  await t.page.evaluate(() => document.activeElement?.blur?.());
  await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
  await t.page.keyboard.type('Use light theme'); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => document.documentElement.dataset.theme === 'light');
}

module.exports = {light, assertListPlaced, rects, assertDisjoint, fakeRun, json, projectStats, explanation, NO_SPEND, emptyCardRead};
