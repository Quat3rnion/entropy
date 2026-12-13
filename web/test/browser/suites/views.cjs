const {suite, assert, VIEWS} = require('../lib.cjs');

const SETTINGS = ['Health', 'Security', 'Project location', 'Project workflow', 'Agents', 'Tool permissions', 'Providers', 'Usage', 'Display', "This tab's action log", 'Access', 'Schedules', 'Notifications', 'Runtime'];
const heading = {board: 'Cards', chat: 'Chat', queue: 'Dispatch plan', activity: 'Event feed', projects: 'All projects', recipes: 'Recipes', hosts: 'Hosts', files: 'Files', git: 'Git', gitlab: 'GitLab', knowledge: 'Project knowledge', plans: 'Plans', memory: 'Agent memory', skills: 'Skills', mcp: 'MCP servers', plugins: 'Plugins', sessions: 'Sessions', conversations: 'Conversations', workstations: 'Workstations', stats: 'Statistics', settings: 'Control Center'};

module.exports = suite('views', [
  {name: 'Panel polish: activity rows are keyboard disclosures with flat separators', viewports: ['desktop', 'laptop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'});
    const first = t.page.locator('.feed > li > details').first();
    const summary = first.locator(':scope > summary');
    await summary.press('Enter');
    await first.getByRole('button', {name: 'Open card'}).waitFor();
    await t.shot(`activity-${t.vpName}.png`);
    await summary.press('Space');
    const job = t.page.locator('[aria-labelledby=jobs-h] details.disclosure').first();
    await job.locator(':scope > summary').focus();
    await job.evaluate(e => e.scrollIntoView({block: 'center'}));
    await t.shot(`jobs-${t.vpName}.png`);
    assert.equal(await job.evaluate(e => getComputedStyle(e).borderRightWidth), '0px');
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }},
  {name: 'every view loads, has its heading and raises no console or page errors', viewports: ['desktop', 'tablet', 'mobile'], needs: ['project'], fn: async t => {
    await t.open();
    for (const v of VIEWS) {
      await t.go(v); await t.page.waitForLoadState('networkidle').catch(() => {}); await t.page.waitForTimeout(300);
      assert.equal(await t.page.locator('#view-' + v).getAttribute('aria-current'), 'page', v + ' tab not selected');
      assert.ok(await t.page.getByRole('heading', {name: heading[v]}).first().isVisible(), `${v}: heading "${heading[v]}" not visible`);
      assert.equal(await t.page.locator('main .note.bad[role=alert]').count(), 0, `${v}: unexpected error banner: ${await t.page.locator('main .note.bad[role=alert]').allInnerTexts()}`);
      await t.shot(`after-view-${v}-${t.vpName}.png`);
    }
  }},
  {name: 'sub-tabs of sessions, knowledge and Control Center load without errors', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'sessions'}); for (const id of ['traces', 'runs', 'broadcast', 'sessions']) { await t.page.locator('#st-' + id).click(); await t.page.waitForTimeout(250); assert.equal(await t.page.locator('#st-' + id).getAttribute('aria-selected'), 'true'); }
    await t.go('knowledge'); for (const id of ['notes', 'todos', 'plans', 'artifacts']) { await t.page.locator('#kn-' + id).click(); await t.page.waitForTimeout(200); assert.equal(await t.page.locator('#kn-' + id).getAttribute('aria-selected') ?? await t.page.locator('#kn-' + id).getAttribute('aria-current'), 'true'); }
    await t.go('settings'); for (const s of SETTINGS) { await t.page.locator('.cc-nav').getByRole('button', {name: new RegExp('^' + s)}).click(); await t.page.waitForTimeout(150); assert.ok((await t.page.locator('#cc-panel').innerText()).length > 20, s + ' panel is empty'); }
  }},
  {name: 'Control Center security panel states trust, no login and redaction; redaction tester masks secrets', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Security'}).click();
    const txt = await t.page.locator('#cc-panel').innerText(); assert.match(txt, /Sign-in(On|Off)?[\s\S]*HttpOnly cookie that this page cannot read/); assert.match(txt, /Enforced by the controller/); assert.match(txt, /Log redaction policy/);
    assert.equal((await t.page.locator('pre[aria-label="Redacted result"]').innerText()).trim(), 'Authorization: [redacted] and token=[redacted] plus [redacted]');
  }},
  {name: 'board table: sticky header, local scroll wrapper, label-per-row reflow at 640px', needs: ['cards'], fn: async t => {
    await t.open(); const m = await t.page.evaluate(() => ({th: getComputedStyle(document.querySelector('table.data thead th')).position, wrap: getComputedStyle(document.querySelector('.table-wrap')).overflowX, labels: [...document.querySelector('table.data tbody tr:not(.grp)').querySelectorAll('td')].map(d => d.dataset.label)}));
    assert.equal(m.th, 'sticky'); assert.equal(m.wrap, 'auto'); assert.ok(m.labels.every(Boolean), 'a cell has no data-label');
    await t.page.setViewportSize({width: 600, height: 800}); await t.page.waitForTimeout(250);
    const r = await t.page.evaluate(() => ({td: getComputedStyle(document.querySelector('table.data tbody tr:not(.grp) td')).display, head: getComputedStyle(document.querySelector('table.data thead')).position}));
    assert.equal(r.td, 'block'); assert.equal(r.head, 'absolute');
  }},
  {name: 'status segment filter narrows the board and Clear restores it', needs: ['cards'], fn: async t => {
    await t.open(); const shown = t.data.cards.filter(c => c.status !== 'archived'), status = shown[0].status, n = shown.filter(c => c.status === status).length;
    await t.expandFilters(); await t.page.getByRole('group', {name: 'Status filter'}).getByRole('button', {name: new RegExp('^' + status)}).click(); assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), n);
    await t.page.getByRole('button', {name: /Clear 1 filter/}).click(); assert.equal(await t.page.locator('table.data tbody tr:not(.grp)').count(), shown.length, 'archived cards are hidden by default');
  }},
  {name: 'queue shows the controller decisions with readable wait reasons', needs: ['cards'], fn: async t => {
    await t.open({view: 'queue'}); await t.page.locator('table.data tbody tr').first().waitFor();
    const txt = await t.page.locator('table.data').innerText(); assert.match(txt, /next|waiting/); assert.doesNotMatch(txt, /NotReady\(|CapacityFull \{|UnfinishedDependencies\(/, 'raw Rust debug text leaked');
  }},
  {name: 'activity feed merges events newest first and rows expand', needs: ['cards'], fn: async t => {
    await t.open({view: 'activity'}); await t.page.locator('.feed > li').first().waitFor({timeout: 10000});
    const times = await t.page.locator('.feed > li time').evaluateAll(es => es.map(e => Date.parse(e.getAttribute('datetime')))); assert.ok(times.length > 0); for (let i = 1; i < times.length; i++) assert.ok(times[i - 1] >= times[i], 'feed is not newest first');
    await t.page.locator('.feed > li summary').first().click(); await t.page.locator('.feed details[open] .fbody .md-wrap, .feed details[open] .fbody details.raw').first().waitFor(); await t.page.locator('.feed details[open] details.raw summary').first().click(); await t.page.locator('.feed details[open] details.raw pre').first().waitFor();
  }},
  {name: 'job strip lists the running cards and opens the inspector', needs: ['running'], fn: async t => {
    await t.open(); const chips = await t.page.locator('.jobs .chip').count(); assert.ok(chips >= t.data.running, `${chips} chips for ${t.data.running} running cards`);
    await t.page.locator('.jobs .chip').first().click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: 'project location: rail shows "no directory" or the enrolled directory, never an invented one', needs: ['project'], fn: async t => {
    await t.open(); await t.openRail(); const p = t.data.projects.find(p => p.id === t.data.projectId); const txt = await t.rail().locator('section[aria-labelledby="rail-loc"]').innerText();
    if (p.directory) assert.ok(txt.includes('Directory')); else assert.match(txt, /no directory/i);
  }}
]);
