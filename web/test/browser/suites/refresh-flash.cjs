// Board and card drawer must not flash when the controller data refreshes (t_b6d47873).
// The board polls on a 5s cadence and replaces ui.board / ui.detail wholesale; with unchanged
// data the DOM must stay identical: no card node re-created, no loading/empty state even briefly,
// drawer scroll and focus survive, and a real change to ONE card updates only that card's node.
// The suite records every mutation (MutationObserver) inside the board panel, the goals panel and
// the drawer, plus element identity via data-flash-node tokens. Run against a scratch controller:
//   test/browser/scratch.sh  (read-only pass)  and  WITH_WRITES=1  (the WRITE test)
const {suite, assert, BASE} = require('../lib.cjs');

// Text that marks a loading, empty or unavailable state. Any of these appearing inside the watched
// surface during a poll window with unchanged data is a flash.
const FLASH_TEXT = [
  'loading board', 'loading card', 'loading review', 'loading best-of', 'loading goals',
  'loading artifacts', 'loading...', 'loading ', 'card unavailable', 'no cards yet',
  'no cards match', 'not measured', 'attempts unavailable', 'patch unavailable',
  'events unavailable', 'checks unavailable', 'could not be read', 'no worker reports'
];
// Exact-match phrases (whole inserted text), for states that are legitimate at rest but must not
// toggle in during a poll window.
const FLASH_EXACT = ['no cards', 'loading', 'unavailable'];

const api = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let json; try { json = JSON.parse(text); } catch { json = text; }
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return json;
};

