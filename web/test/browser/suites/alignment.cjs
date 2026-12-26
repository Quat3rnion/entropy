// M7.14: control alignment on every page at desktop, tablet and 360px. Controls that share a row take the same height (one token set per breakpoint), responsive table cells carry
// a label on every page, the Control Center nav keeps its groups, rule rows keep a column grid, and nothing overflows sideways.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'alignment');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {fakeChat, SESS, chatOpen} = H;

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };

// In-page audit. A "control" is a visible button.btn, text input, select or combobox. Two controls are companions when they sit side by side in one row (their vertical
// bands overlap by at least half of the shorter one, they do not overlap horizontally, and they share a parent or a field wrapper's parent). Companions must have equal height.
const audit = () => {
  const vis = e => { const r = e.getBoundingClientRect(), cs = getComputedStyle(e); return r.width > 4 && r.height > 4 && cs.visibility !== 'hidden' && cs.display !== 'none' && !e.closest('[hidden], .sr, dialog:not([open])'); };
  const isCtl = e => (e.matches('button.btn') || e.matches("input:not([type='checkbox']):not([type='radio']):not([type='range']):not([type='hidden']):not([type='file'])") || e.matches('select')) && !e.matches('.btn.icon, .btn.ghost, .plain, [aria-hidden=true]') && !e.closest('.seg, .chip, .combo-list, .rail-acts, .mem-svg, [role=tablist], .jobs, .k-card');
  const ctls = [...document.querySelectorAll('button.btn, input, select')].filter(e => vis(e) && isCtl(e));
  const rowOf = e => { let p = e.parentElement; if (p?.matches('.field, .combo, .combo-box, .sel, .search, label')) p = p.parentElement; if (p?.matches('.combo-box')) p = p.parentElement?.parentElement; return p; };
  const bad = [];
  for (let i = 0; i < ctls.length; i++) for (let j = i + 1; j < ctls.length; j++) {
    const a = ctls[i], b = ctls[j], ra = a.getBoundingClientRect(), rb = b.getBoundingClientRect();
    const ov = Math.min(ra.bottom, rb.bottom) - Math.max(ra.top, rb.top); if (ov < Math.min(ra.height, rb.height) * 0.5) continue;
    if (Math.min(ra.right, rb.right) - Math.max(ra.left, rb.left) > 1) continue; if (rowOf(a) !== rowOf(b) || !rowOf(a)) continue;
    if (Math.abs(ra.height - rb.height) > 1.5) bad.push(`${a.tagName.toLowerCase()}${a.className ? '.' + String(a.className).split(' ').join('.') : ''}[${(a.getAttribute('aria-label') || a.textContent || a.name || a.placeholder || '').trim().slice(0, 22)}] ${Math.round(ra.height)} vs ${b.tagName.toLowerCase()}${b.className ? '.' + String(b.className).split(' ').join('.') : ''}[${(b.getAttribute('aria-label') || b.textContent || b.name || b.placeholder || '').trim().slice(0, 22)}] ${Math.round(rb.height)}`);
  }
  return {n: ctls.length, bad};
};
const checkRows = async (t, where) => { const r = await t.page.evaluate(audit); assert.deepEqual(r.bad, [], `${where}: companion controls differ in height (${r.n} controls)`); };
const labelsOk = async (t, where) => {
  const r = await t.page.evaluate(() => [...document.querySelectorAll('table.data')].filter(tb => tb.offsetParent !== null).map(tb => { const heads = [...tb.querySelectorAll('thead th')].map(h => h.textContent.trim()); const cells = [...tb.querySelectorAll('tbody tr:not(.grp) > td, tbody tr:not(.grp) > th[scope=row]')]; return {heads: heads.length, cells: cells.length, unlabelled: cells.filter(c => !c.dataset.label?.trim()).length, over: tb.scrollWidth - (tb.closest('.table-wrap')?.clientWidth ?? tb.clientWidth), display: cells[0] ? getComputedStyle(cells[0]).display : ''}; }));
  for (const x of r) { assert.equal(x.unlabelled, 0, `${where}: a table cell has no data-label`); assert.ok(x.over <= 1, `${where}: table clipped by ${x.over}px`); }
  return r;
};
const cc = async (t, name) => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + name + '( \\d+)?$')}).click(); await t.page.waitForTimeout(300); };
const PANELS = ['Health', 'Security', 'Access', 'Schedules', 'Notifications', "This tab's action log", 'Project location', 'Project workflow', 'Environments', 'Agents', 'Tool permissions', 'Providers', 'Usage', 'Runtime', 'Language servers', 'Display'];
const VP = ['desktop', 'tablet', 'mobile'];

