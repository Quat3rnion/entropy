// Project switcher in the left rail, and the navigation and layout audit (landmarks, headings, skip links, reading order,
// Back and Escape behaviour, duplicate controls, 360px). Project lists are MOCKED in the browser where more than one project is
// needed, so nothing is written to the controller.
const {suite, assert, VIEWS, coveredShare, rectOf} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'navigation');
const {json, rects, assertDisjoint} = require('./_shared.cjs');

const stamp = '2026-01-01T00:00:00Z';
const extra = [
  {id: 'prj-aaaaaaaa-1111-4111-8111-aaaaaaaaaaaa', name: 'Alpha service', created_at: stamp, directory: '/srv/checkouts/alpha-service', git_url: 'git@git.example:org/alpha.git', default_branch: 'main'},
  {id: 'prj-bbbbbbbb-2222-4222-8222-bbbbbbbbbbbb', name: 'Beta docs', created_at: stamp, directory: null, git_url: null, default_branch: null}
];
const mockProjects = (t, list = [...t.data.projects, ...extra]) => fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, list) : r.continue());
const switcher = t => t.page.getByRole('dialog', {name: 'Switch project'});
const openSwitcher = async t => { if (!(await switcher(t).count())) await t.page.locator('.proj-now').click(); await switcher(t).waitFor(); return switcher(t); };
const items = t => switcher(t).locator('.proj-item');
const search = t => switcher(t).getByRole('searchbox', {name: 'Search projects'});
const active = t => t.page.evaluate(() => { const e = document.activeElement; return e ? (e.dataset?.project || e.id || e.tagName) : ''; });
const urlProject = t => new URL(t.page.url()).searchParams.get('project');
const urlView = t => new URL(t.page.url()).searchParams.get('view');
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const firstCard = 'table.data tbody tr:not(.grp) .cell-title, .k-card';