// Install the watcher in the page. mode: 'kanban' tags .k-card nodes and their columns; 'list'
// tags table rows. canaryTitle: the row whose text contains it is also reported as canaryToken.
// drawer: also tag and watch the drawer sections, focus a stable drawer control and scroll it.
// Returns the tokens it created.
const install = (page, {mode, drawer, canaryTitle}) => page.evaluate(({mode, drawer, canaryTitle}) => {
  const rf = window.__rf = {
    start: performance.now(), destroyed: [], moved: [], events: [], focusLost: [], scrollDrift: [],
    scrollAt: null, capped: false
  };
  const now = () => Math.round(performance.now() - rf.start);
  const describe = el => {
    if (!el || el.nodeType !== 1) return String(el?.nodeName ?? el);
    const tag = el.tagName.toLowerCase();
    const cls = (typeof el.className === 'string' ? el.className : '').trim().split(/\s+/).slice(0, 3).join('.');
    const id = el.getAttribute('data-card') || el.getAttribute('data-section') || '';
    const text = (el.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 60);
    return `${tag}${cls ? '.' + cls : ''}${id ? '[' + id + ']' : ''}${text ? ' “' + text + '”' : ''}`;
  };
  const tokenOf = node => {
    let el = node && node.nodeType === 1 ? node : node?.parentElement;
    while (el && el !== document.body) { if (el.dataset && el.dataset.flashNode) return el.dataset.flashNode; el = el.parentElement; }
    return null;
  };
  const inTime = node => {
    let el = node && node.nodeType === 1 ? node : node?.parentElement;
    while (el && el !== document.body) { if (el.tagName === 'TIME') return true; el = el.parentElement; }
    return false;
  };
  const textOf = node => (node?.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 140);
  const record = ev => { if (rf.events.length < 900) rf.events.push(ev); else rf.capped = true; };

  // Tag the watched surface.
  const tokens = {cards: [], columns: [], rows: [], sections: [], canaryToken: null};
  if (mode === 'kanban') {
    document.querySelectorAll('.k-col[data-section]').forEach((el, i) => { el.dataset.flashNode = 'col:' + el.getAttribute('data-section'); tokens.columns.push(el.dataset.flashNode); });
    document.querySelectorAll('.k-card[data-card]').forEach(el => { el.dataset.flashNode = 'card:' + el.getAttribute('data-card'); tokens.cards.push(el.dataset.flashNode); });
  } else {
    document.querySelectorAll('table.data tbody tr').forEach((el, i) => {
      el.dataset.flashNode = 'row:' + i; tokens.rows.push(el.dataset.flashNode);
      if (canaryTitle && (el.textContent || '').includes(canaryTitle)) tokens.canaryToken = el.dataset.flashNode;
    });
  }
  if (drawer) {
    document.querySelectorAll('aside.drawer section').forEach((el, i) => { el.dataset.flashNode = 'sec:' + i; tokens.sections.push(el.dataset.flashNode); });
    const close = document.querySelector('aside.drawer button[aria-label="Close inspector"]');
    if (close) { close.dataset.flashFocus = '1'; close.focus(); }
  }

  const obs = new MutationObserver(records => {
    for (const rec of records) {
      if (rec.type === 'childList') {
        for (const n of rec.removedNodes) {
          const els = n.nodeType === 1 && n.hasAttribute('data-flash-node') ? [n] : n.nodeType === 1 ? [...n.querySelectorAll('[data-flash-node]')] : [];
          for (const el of els) {
            if (el.isConnected) rf.moved.push({t: now(), tok: el.dataset.flashNode, into: describe(el.parentElement)});
            else rf.destroyed.push({t: now(), tok: el.dataset.flashNode, desc: describe(el)});
          }
          record({t: now(), type: 'remove', owner: tokenOf(n), inTime: inTime(n), desc: describe(n)});
        }
        for (const n of rec.addedNodes) {
          record({t: now(), type: 'add', owner: tokenOf(n), inTime: inTime(n), desc: describe(n), text: n.nodeType === 1 ? textOf(n) : String(n.data ?? '').slice(0, 140)});
        }
      } else if (rec.type === 'attributes') {
        record({t: now(), type: 'attr', attr: rec.attributeName, old: (rec.oldValue ?? '').slice(0, 40), val: (rec.target.getAttribute?.(rec.attributeName) ?? '').slice(0, 40), owner: tokenOf(rec.target), inTime: inTime(rec.target)});
      } else if (rec.type === 'characterData') {
        record({t: now(), type: 'text', old: (rec.oldValue ?? '').slice(0, 60), val: (rec.target.data ?? '').slice(0, 60), owner: tokenOf(rec.target), inTime: inTime(rec.target)});
      }
    }
  });
  const watch = [];
  const board = document.querySelector('section.panel[aria-labelledby="board-h"]');
  if (board) { obs.observe(board, {subtree: true, childList: true, attributes: true, characterData: true, attributeOldValue: true, characterDataOldValue: true}); watch.push('board'); }
  const goals = document.querySelector('[data-goals]');
  if (goals) { obs.observe(goals, {subtree: true, childList: true, attributes: true, characterData: true, attributeOldValue: true, characterDataOldValue: true}); watch.push('goals'); }
  if (drawer) {
    const d = document.querySelector('aside.drawer');
    if (d) { obs.observe(d, {subtree: true, childList: true, attributes: true, characterData: true, attributeOldValue: true, characterDataOldValue: true}); watch.push('drawer'); }
  }
  rf.watched = watch;

  // Focus and scroll watches: sample every 250ms so a state that returns within one poll is caught.
  rf.timers = [];
  if (drawer) {
    rf.timers.push(setInterval(() => {
      const a = document.activeElement;
      const ok = a && a.hasAttribute && a.hasAttribute('data-flash-focus');
      if (!ok && rf.focusLost.length < 100) rf.focusLost.push({t: now(), active: a ? describe(a) : 'none'});
    }, 250));
    const d = document.querySelector('aside.drawer');
    if (d && d.scrollHeight - d.clientHeight >= 40) {
      rf.scrollAt = Math.min(120, d.scrollHeight - d.clientHeight);
      d.scrollTop = rf.scrollAt;
      rf.timers.push(setInterval(() => {
        if (Math.abs(d.scrollTop - rf.scrollAt) > 1 && rf.scrollDrift.length < 100) rf.scrollDrift.push({t: now(), top: d.scrollTop, want: rf.scrollAt});
      }, 250));
    }
  }
  return {tokens, watched: watch, scrollAt: rf.scrollAt, hasFocus: !!document.activeElement?.hasAttribute?.('data-flash-focus')};
}, {mode, drawer, canaryTitle: canaryTitle ?? null});

const stop = page => page.evaluate(() => {
  const rf = window.__rf;
  if (!rf) return null;
  (rf.timers ?? []).forEach(clearInterval);
  const out = {destroyed: rf.destroyed, moved: rf.moved, events: rf.events, focusLost: rf.focusLost, scrollDrift: rf.scrollDrift, scrollAt: rf.scrollAt, capped: rf.capped, watched: rf.watched, ms: Math.round(performance.now() - rf.start)};
  delete window.__rf;
  return out;
});