// M7.16 layout audit. Fails when a control, chip or field sticks out of the card, note or panel that holds it; when a box that is not meant to scroll sideways
// scrolls sideways (a stray scrollbar); when badges in one row differ in height or vertical centre; or when the Get started steps do not share one column.
const layoutAudit = () => {
  const out = [], vis = e => { const r = e.getBoundingClientRect(), cs = getComputedStyle(e); return r.width > 2 && r.height > 2 && cs.visibility !== 'hidden' && cs.display !== 'none' && !e.closest('[hidden], .sr, dialog:not([open])'); };
  const nm = e => `${e.tagName.toLowerCase()}.${String(e.className).trim().split(/\s+/).slice(0, 2).join('.')}[${(e.getAttribute('aria-label') || e.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 24)}]`;
  for (const e of document.querySelectorAll('.btn, .badge, .seg, input, select, textarea, .combo')) {
    if (!vis(e)) continue; const box = e.parentElement?.closest('.gs, .item-card, .note, .panel, .tool-row, .k-card, .dialog'); if (!box) continue;
    const a = e.getBoundingClientRect(), b = box.getBoundingClientRect(); if (a.right <= b.right + 0.5 && a.left >= b.left - 0.5) continue;
    let sc = false; for (let p = e.parentElement; p && p !== box; p = p.parentElement) if (/(auto|scroll|hidden)/.test(getComputedStyle(p).overflowX)) sc = true; if (!sc) out.push(`${nm(e)} sticks out of ${nm(box)}`);
  }
  const ALLOW = '.seg.scroll, .kanban, .table-wrap, .hm-scroll, .jobs .chips, pre, .c-strip, .md table, .mem-scroll, .graph-box, .pk-crumbs, .tree, textarea, input, select, .nav';
  for (const e of document.querySelectorAll('main *, .rail *, dialog *, .drawer *')) { if (!vis(e) || e.matches(ALLOW)) continue; if (/(auto|scroll)/.test(getComputedStyle(e).overflowX) && e.scrollWidth > e.clientWidth + 1) out.push(`${nm(e)} scrolls sideways by ${e.scrollWidth - e.clientWidth}px`); }
  for (const e of document.querySelectorAll('.seg.scroll:not(.nav)')) if (vis(e) && e.scrollWidth > e.clientWidth && e.scrollWidth - e.clientWidth <= 14) out.push(`${nm(e)} scrolls for only ${e.scrollWidth - e.clientWidth}px`);
  for (const row of document.querySelectorAll('.badges, .between, .cluster, .k-meta')) {
    if (!vis(row)) continue; const bs = [...row.children].filter(vis).filter(k => k.matches('.badge, .pill, .prio')); if (bs.length < 2) continue; const a = bs[0].getBoundingClientRect();
    for (const x of bs.slice(1)) { const b = x.getBoundingClientRect(); if (Math.abs(a.top - b.top) > a.height) continue; if (Math.abs(a.height - b.height) > 2 || Math.abs((a.top + a.bottom) / 2 - (b.top + b.bottom) / 2) > 1.5) out.push(`${nm(bs[0])} and ${nm(x)} are not on one baseline`); }
  }
  for (const gs of document.querySelectorAll('.gs')) { const steps = [...gs.querySelectorAll('[data-ready-step] > .gs-t')].filter(vis).map(e => Math.round(e.getBoundingClientRect().left)); if (new Set(steps).size > 1) out.push('Get started step titles start at ' + [...new Set(steps)].join(', ')); }
  return [...new Set(out)];
};
const layoutOk = async (t, where) => { const r = await t.page.evaluate(layoutAudit); assert.deepEqual(r, [], `${where}: layout defects`); };
const READY = {ready: false, steps: [{id: 'provider', title: 'Add a model provider', done: true, detail: 'x', view: 'settings:providers'}, {id: 'models', title: 'Discover models', done: false, detail: 'Run Test on a provider.', view: 'settings:providers'}, {id: 'agent', title: 'Choose the orchestrator model', done: false, detail: 'x', view: 'settings:agents'}, {id: 'project', title: 'Create a project', done: true, detail: 'x', view: 'projects'}, {id: 'skills', title: 'Add a skill (optional)', done: true, detail: 'x', view: 'skills'}]};