module.exports = suite('navigation', [
  {name: 'Workspace shortcuts: a project switcher, saved favourites, recent views and collapsible groups', boardMode: 'kanban', viewports: ['desktop', 'laptop', 'mobile'], needs: ['cards'], fn: async t => {
    await mockProjects(t); await t.open();
    await t.shot(`workspace-${t.vpName}.png`);
    await t.page.locator('.proj-now').click();
    await t.shot(`projects-${t.vpName}.png`);
    const dialog = t.page.getByRole('dialog', {name: 'Switch project'});
    assert.ok(await dialog.isVisible());
    const field = dialog.getByRole('searchbox', {name: 'Search projects'});
    await field.fill('alpha');
    assert.equal(await dialog.locator('.proj-item').count(), 1);
    await field.press('Escape'); assert.equal(await field.inputValue(), '');
    await field.press('Escape'); await dialog.waitFor({state:'detached'});
    assert.ok(await t.page.locator('.proj-now').evaluate(el => el === document.activeElement));
    if (t.vp.width <= 760) {
      const nav = t.page.getByRole('navigation', {name: 'Quick navigation'});
      assert.deepEqual(await nav.getByRole('button').allInnerTexts(), ['Board','Chat','Activity','More']);
      for (const name of ['Chat', 'Activity', 'Board']) {
        await nav.getByRole('button', {name}).click();
        assert.equal(urlView(t), name.toLowerCase());
      }
    }
    await t.openRail();
    const work = t.rail().getByRole('button', {name: 'Work', exact: true});
    await work.press('Enter');
    assert.equal(await work.getAttribute('aria-expanded'), 'false');
    assert.ok(!await t.page.locator('#view-plans').isVisible());
    await work.press('Enter');
    await t.rail().getByRole('button', {name: 'Favourite Board'}).click();
    await t.page.locator('#view-plans').click();
    await t.page.reload(); await t.openRail();
    await t.rail().getByRole('button', {name: 'Favourite: Board'}).waitFor();
    await t.shot(`shortcuts-${t.vpName}.png`);
    await t.rail().getByRole('button', {name: 'Favourite: Board'}).click();
    await t.openRail(); await t.rail().getByRole('button', {name: 'Recent: Plans'}).waitFor();
    if (t.vp.width > 760) {
      const toggle = t.rail().getByRole('button', {name: 'Icons only'});
      await toggle.click();
      assert.ok((await t.rail().boundingBox()).width < 80);
      await t.shot(`icons-${t.vpName}.png`);
      await t.page.reload(); await t.rail().waitFor();
      assert.ok((await t.rail().boundingBox()).width < 80);
      await toggle.press('Enter');
      assert.ok((await t.rail().boundingBox()).width > 200);
    }
    await t.page.locator('#view-settings').click();
    if (t.vp.width <= 760) await t.page.locator('.rail').waitFor({state: 'hidden'});
    const search = t.page.getByRole('searchbox', {name: 'Search Control Center'});
    await search.fill('nothing matched');
    await t.page.getByText('No matching sections.').waitFor();
    await search.fill('tool perm');
    await t.shot(`settings-${t.vpName}.png`);
    await search.press('Enter');
    await t.page.locator('.cc-nav [aria-current=page]').filter({hasText: 'Tool permissions'}).waitFor();
    await noOverflow(t);
  }},
  // ================= Project switcher =================
  {name: 'rail switcher: lists every controller project with name, short id, directory or remote hint and exactly one Current marker', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await mockProjects(t); await t.open(); await openSwitcher(t); const rows = await items(t).evaluateAll(es => es.map(e => ({id: e.dataset.project, text: e.innerText.replace(/\s+/g, ' '), cur: e.getAttribute('aria-current')})));
    assert.equal(rows.length, t.data.projects.length + 2); assert.equal(rows.filter(r => r.cur === 'true').length, 1); const cur = rows.find(r => r.cur === 'true'); assert.equal(cur.id, t.data.projectId); assert.match(cur.text, /Current/);
    for (const p of [...t.data.projects, ...extra]) { const r = rows.find(x => x.id === p.id); assert.ok(r, 'missing ' + p.name); assert.ok(r.text.includes(p.name), 'name'); assert.ok(r.text.includes(p.id.replace(/^prj-/, '').slice(0, 8)), 'short id for ' + p.name); }
    assert.match(rows.find(r => r.id === extra[0].id).text, /alpha-service/); assert.match(rows.find(r => r.id === extra[0].id).text, /git\.example/); assert.match(rows.find(r => r.id === extra[1].id).text, /no directory/);
    assert.equal(rows.filter(r => r.id !== t.data.projectId && /Current/.test(r.text)).length, 0, 'Current marker on another project');
    assert.match(await switcher(t).locator('#rail-projects').innerText(), /Projects\s*\d+/i); await noOverflow(t); await t.shot(`sw-list-${t.vpName}.png`);
  }},
  {name: 'rail switcher: clicking a project updates its address, marker and header without duplicating the list', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await mockProjects(t); await t.open(); await openSwitcher(t); await items(t).filter({hasText: 'Alpha service'}).click(); await t.page.waitForTimeout(300);
    assert.equal(urlProject(t), extra[0].id); await openSwitcher(t); assert.equal(await items(t).filter({hasText: 'Alpha service'}).getAttribute('aria-current'), 'true'); assert.equal(await items(t).evaluateAll(es => es.filter(e => e.getAttribute('aria-current') === 'true').length), 1);
    assert.match(await t.page.locator('.proj-now').innerText(), /Alpha service/); assert.match(await t.page.locator('.proj-now').textContent(), /aaaaaaaa/, 'the short id is in the header display (hidden visually at 360px)');
    assert.equal(await t.page.getByRole('combobox', {name: 'Project', exact: true}).count(), 0, 'a project combobox is still in the header');
  }},
  {name: 'rail switcher: search filters by name, short id, directory and remote; shows a count, a no-match message and Clear', needs: ['project'], fn: async t => {
    await mockProjects(t); await t.open(); await openSwitcher(t); const s = search(t);
    await s.fill('alpha'); assert.deepEqual(await items(t).evaluateAll(es => es.map(e => e.dataset.project)), [extra[0].id]); assert.match(await switcher(t).locator('#rail-projects').innerText(), /1 of \d+/i);
    await s.fill('bbbbbbbb'); assert.deepEqual(await items(t).evaluateAll(es => es.map(e => e.dataset.project)), [extra[1].id]); await s.fill('/srv/checkouts'); assert.equal(await items(t).count(), 1);
    await s.fill('git.example org'); assert.equal(await items(t).count(), 1); await s.fill('zzz no such project'); assert.equal(await items(t).count(), 0);
    assert.match(await switcher(t).locator('#rail-project-list').innerText(), /No project matches "zzz no such project"/); await t.shot('sw-nomatch.png');
    await switcher(t).getByRole('button', {name: 'Clear the search'}).click(); assert.equal(await s.inputValue(), ''); assert.equal(await items(t).count(), t.data.projects.length + 2);
  }},
  {name: 'rail switcher keyboard: search, ArrowDown into the list, Arrow keys, Home, End, ArrowUp back to search, Enter opens, one tab stop', needs: ['project'], allowResourceErrors: true, fn: async t => {
    await mockProjects(t); await t.open(); await openSwitcher(t); const stops = await items(t).evaluateAll(es => es.filter(e => e.tabIndex === 0).map(e => e.dataset.project)); assert.deepEqual(stops, [t.data.projectId], 'the current project is the one tab stop');
    await search(t).focus(); await t.page.keyboard.press('ArrowDown'); assert.equal(await t.page.evaluate(() => document.activeElement.classList.contains('proj-item')), true); const first = await active(t);
    await t.page.keyboard.press('End'); const last = await active(t); assert.notEqual(last, first); await t.page.keyboard.press('ArrowUp'); assert.notEqual(await active(t), last); await t.page.keyboard.press('Home'); assert.equal(await active(t), first);
    await t.page.keyboard.press('ArrowUp'); assert.equal(await active(t), 'rail-project-search'); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('End'); const target = await active(t); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(250);
    assert.equal(urlProject(t), target); await openSwitcher(t); assert.equal(await items(t).filter({has: t.page.locator('.pi-cur')}).getAttribute('data-project'), target);
  }},
  {name: 'rail switcher: Enter in the search opens the first match; Escape clears the search before anything else closes', needs: ['project'], allowResourceErrors: true, fn: async t => {
    await mockProjects(t); await t.open(); await openSwitcher(t); const s = search(t); await s.fill('beta'); await t.page.keyboard.press('Escape'); assert.equal(await s.inputValue(), '', 'Escape did not clear the search'); assert.equal(await items(t).count(), t.data.projects.length + 2);
    await s.fill('beta'); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(250); assert.equal(urlProject(t), extra[1].id);
  }},
  {name: 'header project display opens the same searchable project list in a dialog', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    await mockProjects(t);
    await t.open(); const b = t.page.locator('.proj-now'); const p = t.data.projects.find(p => p.id === t.data.projectId); assert.ok((await b.innerText()).includes(p.name));
    assert.match(await b.getAttribute('aria-label'), /^Current project: .*Switch project/); assert.equal(await b.getAttribute('aria-haspopup'), 'dialog');
    await b.click(); const dlg = t.page.getByRole('dialog', {name: 'Switch project'}); await dlg.waitFor();
    assert.equal(await active(t), 'rail-project-search');
    assert.ok(await dlg.getByRole('list', {name: 'Projects'}).isVisible());
    assert.equal(await t.page.locator('#rail-project-list').count(), 1);
    const q = dlg.getByRole('searchbox'); await q.fill('Beta docs'); await q.press('Enter');
    await dlg.waitFor({state:'detached'}); assert.equal(urlProject(t), extra[1].id);
    assert.match(await b.innerText(), /Beta docs/);
  }},
  {name: 'rail switcher: the Projects panel lists projects and links to the Projects page, where create, enroll and clone sit (M7.36)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); const dlg = await openSwitcher(t); assert.equal(await dlg.locator('.proj-list').count(), 1);
    await dlg.locator('#rail-all-projects').click(); await t.openCreateForm(); const form = t.createForm();
    assert.deepEqual(await form.getByRole('group', {name: 'Project action'}).getByRole('button').allInnerTexts(), ['New', 'Import']); await noOverflow(t); await t.shot(`sw-create-${t.vpName}.png`);
  }},
  {name: 'rail switcher states: empty controller, failed read and loading are visible and keep the create actions (mocked)', allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, []) : r.continue()); await t.open({project: ''});
    await openSwitcher(t);
    assert.match(await switcher(t).innerText(), /The controller has no projects yet\. Choose All projects, then New or Import/); assert.equal(await switcher(t).locator('#rail-all-projects').count(), 1); assert.equal(await switcher(t).locator('.proj-list').count(), 0);
    await fake(t.page).unroute(['GET /api/projects']); await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, {error: 'database is locked'}, 500) : r.continue()); await t.open({project: ''});
    await openSwitcher(t);
    assert.match(await switcher(t).locator('.note.bad[role=alert]').innerText(), /Could not read projects from the controller: .*database is locked/); await t.shot('sw-error.png');
    await fake(t.page).unroute(['GET /api/projects']); let release; const gate = new Promise(r => { release = r; }); await fake(t.page).route(['GET /api/projects'], async r => { if (r.request().method() !== 'GET') return r.continue(); await gate; return r.continue(); });
    await t.page.goto(t.BASE); await t.page.locator('.topbar').waitFor(); await openSwitcher(t); assert.match(await switcher(t).innerText(), /Loading projects/); release();
  }},
  {name: 'rail switcher: long names and paths truncate inside the switcher, nothing overflows (mocked)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const long = 'A very long project name that keeps going and going so that the switcher has to cope 1234567890';
    await mockProjects(t, [{...t.data.projects[0], name: long, directory: '/srv/' + 'deep/'.repeat(20) + 'checkout', git_url: 'git@git.example:' + 'org/'.repeat(12) + 'repo.git'}, ...extra]); await t.open(); await openSwitcher(t);
    const m = await t.page.evaluate(() => { const it = document.querySelector('.proj-item'); return {item: it.scrollWidth - it.clientWidth}; }); assert.ok(m.item <= 1, JSON.stringify(m));
    await noOverflow(t); await t.shot(`sw-long-${t.vpName}.png`);
  }},
  {name: 'rail switcher: focus is visible on the search, on a project and on the header display', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await t.open(); const outline = () => t.page.evaluate(() => { const cs = getComputedStyle(document.activeElement); return {w: parseFloat(cs.outlineWidth), s: cs.outlineStyle, c: document.activeElement.className}; });
    await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab'); await t.page.locator('.proj-now').focus(); await t.page.keyboard.press('Shift+Tab'); await t.page.keyboard.press('Tab');
    let o = await outline(); assert.ok(o.w >= 2 && o.s !== 'none', 'header display: ' + JSON.stringify(o));
    await openSwitcher(t);
    await search(t).focus(); await t.page.keyboard.press('ArrowDown'); o = await outline(); assert.ok(o.w >= 2 && o.s !== 'none', 'project item: ' + JSON.stringify(o)); await t.shot('sw-focus.png');
  }},
  {name: 'slide-over rail (<= 760px): sits above its scrim, moves focus to the current view in its navigation, and Escape closes it and returns focus to More', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await t.open(); const menu = t.page.getByRole('navigation', {name: 'Quick navigation'}).getByRole('button', {name: 'More', exact: true}); await menu.click(); await t.page.waitForTimeout(450);
    assert.equal(await active(t), 'view-' + (urlView(t) || 'board'), 'focus did not move to the current view in the rail'); const cov = await t.page.evaluate(coveredShare, '.rail'); assert.ok(cov.ok >= cov.total - 1, 'rail covered by ' + cov.bad.join(', '));
    assert.equal(await t.page.evaluate(() => getComputedStyle(document.querySelector('.rail-scrim')).display !== 'none'), true); await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(300);
    assert.equal(await menu.getAttribute('aria-expanded'), 'false'); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('aria-label')), 'More', 'focus did not return to More');
  }},
  // ================= Navigation and layout audit =================
  {name: 'landmarks: one banner, one main, one footer, labelled navigation, unique landmark names, one h1 per view and both skip links', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); for (const v of VIEWS) {
      await t.go(v); await t.page.waitForTimeout(250);
      const m = await t.page.evaluate(() => { const lm = [...document.querySelectorAll('header, nav, main, aside, footer, [role=navigation], [role=main], [role=complementary], [role=banner], [role=contentinfo], [role=region]')];
        const role = e => e.getAttribute('role') ?? ({HEADER: 'banner', NAV: 'navigation', MAIN: 'main', ASIDE: 'complementary', FOOTER: 'contentinfo'})[e.tagName];
        const name = e => e.getAttribute('aria-label') ?? (e.getAttribute('aria-labelledby') ? document.getElementById(e.getAttribute('aria-labelledby'))?.innerText : '');
        return {all: lm.filter(e => !(e.tagName === 'HEADER' && e.closest('main, section, article, aside, nav'))).filter(e => !e.closest('main') || e.matches('main')).map(e => ({role: role(e), name: name(e)})), h1: [...document.querySelectorAll('main h1')].map(h => h.innerText.trim()), skipLinks: [...document.querySelectorAll('a.skip')].map(a => a.textContent)}; });
      const count = r => m.all.filter(x => x.role === r).length; assert.equal(count('banner'), 1, v + ': banner'); assert.equal(count('main'), 1, v + ': main'); assert.equal(count('contentinfo'), 1, v + ': footer');
      const named = m.all.filter(x => ['navigation', 'complementary', 'region'].includes(x.role)); for (const n of named) assert.ok(n.name, `${v}: unlabelled ${n.role}`);
      const keys = named.map(x => x.role + ':' + x.name); assert.equal(new Set(keys).size, keys.length, `${v}: duplicate landmark names ${keys}`); assert.equal(m.h1.length, 1, `${v}: expected one h1, got ${JSON.stringify(m.h1)}`); assert.deepEqual(m.skipLinks, ['Skip to content', 'Skip to projects']);
    }
  }},
  {name: 'headings: levels never jump by more than one inside the main area of every view (rendered Markdown excluded)', needs: ['project'], fn: async t => {
    await t.open(); for (const v of VIEWS) {
      await t.go(v); await t.page.waitForTimeout(300);
      const hs = await t.page.evaluate(() => [...document.querySelectorAll('main h1, main h2, main h3, main h4, main h5, main h6')].filter(h => !h.closest('.md') && getComputedStyle(h).display !== 'none').map(h => ({l: +h.tagName[1], t: h.innerText.trim().slice(0, 30)})));
      let prev = 0; for (const h of hs) { assert.ok(h.l <= prev + 1, `${v}: "${h.t}" is h${h.l} after h${prev}`); prev = h.l; }
    }
  }},
  {name: 'skip links: the first Tab stop skips to main, the second moves to the project search (and opens the rail on mobile)', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.page.keyboard.press('Tab'); assert.equal(await t.page.evaluate(() => document.activeElement.textContent), 'Skip to content'); await t.page.keyboard.press('Enter'); assert.equal(await t.page.evaluate(() => document.activeElement.id), 'main');
    await t.open(); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Tab'); assert.equal(await t.page.evaluate(() => document.activeElement.textContent), 'Skip to projects');
    const vis = await t.page.evaluate(rectOf, '.skip2'); assert.ok(vis && vis.top >= 0 && vis.right <= t.vp.width + 1, 'the skip link is not visible when focused'); await t.shot(`nav-skip-${t.vpName}.png`);
    await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(450); assert.equal(await active(t), 'rail-project-search');
  }},
  {name: 'reading order: banner, workspace rail, main, card inspector, footer follow each other, and the Tab order follows the same regions', viewports: ['desktop'], needs: ['project', 'cards'], fn: async t => {
    await t.open(); await t.openDrawer(); const order = await t.page.evaluate(() => { const q = s => document.querySelector(s); const els = [q('.topbar'), q('aside.rail'), q('main'), q('aside.drawer'), q('footer.foot')];
      return els.map((e, i) => i === 0 ? true : !!(els[i - 1].compareDocumentPosition(e) & Node.DOCUMENT_POSITION_FOLLOWING)); }); assert.deepEqual(order, [true, true, true, true, true]);
    const tabs = await t.page.evaluate(() => [...document.querySelectorAll('a, button, input, select, textarea, [tabindex="0"]')].filter(e => e.tabIndex >= 0 && !e.disabled && e.offsetParent !== null).map(e => e.matches('.skip') ? 'skip' : e.closest('header.topbar') ? 'header' : e.closest('.jobs') ? 'jobs' : e.closest('aside.rail') ? 'rail' : e.closest('main') ? 'main' : e.closest('aside.drawer') ? 'drawer' : e.closest('footer') ? 'footer' : 'other'));
    const seq = tabs.filter((x, i) => x !== tabs[i - 1]); const rank = ['skip', 'header', 'jobs', 'rail', 'main', 'drawer', 'footer']; const idx = seq.map(x => rank.indexOf(x)); assert.ok(idx.every(i => i >= 0), 'unknown region ' + seq); assert.deepEqual(idx, [...idx].sort((a, b) => a - b), 'tab order leaves the visual order: ' + seq);
  }},
  {name: 'Back and Forward move between views; the view is in the address and survives a reload', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); assert.equal(urlView(t), 'board'); await t.go('files'); await t.go('knowledge'); assert.equal(urlView(t), 'knowledge'); assert.equal(urlProject(t), t.data.projectId);
    await t.page.goBack(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#view-files').getAttribute('aria-current'), 'page'); assert.equal(urlView(t), 'files'); await t.page.goBack(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#view-board').getAttribute('aria-current'), 'page');
    await t.page.goForward(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#view-files').getAttribute('aria-current'), 'page'); await t.page.reload(); await t.page.locator('.topbar').waitFor(); await t.page.waitForTimeout(400); assert.equal(await t.page.locator('#view-files').getAttribute('aria-current'), 'page');
    assert.equal(urlProject(t), t.data.projectId, 'the project left the address');
  }},
  {name: 'switching project adds no history entry; Back still leaves the view, not the project', needs: ['project'], allowResourceErrors: true, fn: async t => {
    await mockProjects(t); await t.open(); await t.go('queue'); const before = await t.page.evaluate(() => history.length); await openSwitcher(t); await items(t).filter({hasText: 'Beta docs'}).click(); await t.page.waitForTimeout(250);
    assert.equal(await t.page.evaluate(() => history.length), before, 'a project switch pushed history'); assert.equal(urlProject(t), extra[1].id); await t.page.goBack(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#view-board').getAttribute('aria-current'), 'page'); assert.equal(urlProject(t), extra[1].id);
  }},
  {name: 'Escape closes one layer at a time: the project switcher or rail first (mobile), then the card inspector', viewports: ['mobile'], needs: ['project', 'cards'], fn: async t => {
    await t.open(); await t.page.locator(firstCard).first().click(); const drawer = t.page.getByRole('complementary', {name: 'Card inspector'}); await drawer.waitFor();
    await t.page.evaluate(() => document.querySelector('.skip2').click()); await t.page.waitForTimeout(300); assert.equal(await active(t), 'rail-project-search');
    await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(250); assert.equal(await switcher(t).count(), 0, 'project switcher still open'); assert.ok(await drawer.isVisible(), 'Escape closed the drawer with the switcher');
    await t.page.keyboard.press('Escape'); await drawer.waitFor({state: 'detached'});
  }},
  {name: 'Escape in the command palette closes only the palette', viewports: ['desktop'], needs: ['project', 'cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await t.page.keyboard.press('Control+k'); const pal = t.page.locator('.palette'); await pal.waitFor(); await t.page.keyboard.press('Escape'); await pal.waitFor({state: 'detached'});
    assert.ok(await t.page.getByRole('complementary', {name: 'Card inspector'}).isVisible(), 'the drawer closed with the palette');
  }},
  {name: 'no duplicate controls: every visible button and link in the header and rail has a distinct name, and project switching has one list', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openRail(); const names = await t.page.evaluate(() => { const out = []; for (const e of document.querySelectorAll('.topbar button, .topbar a, aside.rail button:not(.proj-item):not(.rail-item), aside.rail a')) { const cs = getComputedStyle(e), r = e.getBoundingClientRect(); if (cs.display === 'none' || cs.visibility === 'hidden' || !r.width) continue; out.push((e.getAttribute('aria-label') || e.textContent).trim().replace(/\s+/g, ' ')); } return out; });
    const dup = names.filter((n, i) => names.indexOf(n) !== i); assert.deepEqual(dup, [], 'duplicate control names: ' + dup);
    assert.equal(await t.page.locator('.topbar select, .topbar [role=combobox]').count(), 0, 'a second project picker in the header');
  }},
  {name: 'every view, with the rail list and the drawer, has no horizontal overflow at 360px', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await mockProjects(t); await t.open(); for (const v of VIEWS) { await t.go(v); await t.page.waitForTimeout(250); await noOverflow(t); }
    await t.openRail(); await noOverflow(t); await t.page.keyboard.press('Escape'); await t.go('board'); await t.page.waitForTimeout(200);
    if (t.data.cards.length) { await t.page.locator(firstCard).first().click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor(); await noOverflow(t); await t.shot('nav-drawer-mobile.png'); }
  }},
  {name: 'board: New card shares the layout row; search and board follow, with Sections beneath the kanban', boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    await t.open(); const o = await t.page.evaluate(() => { const y = s => document.querySelector(s)?.getBoundingClientRect().top ?? null; return {nc: y('[aria-controls=new-card]'), layout: y('[aria-label="Board layout"]'), filter: y('#search'), board: y('.kanban'), sections: y('.board-foot')}; });
    assert.ok(o.nc !== null && Math.abs(o.nc - o.layout) < 2 && o.layout < o.filter && o.filter < o.board && o.board < o.sections, JSON.stringify(o));
    assert.equal(await t.page.getByRole('button', {name: 'New card', expanded: false}).count(), 1);
    if (!t.data.sections.length) assert.equal(await t.page.locator('.k-map').count(), 0, 'default status mappings are redundant');
    await t.expandFilters();
    await t.page.getByRole('checkbox', {name: /Show archived/}).check();
    await t.page.getByRole('button', {name: /^Filters/, expanded: true}).click();
    await t.page.getByRole('button', {name: /^Filters\s*1/}).waitFor();
    await t.page.getByRole('button', {name: 'Clear 1 filter'}).click();
    assert.equal(await t.page.locator('.k-card[data-status=archived]').count(), 0);
    await t.shot(`nav-board-${t.vpName}.png`);
  }},
  {name: 'no layout overlap: header, job strip, rail, drawer and footer stay disjoint with the new switcher', viewports: ['desktop', 'laptop', 'tablet'], needs: ['project', 'cards'], fn: async t => {
    await mockProjects(t); await t.open(); await t.openDrawer(); assertDisjoint(await rects(t.page)); await t.shot(`nav-layout-${t.vpName}.png`);
  }}
]);