// Poll cadence proof: count GET /api/board requests from the moment the counter is installed
// (right before the watcher, after the settle wait).
const countPolls = page => {
  const state = {n: 0};
  page.on('request', r => {
    const u = new URL(r.url());
    if (r.method() === 'GET' && u.pathname === '/api/board') state.n++;
  });
  return state;
};

// Fail with the recorded evidence when the surface is not stable.
function assertStable(rf, {allowMoved = [], label}) {
  assert.ok(rf.watched?.includes('board'), `${label}: the board panel was not watched`);
  assert.ok(!rf.capped, `${label}: more than 900 mutations were recorded inside the watched surface during the window (a rewrite storm)`);
  assert.ok(rf.destroyed.length === 0, `${label}: ${rf.destroyed.length} watched node(s) re-created during polls:\n    ` + rf.destroyed.map(d => `${d.tok} (${d.desc})`).join('\n    '));
  const badMoves = rf.moved.filter(m => !allowMoved.includes(m.tok));
  assert.equal(badMoves.length, 0, `${label}: watched node(s) moved without a data change:\n    ` + badMoves.map(m => `${m.tok} -> ${m.into}`).join('\n    '));
  const hits = [];
  for (const ev of rf.events) {
    const text = ev.type === 'add' ? ev.text : ev.type === 'text' ? ev.val : ev.type === 'attr' && ev.attr === 'aria-busy' && ev.val === 'true' ? 'aria-busy' : '';
    if (!text) continue;
    const low = text.toLowerCase();
    if (FLASH_TEXT.some(p => low.includes(p))) hits.push({ev, why: `contains "${FLASH_TEXT.find(p => low.includes(p))}"`});
    else if (FLASH_EXACT.some(p => low.trim() === p)) hits.push({ev, why: `equals "${p}"`});
  }
  assert.equal(hits.length, 0, `${label}: loading/empty state appeared during a poll:\n    ` + hits.slice(0, 12).map(h => `${h.ev.t}ms ${h.ev.type} ${h.ev.desc ?? ''} ${h.ev.text ?? h.ev.val ?? ''} — ${h.why}`).join('\n    '));
}

// Open a card drawer and leave it on the named tab.
async function openDrawerOnTab(t, cardTitle, tab) {
  await t.openDrawer(cardTitle);
  const button = t.page.getByRole('tab', {name: new RegExp('^' + tab, 'i')}).first();
  if (await button.count() && await button.getAttribute('aria-selected') !== 'true') await button.click();
  await t.page.waitForTimeout(400);
}

// A drawer tab whose content overflows, so the scroll-survival check is not vacuous. The overview
// tab is the default; the others are tried in turn. The drawer must already be open. Returns the
// name of the tab left open.
async function drawerTabWithOverflow(t) {
  for (const tab of ['overview', 'activity', 'workflow']) {
    const button = t.page.getByRole('tab', {name: new RegExp('^' + tab, 'i')}).first();
    if (await button.count() && await button.getAttribute('aria-selected') !== 'true') await button.click();
    await t.page.waitForTimeout(400);
    const overflow = await t.page.evaluate(() => { const d = document.querySelector('aside.drawer'); return d ? d.scrollHeight - d.clientHeight : -1; });
    if (overflow >= 40) return tab;
  }
  throw new Error('the drawer content does not overflow on any tab, so the scroll check would be vacuous');
}