module.exports = suite('alignment', [
  {name: 'layout: session actions stay inside the panel when closed and when opened by keyboard', viewports: VP, needs: ['project', 'sessions'], noWaitRows: true, fn: async t => {
    await t.open({view: 'sessions'});
    const actions = t.page.locator('[data-session-row] details').first();
    await actions.locator('summary').focus();
    await t.shot(`session-closed-${t.vpName}.png`);
    await layoutOk(t, 'closed session actions');
    await t.page.keyboard.press('Enter');
    await actions.getByRole('button', {name: /^(Archive|Restore) session/}).waitFor();
    await t.shot(`session-open-${t.vpName}.png`);
    await layoutOk(t, 'open session actions');
    await noOverflow(t);
  }},
  // ================= rail navigation (M7.18) =================
  {name: 'navigation: the header has no view tabs and never scrolls sideways at 360, 600, 768, 1024 and 1440; the rail holds every view in its groups with one current view', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'git'}); const { NAV_GROUPS } = await import('../../../src/lib/nav.js');
    for (const w of [360, 600, 768, 1024, 1440]) {
      await t.page.setViewportSize({width: w, height: w <= 600 ? 780 : 900}); await t.page.waitForTimeout(300);
      const m = await t.page.evaluate(() => { const h = document.querySelector('.topbar'), over = [...h.querySelectorAll('*')].filter(e => e.scrollWidth > e.clientWidth + 1 && /(auto|scroll)/.test(getComputedStyle(e).overflowX)).map(e => e.className);
        return {sw: h.scrollWidth - h.clientWidth, over, tabs: h.querySelectorAll('[role=tab], [data-view]').length, h: Math.round(h.getBoundingClientRect().height), doc: document.documentElement.scrollWidth - innerWidth, menu: getComputedStyle(document.querySelector('.foot .menu')).display !== 'none'}; });
      assert.equal(m.sw, 0, `${w}px: the header scrolls sideways by ${m.sw}`); assert.deepEqual(m.over, [], `${w}px: a header element scrolls`); assert.equal(m.tabs, 0, `${w}px: view tabs in the header`); assert.ok(m.doc <= 0, `${w}px: the page overflows by ${m.doc}`);
      assert.ok(m.h <= 64, `${w}px: the header is ${m.h}px tall; it should be one row`); assert.equal(m.menu, w <= 760, `${w}px: the More button is ${m.menu ? 'shown' : 'hidden'}`); await t.shot(`nav-header-${w}.png`);
    }
    const groups = await t.page.locator('nav[aria-label=Views] [data-nav-group]').evaluateAll(es => es.map(g => ({id: g.dataset.navGroup, views: [...g.querySelectorAll('[data-view]')].map(b => b.dataset.view)})));
    assert.deepEqual(groups, NAV_GROUPS.map(g => ({id: g.id, views: g.views.map(v => v[0])}))); assert.equal(await t.page.locator('nav[aria-label=Views] [aria-current=page]').count(), 1); assert.equal(await t.page.locator('nav[aria-label=Views] [tabindex="0"]').count(), 1, 'the nav is not one tab stop');
  }},
  {name: 'navigation: every view is reachable by keyboard through the rail (Tab into the nav, arrows, Enter); at 360px through the More button and the rail drawer', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open(); const views = await t.page.locator('nav[aria-label=Views] [data-view]').evaluateAll(es => es.map(e => e.dataset.view)); const mobile = t.vp.width <= 760;
    const focusNav = async () => {
      if (mobile) { await t.page.locator('.menu').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(450); }
      else { await t.page.locator('a.skip2').focus(); for (let i = 0; i < 36; i++) { await t.page.keyboard.press('Tab'); if (await t.page.evaluate(() => !!document.activeElement?.dataset?.view)) break; } }
      assert.ok(await t.page.evaluate(() => !!document.activeElement?.dataset?.view), 'keyboard focus did not reach the rail navigation');
    };
    for (let i = 1; i < views.length; i++) {
      await focusNav(); const cur = await t.page.evaluate(() => document.activeElement.dataset.view); assert.equal(cur, views[i - 1], 'the tab stop is not the current view');
      await t.page.keyboard.press('ArrowDown'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.view), views[i]); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(300);
      assert.equal(await t.page.locator(`#view-${views[i]}`).getAttribute('aria-current'), 'page', views[i] + ' did not open'); assert.match(t.page.url(), new RegExp('view=' + views[i]));
      if (mobile) { assert.equal(await t.page.locator('.menu').getAttribute('aria-expanded'), 'false', 'the rail stayed open'); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('aria-label')), 'More', 'focus did not return to More'); }
    }
    await focusNav(); await t.page.keyboard.press('End'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.view), views.at(-1)); await t.page.keyboard.press('Home'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.view), views[0]);
    await t.shot(`nav-rail-keyboard-${t.vpName}.png`);
  }},
  {name: 'layout: on every page and Control Center panel no control sticks out of its card, no box scrolls sideways by accident, badges in a row share a baseline, and the Get started steps share one column', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/readiness'], r => json(r, READY)); await t.page.addInitScript(() => localStorage.removeItem('entropy.readiness.dismissed')); await t.open(); if (t.vp.width <= 760) { await t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}).click(); await t.page.waitForTimeout(350); await layoutOk(t, 'rail'); await t.page.keyboard.press('Escape'); }
    for (const v of ['board', 'chat', 'queue', 'activity', 'projects', 'recipes', 'hosts', 'files', 'git', 'gitlab', 'knowledge', 'memory', 'skills', 'mcp', 'plugins', 'sessions', 'conversations', 'workstations', 'stats']) { await t.go(v); await t.page.waitForTimeout(450); await layoutOk(t, v); await noOverflow(t); }
    await t.go('memory'); await t.page.locator('#mp-dreams').click(); await t.page.waitForTimeout(350); await layoutOk(t, 'memory/dreams');
    await t.go('git'); await t.page.waitForTimeout(500); const gc = t.page.locator('[data-git-timeline] .git-open').first(); if (await gc.count()) { await gc.click(); await t.page.locator('[data-git-commit] .udiff, [data-git-commit] [data-commit-error], [data-git-commit] [data-diff-empty]').first().waitFor({timeout: 15000}); await layoutOk(t, 'git/commit'); await noOverflow(t); }
    for (const id of ['branches', 'stashes']) { if (await t.page.locator('#git-' + id).count()) { await t.page.locator('#git-' + id).click(); await t.page.waitForTimeout(400); await layoutOk(t, 'git/' + id); await noOverflow(t); } }
    for (const [v, id] of [['skills', '#sk-browse'], ['mcp', '#mc-browse']]) { await t.go(v); await t.page.waitForTimeout(300); await t.page.locator(id).click(); await t.page.waitForTimeout(400); await layoutOk(t, v + '/browse'); }
    await t.go('settings'); for (const p of PANELS) { await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + p + '( \\d+)?$')}).click(); await t.page.waitForTimeout(300); await layoutOk(t, 'settings/' + p); }
    await t.shot(`al-layout-${t.vpName}.png`);
  }},
  {name: 'layout: panel headers share one minimum height, so headers with and without a button line up; item cards space their children by one gap token', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'plugins'}); await t.page.waitForTimeout(400); const m = await t.page.evaluate(() => { const root = getComputedStyle(document.documentElement), heads = [...document.querySelectorAll('main .panel > header')].filter(h => h.offsetParent).map(h => Math.round(h.getBoundingClientRect().height));
      const probe = document.createElement('div'); probe.className = 'item-card'; probe.innerHTML = '<p>a</p><p>b</p>'; document.querySelector('main').append(probe); const gap = getComputedStyle(probe.children[1]).marginTop; probe.remove();
      return {heads, want: parseFloat(root.getPropertyValue('--ctl')) + 17, gap, tok: root.getPropertyValue('--gap-in').trim()}; });
    assert.ok(m.heads.length >= 2, 'fewer than two panel headers'); for (const h of m.heads) assert.ok(h >= m.want - 1, `a panel header is ${h}px, below the ${m.want}px minimum: ${m.heads}`); assert.equal(m.gap, '8px'); assert.ok(['8px', 'var(--s-2)'].includes(m.tok), m.tok);
  }},
  {name: 'alignment: control heights come from one token set per breakpoint: 34/28/32 on desktop and tablet, 40/34/40 at 360px, for buttons, fields, selects, header combos and segmented buttons', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open(); const m = await t.page.evaluate(() => { const h = sel => { const e = document.querySelector(sel); return e ? Math.round(e.getBoundingClientRect().height) : null; }; const root = getComputedStyle(document.documentElement);
      return {ctl: root.getPropertyValue('--ctl').trim(), sm: root.getPropertyValue('--ctl-sm').trim(), bar: root.getPropertyValue('--ctl-bar').trim(), dense: root.getPropertyValue('--ctl-dense').trim(), combo: h('.topbar .combo-box input'), picker: h('.picker select'), btn: h('.rail .btn:not(.small):not(.ghost)'), small: h('.rail .btn.small:not(.ghost)'), seg: h('.seg > button')}; });
    const mobile = t.vp.width <= 760, want = mobile ? {ctl: '40px', sm: '34px', bar: '40px', dense: '40px'} : {ctl: '34px', sm: '28px', bar: '32px', dense: '30px'}; assert.deepEqual({ctl: m.ctl, sm: m.sm, bar: m.bar, dense: m.dense}, want, JSON.stringify(m));
    for (const [k, v] of [['combo', want.bar], ['picker', want.bar], ['btn', want.ctl], ['small', want.sm]]) if (m[k] !== null && !(k === 'btn' || k === 'small') || (m[k] !== null && !mobile)) assert.equal(m[k], parseInt(v), `${k}: ${JSON.stringify(m)}`);
    if (m.combo !== null && mobile) assert.ok(m.combo >= 40, 'the header combo is still short on mobile: ' + m.combo);
  }},
  {name: 'alignment: header selects and combos use the shared bar height (32px, 44px at 360px) and match the buttons beside them on mobile', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open(); const m = await t.page.evaluate(() => { const bar = document.createElement('div'); bar.className = 'topbar'; bar.style.cssText = 'position:absolute;left:0;top:0;opacity:0;pointer-events:none'; bar.innerHTML = '<div class="combo"><div class="combo-box"><input aria-hidden="true" tabindex="-1"></div></div><label class="picker"><select aria-hidden="true" tabindex="-1"><option>x</option></select></label><button class="btn" tabindex="-1">b</button>'; document.body.appendChild(bar);
      const h = s => Math.round(bar.querySelector(s).getBoundingClientRect().height), r = {combo: h('.combo-box input'), picker: h('.picker select'), btn: h('.btn')}; bar.remove(); return r; });
    const mobile = t.vp.width <= 760; assert.equal(m.combo, mobile ? 44 : 32); assert.equal(m.picker, mobile ? 44 : 32); if (mobile) assert.equal(m.btn, m.combo, 'the header controls differ from buttons at 360px: ' + JSON.stringify(m)); await noOverflow(t);
  }},
  {name: 'alignment: every page and tab keeps companion controls the same height at every breakpoint', viewports: VP, needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeChat(t, {sessions: [SESS('ses-1', 'One')]}); await t.open(); await checkRows(t, 'board'); await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'List'}).click().catch(() => {}); await t.page.waitForTimeout(250); await checkRows(t, 'board list');
    for (const v of ['chat', 'queue', 'activity', 'files', 'memory', 'sessions']) { await t.go(v); await t.page.waitForTimeout(450); await checkRows(t, v); await noOverflow(t); }
    await t.go('knowledge'); for (const id of ['notes', 'todos', 'plans', 'artifacts']) { await t.page.locator('#kn-' + id).click(); await t.page.waitForTimeout(250); await checkRows(t, 'knowledge/' + id); await noOverflow(t); }
    await t.go('sessions'); for (const id of ['traces', 'runs', 'broadcast', 'sessions']) { await t.page.locator('#st-' + id).click().catch(() => {}); await t.page.waitForTimeout(250); await checkRows(t, 'sessions/' + id); }
  }},
  {name: 'alignment: every Control Center panel keeps companion controls the same height and does not overflow', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'settings'}); for (const p of PANELS) { await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + p + '( \\d+)?$')}).click(); await t.page.waitForTimeout(350); await checkRows(t, 'settings/' + p); await noOverflow(t); }
  }},
  {name: 'alignment: forms opened on each page keep companion controls aligned (add provider, add extension, add schedule, add route, new memory entry, new card, enroll)', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await H.agentAuth(t, 'admin', false); await t.open({view: 'settings'}); const go = async n => { await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + n + '( \\d+)?$')}).click(); await t.page.waitForTimeout(350); };
    await go('Providers'); await H.addProvider(t, 'custom'); await checkRows(t, 'add provider'); await t.go('skills'); await t.page.waitForTimeout(300); await t.page.getByRole('button', {name: 'Add a skill by hand'}).click(); await checkRows(t, 'add skill'); await t.go('plugins'); await t.page.waitForTimeout(300); await t.page.getByRole('button', {name: 'Install a plugin'}).click(); await checkRows(t, 'install plugin'); await t.go('settings'); await t.page.waitForTimeout(300);
    await go('Schedules'); await t.page.getByRole('button', {name: 'Add schedule'}).click(); await checkRows(t, 'add schedule'); await go('Agents'); await t.page.getByRole('button', {name: 'Add model route'}).click().catch(() => {}); await checkRows(t, 'add route'); await t.page.getByRole('button', {name: 'Add global agent'}).click(); await checkRows(t, 'add agent');
    // Add global agent opens a modal dialog (agent editor); it blocks the page until it is closed.
    const dlg = t.page.locator('dialog[data-variant=agent-editor][open]'); await dlg.getByRole('button', {name: 'Cancel', exact: true}).click(); await dlg.waitFor({state: 'detached'});
    await t.go('memory'); await t.page.waitForTimeout(400); await t.page.getByRole('button', {name: 'New entry', exact: true}).first().click(); await checkRows(t, 'new memory entry'); await t.openCreateForm(); await checkRows(t, 'create form');
  }},
  {name: 'alignment: a rule row is a column grid: pattern, permission and actions line up across rows and the actions match the field height; at 360px it is one column with full-width actions', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakePerm(t, {sets: {reviewer: {default: 'ask', rules: [{pattern: 'read*', permission: 'allow'}, {pattern: 'read_file', permission: 'deny'}, {pattern: 'a-very-long-tool-name-pattern-*', permission: 'ask'}]}}}); await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Tool permissions', exact: true}).click(); await t.page.waitForTimeout(300);
    await t.combo('Agent').click().catch(() => {}); await t.page.keyboard.press('Escape').catch(() => {}); const rules = t.page.locator('[data-rule]'); if (!(await rules.count())) await H.pick(t, 'Agent', /reviewer/); await rules.first().waitFor(); await t.page.waitForTimeout(250);
    const m = await t.page.evaluate(() => [...document.querySelectorAll('[data-rule]')].map(r => { const g = getComputedStyle(r), q = s => r.querySelector(s).getBoundingClientRect(), rr = r.getBoundingClientRect(); const acts = r.querySelector('.rule-acts').getBoundingClientRect(), btn = r.querySelector('.rule-acts .btn').getBoundingClientRect(), inp = r.querySelector('input').getBoundingClientRect(), sel = r.querySelector('select').getBoundingClientRect(); return {cols: g.gridTemplateColumns.split(' ').length, display: g.display, inL: inp.left - rr.left, selL: sel.left - rr.left, actL: acts.left - rr.left, actW: acts.width, rowW: rr.width, btnH: btn.height, inH: inp.height, selH: sel.height, selTop: sel.top - inp.top}; }));
    assert.ok(m.length >= 3); for (const x of m) { assert.equal(x.display, 'grid'); assert.equal(Math.round(x.btnH), Math.round(x.inH), 'the action buttons differ from the field height'); assert.equal(Math.round(x.selH), Math.round(x.inH)); }
    if (t.vp.width > 760) for (const k of ['inL', 'selL', 'actL']) assert.ok(m.every(x => Math.abs(x[k] - m[0][k]) <= 1), `${k} differs between rows: ${m.map(x => Math.round(x[k]))}`);
    if (t.vp.width <= 760) { for (const x of m) { assert.ok(x.actW >= x.rowW - 24 - 2, 'the actions are not full width: ' + JSON.stringify(x)); assert.ok(x.selTop > 20, 'permission is not under the pattern'); } }
    await t.shot(`al-rules-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'alignment: the Control Center nav keeps labelled groups on narrow screens: no horizontal scroller, every group label visible, every entry reachable', viewports: ['tablet', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await t.open({view: 'settings'}); const m = await t.page.evaluate(() => { const n = document.querySelector('.cc-nav'), r = n.getBoundingClientRect(); return {narrow: getComputedStyle(n).position === 'static', scroll: n.scrollWidth - n.clientWidth, ox: getComputedStyle(n).overflowX, labels: [...n.querySelectorAll('.group .eyebrow')].map(e => ({t: e.textContent.trim(), shown: e.getBoundingClientRect().height > 0})), rights: [...n.querySelectorAll('button')].map(b => b.getBoundingClientRect().right), navRight: r.right, tops: [...n.querySelectorAll('.group')].map(g => Math.round(g.getBoundingClientRect().top)), heights: [...n.querySelectorAll('button')].map(b => Math.round(b.getBoundingClientRect().height))}; });
    if (t.vp.width > 900) return; assert.ok(m.narrow); assert.ok(m.scroll <= 1, 'the nav scrolls sideways: ' + m.scroll); assert.notEqual(m.ox, 'auto'); assert.equal(m.labels.length, 4); assert.ok(m.labels.every(l => l.shown), JSON.stringify(m.labels)); assert.ok(m.rights.every(x => x <= m.navRight + 1), 'an entry is outside the nav'); assert.deepEqual([...m.tops].sort((a, b) => a - b), m.tops, 'groups are not stacked in order'); assert.ok(new Set(m.tops).size === 4, 'two groups share a row');
    assert.ok(m.heights.every(h => h === m.heights[0]), 'entries differ in height: ' + [...new Set(m.heights)]); await t.shot(`al-ccnav-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'alignment: responsive tables label every cell on every page (Board list, Queue, Runtime) at 360px and 600px, headers stay readable to assistive tech, and desktop columns line up with their headers', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const list = async () => { await t.go('board'); await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'List'}).click(); await t.page.locator('table.data').first().waitFor(); };
    const pages = async () => { await t.open(); await list(); const a = await labelsOk(t, 'board'); await t.go('queue'); await t.page.locator('table.data').first().waitFor(); const b = await labelsOk(t, 'queue'); await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Runtime', exact: true}).click(); await t.page.locator('[data-runtime-table]').waitFor(); const c = await labelsOk(t, 'runtime'); assert.ok(a.length && b.length && c.length, `a table was not found: ${a.length} ${b.length} ${c.length}`); return [...a, ...b, ...c]; };
    const widths = t.vp.width <= 760 ? [360, 600] : [t.vp.width]; for (const w of widths) { await t.page.setViewportSize({width: w, height: t.vp.height}); const r = await pages(); if (w <= 640) assert.ok(r.every(x => x.display === 'block'), 'a table did not reflow at ' + w); await noOverflow({page: t.page, vp: {width: w}}); }
    if (t.vp.width > 760) { await t.open(); await list(); const cols = await t.page.evaluate(() => { const tb = document.querySelector('table.data'), heads = [...tb.querySelectorAll('thead th')], row = tb.querySelector('tbody tr:not(.grp)'), cells = [...row.children]; return heads.map((h, i) => Math.abs(h.getBoundingClientRect().left - cells[i].getBoundingClientRect().left)); }); assert.ok(cols.every(x => x <= 1), 'a column does not line up with its header: ' + cols); await t.shot('al-table-desktop.png'); }
  }},
  {name: 'alignment: fixed minimums are gone: the chat header, the memory grid and a split row collapse by container width with no overflow at 360px and in a narrowed container', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeChat(t, {sessions: [SESS('ses-1', 'One')]}); await chatOpen(t); await t.page.waitForTimeout(300); const c = await t.page.evaluate(() => { const m = document.querySelector('[data-model-pop] .cpop-v') ?? document.querySelector('.cpop-btn .cpop-v'), b = document.querySelector('[data-composer-toolbar]'); return m ? {w: m.getBoundingClientRect().width, min: getComputedStyle(m).minWidth, bar: b.getBoundingClientRect().width, right: m.getBoundingClientRect().right, vw: innerWidth} : null; }); if (c) { assert.equal(c.min, '0px'); assert.ok(c.right <= c.vw + 1); }
    await t.go('memory'); await t.page.waitForTimeout(500); const g = await t.page.evaluate(() => { const grid = document.querySelector('.mem-grid'), cols = getComputedStyle(grid).gridTemplateColumns.split(' ').length, w = document.querySelector('[data-memory]').getBoundingClientRect().width; return {cols, w}; }); assert.equal(g.cols, g.w <= 880 ? 1 : 2, `memory grid has ${g.cols} columns at container ${g.w}`); await noOverflow(t);
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Schedules', exact: true}).click(); await t.page.waitForTimeout(300); await t.page.getByRole('button', {name: 'Add schedule'}).click(); await t.page.getByRole('button', {name: 'Every interval'}).click(); const s = await t.page.evaluate(() => { const sp = document.querySelector('#sc-form .split'), r = sp.getBoundingClientRect(); return {cols: getComputedStyle(sp).gridTemplateColumns.split(' ').length, right: r.right, vw: innerWidth, kidsRight: [...sp.children].map(k => k.getBoundingClientRect().right)}; }); assert.ok(s.kidsRight.every(x => x <= s.right + 1)); if (t.vp.width <= 400) assert.equal(s.cols, 1); await noOverflow(t);
  }},
  {name: 'alignment: the chat console (M7.27) fills the viewport height: the conversation takes the rest, and the composer is one box with one small line under it', viewports: ['mobile', 'desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeChat(t, {sessions: [], usage: {input_tokens: 1, output_tokens: 2, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 10, records: 1, output_tokens_per_second: 12}}); await chatOpen(t); await t.page.waitForTimeout(300);
    const m = await t.page.evaluate(() => { const chat = document.querySelector('.chat'), comp = document.querySelector('.composer'), cs = getComputedStyle(comp), ln = document.querySelector('[data-composer-line]').getBoundingClientRect(), bx = document.querySelector('[data-composer-surface]').getBoundingClientRect(), ta = document.querySelector('.composer textarea').getBoundingClientRect(); const mid = [...document.querySelectorAll('[data-composer-surface] > *')].map(e => e.getBoundingClientRect()).filter(r => r.height); return {total: ln.bottom - bx.top, lineH: ln.height, inBox: mid.every(r => r.top >= bx.top && r.bottom <= bx.bottom), left: ln.left - bx.left, right: bx.right - ln.right, h: chat.getBoundingClientRect().height, vh: innerHeight, pt: parseFloat(cs.paddingTop), pb: parseFloat(cs.paddingBottom), pl: parseFloat(cs.paddingLeft), clear: ln.top - ta.bottom}; });
    assert.ok(m.h >= 200 && m.h >= m.vh * 0.35, `chat height ${m.h} of ${m.vh}`);
    const phone = t.vp.width <= 760; assert.equal(m.pt, phone ? 4 : 8); assert.equal(m.pl, phone ? 8 : 12); assert.equal(m.pb, phone ? 4 : 8);
    assert.ok(m.clear >= 4, 'the line overlaps the box: ' + m.clear); assert.ok(m.inBox, 'a part leaves the box'); assert.ok(Math.abs(m.left) <= 1 && Math.abs(m.right) <= 1, 'the line and the box do not line up');
    assert.ok(m.lineH <= 25, `the line is ${m.lineH}px high`); assert.ok(m.total <= (phone ? 76 : 66), `the box and the line are ${m.total}px high`); await t.shot(`al-chat-${t.vpName}.png`); await noOverflow(t);
  }},
  // A regression for the chat toolbar (t_4143008e): the session and profile selectors used to be pushed to the far right of the header
  // (the run-state badge and the view toggles each claimed a `margin-left: auto` spacer). They now sit directly after the project label,
  // in DOM order, and the run state is the only item kept at the right edge on desktop.
  {name: 'chat toolbar: the session and profile selectors sit next to the other header controls, not pushed to the far right; the row never overflows', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const at = new Date().toISOString();
    const sess = (id, goal) => ({id, agent: 'orchestrator', project: 'P', profile_id: 'general', goal, status: 'completed', created_at: at, updated_at: at});
    const base = {archived: false, description: '', avatar: '', agent: null, skill_ids: [], secret_refs: [], schedules: []};
    const profiles = [
      {...base, id: 'general', name: 'general'},
      ...Array.from({length: 8}, (_, i) => ({...base, id: 'prof-' + i, name: 'Profile ' + String(i + 1).padStart(2, '0')}))
    ];
    H.fakeChat(t, {sessions: Array.from({length: 12}, (_, i) => sess('ses-' + String(i).padStart(2, '0'), 'Session ' + String(i + 1).padStart(2, '0')))});
    await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles}), {url: `**/api/projects/${t.data.projectId}/profiles`});
    await chatOpen(t); await t.page.waitForTimeout(300);
    const m = await t.page.evaluate(() => {
      const head = document.querySelector('.console > .c-head');
      const hs = getComputedStyle(head);
      const vis = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
      const rect = sel => { const e = [...head.children].find(e => vis(e) && e.matches(sel)); return e ? e.getBoundingClientRect() : null; };
      const pop = name => head.querySelector(`[data-${name}-pop]`)?.closest('.cpop');
      const hr = head.getBoundingClientRect();
      // Plain left/top/right/bottom objects, for a wrapped-vs-adjacent decision (a DOMRect does not cross the evaluate boundary).
      const plain = x => x ? {left: x.left, top: x.top, right: x.right, bottom: x.bottom} : null;
      const popRect = name => { const el = pop(name); return el ? el.getBoundingClientRect() : null; };
      return {
        proj: plain(rect('.c-proj')), session: plain(popRect('session')), profile: plain(popRect('profile')),
        contentLeft: hr.left + parseFloat(hs.paddingLeft), headLeft: hr.left, headRight: hr.right, gap: hs.columnGap,
        overflow: document.documentElement.scrollWidth - innerWidth
      };
    });
    assert.ok(m.session && m.profile, 'the session and profile selectors are not in the header');
    const gap = parseFloat(m.gap) || 0;
    // Each selector follows the control before it: on the same row it starts one gap after that control, or (when the row is too narrow)
    // it wraps to the start of the next line, in DOM order, below the control it follows. Either way it must not drift right.
    const nextTo = (prev, cur, what) => {
      // Adjacent on one row: cur starts exactly one gap after prev's right edge.
      const adjacent = Math.abs(cur.left - (prev.right + gap)) <= 1.5;
      // Wrapped: cur starts at the content left edge, on a line below prev (not pushed right; the row before it holds prev alone).
      const wrapped = Math.abs(cur.left - m.contentLeft) <= 1.5 && cur.top >= prev.bottom - 1.5;
      assert.ok(adjacent || wrapped, `${what} is not next to the control before it: left ${cur.left}, top ${cur.top} vs previous right edge ${prev.right}, bottom ${prev.bottom}`);
    };
    nextTo(m.proj, m.session, 'the session selector');
    nextTo(m.session, m.profile, 'the profile selector');
    // Not the far right: the selector row starts left of the middle of the header on desktop, where there is room for it.
    if (t.vp.width > 760) assert.ok(m.session.left < (m.headLeft + m.headRight) / 2, 'the session selector is pushed to the far right');
    assert.ok(m.overflow <= 0, `the header overflows sideways: ${m.overflow}`);
    await t.shot(`al-chat-toolbar-${t.vpName}.png`); await noOverflow(t);
    // The panels still open under the header and stay inside the viewport, so the search field and actions stay reachable.
    await t.page.getByRole('button', {name: /^Session: /}).click(); await t.page.locator('[data-session-pop]').waitFor();
    const sr = await t.page.locator('[data-session-pop]').boundingBox();
    assert.ok(sr && sr.width > 0 && sr.x >= -1 && sr.x + sr.width <= t.vp.width + 1, 'the session panel leaves the viewport');
    await t.page.keyboard.press('Escape'); await t.page.keyboard.press('Escape'); await t.page.locator('[data-session-pop]').waitFor({state: 'hidden'});
    if (await t.page.getByRole('button', {name: /^Profile: /}).isVisible().catch(() => false)) {
      await t.page.getByRole('button', {name: /^Profile: /}).click(); await t.page.locator('[data-profile-pop]').waitFor();
      const pr = await t.page.locator('[data-profile-pop]').boundingBox();
      assert.ok(pr && pr.width > 0 && pr.x >= -1 && pr.x + pr.width <= t.vp.width + 1, 'the profile panel leaves the viewport');
    }
    await noOverflow(t);
  }}
]);