module.exports = suite('refresh-flash', [
  {name: 'refresh-flash: the kanban board and open drawer keep node identity, scroll and focus across polls with unchanged data', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    await t.open();
    // A stable card: never running (its live-run widgets poll on their own), any other status.
    const card = t.page.locator('.k-card:not([data-status="running"])').first();
    await card.waitFor({timeout: 15000});
    await card.click();
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    await drawer.waitFor();
    await t.page.waitForTimeout(6000); // let the initial loads and the first timed poll finish
    const tab = await drawerTabWithOverflow(t);
    console.log(`# refresh-flash: drawer observed on the "${tab}" tab`);
    const polls = countPolls(t.page);
    const installed = await install(t.page, {mode: 'kanban', drawer: true});
    assert.ok(installed.watched.includes('drawer'), 'the drawer was not watched');
    assert.ok(installed.scrollAt !== null, 'the drawer did not overflow on the ' + tab + ' tab');
    assert.ok(installed.hasFocus, 'the chosen focus element could not be focused');
    await t.shot('refresh-flash-kanban-before.png');
    // 22s in five frames: the board polls every 5s, so this spans at least four polls from any phase.
    for (let i = 0; i < 5; i++) { await t.page.waitForTimeout(i === 4 ? 6000 : 4000); await t.shot(`refresh-flash-kanban-frame-${i + 1}.png`); }
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window; the window proves nothing`);
    assertStable(rf, {label: 'kanban board + drawer'});
    assert.equal(rf.focusLost.length, 0, 'the focused element in the drawer lost focus during polls:\n    ' + rf.focusLost.slice(0, 6).map(f => `${f.t}ms activeElement=${f.active}`).join('\n    '));
    assert.equal(rf.scrollDrift.length, 0, 'the drawer scroll position drifted during polls:\n    ' + rf.scrollDrift.slice(0, 6).map(d => `${d.t}ms scrollTop=${d.top} (set to ${d.want})`).join('\n    '));
    await t.shot('refresh-flash-kanban-after.png');
  }},
  {name: 'refresh-flash: the list board keeps row identity across polls with unchanged data', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open();
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: false});
    await t.shot('refresh-flash-list-before.png');
    for (let i = 0; i < 5; i++) { await t.page.waitForTimeout(i === 4 ? 6000 : 4000); await t.shot(`refresh-flash-list-frame-${i + 1}.png`); }
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window; the window proves nothing`);
    assertStable(rf, {label: 'list board (mobile)'});
    await t.shot('refresh-flash-list-after.png');
  }},
  {name: 'WRITE refresh-flash: changing ONE card through the API updates only that card, on a poll with unchanged data for the rest', writes: true, needs: ['project'], fn: async t => {
    // Flat list, not the grouped default: a grouped board moves the row between status <tbody>s,
    // which is a correct update but hides whether other rows were touched.
    await t.ctx.addInitScript(() => {
      try { const k = 'entropy.operator.v2'; localStorage.setItem(k, JSON.stringify({...JSON.parse(localStorage.getItem(k) ?? '{}'), grouped: false})); } catch { /* keep defaults */ }
    });
    const title = `refresh-flash canary ${Date.now()}`;
    const card = await api('POST', `/projects/${t.data.projectId}/cards`, {title, body: 'A canary for the refresh-flash suite.', priority: 0});
    await t.open();
    const row = t.page.locator('table.data tbody tr', {hasText: title}).first();
    await row.waitFor({timeout: 15000});
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    const installed = await install(t.page, {mode: 'list', drawer: false, canaryTitle: 'refresh-flash canary'});
    const canaryRow = installed.tokens.canaryToken;
    assert.ok(canaryRow, 'the canary row was not found to tag it');
    await api('POST', `/cards/${card.id}/ready`);
    // Wait (up to 20s) until the next poll shows the new status in the canary row, then watch one
    // more full poll cycle so spillover onto other rows has time to appear.
    let seen = false;
    for (let i = 0; i < 40 && !seen; i++) {
      await t.page.waitForTimeout(500);
      seen = await t.page.evaluate(() => {
        const rows = [...document.querySelectorAll('table.data tbody tr')];
        const r = rows.find(r => (r.textContent || '').includes('refresh-flash canary'));
        return !!r?.querySelector('.badge[data-status="ready"]');
      });
    }
    assert.ok(seen, 'the controller change never reached the board row');
    // Two more full poll cycles after the change, so spillover onto other rows has time to appear.
    await t.page.waitForTimeout(12000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window; the window proves nothing`);
    assertStable(rf, {label: 'list board (one card changed)', allowMoved: [canaryRow]});
    const touched = rf.events.filter(ev => ev.owner && ev.owner !== canaryRow && !ev.inTime);
    assert.equal(touched.length, 0, 'a node other than the changed card was touched:\n    ' + touched.slice(0, 12).map(ev => `${ev.t}ms ${ev.type} owner=${ev.owner} ${ev.desc ?? ''} ${ev.attr ?? ''} ${ev.attr ? `${ev.old ?? ''}->${ev.val ?? ''}` : ''}`).join('\n    '));
    const own = rf.events.some(ev => ev.owner === canaryRow);
    assert.ok(own, 'the changed card produced no DOM update at all; the test proved nothing');
    await t.shot('refresh-flash-write-after.png');
  }},
  // ---- tightened probes: the surfaces and regimes the healthy local controller never shows ----
  {name: 'refresh-flash: the drawer Workflow tab (review reads follow every board refresh) stays stable across polls', needs: ['cards'], fn: async t => {
    const card = stableCard(t); await t.open(); await openDrawerOnTab(t, card.title, 'workflow');
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: true});
    for (let i = 0; i < 5; i++) await t.page.waitForTimeout(i === 4 ? 6000 : 4000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window`);
    assertStable(rf, {label: 'drawer workflow tab'});
    assert.equal(rf.focusLost.length, 0, 'the focused element in the drawer lost focus during polls');
  }},
  {name: 'refresh-flash: the drawer Workspace tab (5s environment poll) stays stable across polls', needs: ['cards'], fn: async t => {
    const card = stableCard(t); await t.open(); await openDrawerOnTab(t, card.title, 'workspace');
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: true});
    for (let i = 0; i < 5; i++) await t.page.waitForTimeout(i === 4 ? 6000 : 4000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window`);
    assertStable(rf, {label: 'drawer workspace tab'});
    assert.equal(rf.focusLost.length, 0, 'the focused element in the drawer lost focus during polls');
  }},
  {name: 'refresh-flash: a slow controller (600ms on every read) keeps the board and drawer stable across polls', needs: ['cards'], fn: async t => {
    const GLOB = '**/api/**';
    await t.page.route(GLOB, async route => {
      await new Promise(r => setTimeout(r, 600));
      await route.continue();
    });
    await t.open();
    await t.page.waitForTimeout(8000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: false});
    for (let i = 0; i < 5; i++) await t.page.waitForTimeout(i === 4 ? 6000 : 4000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 3, `only ${polls.n} board poll(s) reached the controller during the window`);
    assertStable(rf, {label: 'list board (slow controller)'});
  }},
  {name: 'refresh-flash: one failed board read must not blank the whole board', needs: ['cards'], allowErrors: true, fn: async t => {
    const GLOB = '**/api/board*'; let n = 0;
    await t.page.route(GLOB, async route => {
      n++;
      if (n % 3 === 0) return route.fulfill({status: 500, contentType: 'application/json', body: JSON.stringify({error: 'simulated controller hiccup'})});
      await route.continue();
    });
    await t.open();
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: false});
    for (let i = 0; i < 6; i++) await t.page.waitForTimeout(i === 5 ? 6000 : 4000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 4, `only ${polls.n} board poll(s) reached the controller during the window`);
    const blanks = rf.events.filter(ev => ev.type === 'add' && /loading board/i.test(ev.text ?? ''));
    assert.equal(blanks.length, 0, `a failed board read blanked the board to a loading state ${blanks.length} time(s): ` + blanks.map(b => `${b.t}ms ${b.desc}`).join('; '));
    assert.equal(rf.destroyed.length, 0, `a failed board read re-created board nodes:\n    ` + rf.destroyed.map(d => `${d.tok} (${d.desc})`).join('\n    '));
  }},
  {name: 'refresh-flash: one failed detail read must not blank the drawer section that already had a value', needs: ['cards'], allowErrors: true, fn: async t => {
    const card = stableCard(t);
    const GLOB = '**/api/cards/*/attempts'; let n = 0;
    await t.page.route(GLOB, async route => {
      n++;
      if (n % 3 === 0) return route.fulfill({status: 500, contentType: 'application/json', body: JSON.stringify({error: 'simulated controller hiccup'})});
      await route.continue();
    });
    await t.open(); await t.openDrawer(card.title);
    await t.page.waitForTimeout(6000);
    const polls = countPolls(t.page);
    await install(t.page, {mode: 'list', drawer: true});
    for (let i = 0; i < 6; i++) await t.page.waitForTimeout(i === 5 ? 6000 : 4000);
    const rf = await stop(t.page);
    assert.ok(polls.n >= 4, `only ${polls.n} board poll(s) reached the controller during the window`);
    const blanks = rf.events.filter(ev => ev.type === 'add' && /attempts unavailable/i.test(ev.text ?? ''));
    assert.equal(blanks.length, 0, `a failed detail read blanked the Attempts section to an unavailable state ${blanks.length} time(s): ` + blanks.map(b => `${b.t}ms ${b.desc}`).join('; '));
  }}
]);

// A card that is not running and not archived: stable data, and refreshMeta skips it.
function stableCard(t) {
  const card = t.data.cards.find(c => ['triage', 'draft', 'todo', 'ready', 'blocked', 'review', 'done'].includes(c.status) && c.status !== 'archived');
  if (!card) throw new Error('no stable card in the project');
  return card;
}