// 2.14: project context and tabs. Closing project A while its reads are still pending, then opening B, shows no A banner,
// error or inbox count. Two tabs that change different preferences keep both changes. The page title tells tabs apart.
// Read-only: every write is blocked; the delayed reads are fakes of GET routes only.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fake = target => controller(target, 'tabs-context');

module.exports = suite('tabs-context', [
  {name: 'tabs-context: a read for A that fails after A closed and B opened leaves no A banner or counts', viewports: ['desktop', 'mobile'], needs: ['project', 'multiproject'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const a = t.data.projectId, b = t.data.projects.find(p => p.id !== a).id;
    let release; const held = new Promise(r => (release = r));
    const forA = url => url.searchParams.get('project') === a;
    // A's inbox answers with one row after a delay; A's stalled list fails after the same delay.
    await fake(t.page).route({op: 'GET /api/interactions', when: forA}, async r => {
      await held;
      return json(r, [{id: 'intr-a', kind: 'question', project_id: a, card_id: null, session_id: null, state: 'pending', payload: {questions: []}}]);
    });
    await fake(t.page).route({op: 'GET /api/projects/{project}/stalled', params: {project: a}}, async r => {
      await held;
      return json(r, {error: 'stalled of A failed'}, 503);
    });
    const pending = t.page.waitForRequest(r => r.url().includes('/interactions?') && r.url().includes(encodeURIComponent(a)));
    await t.open({view: 'board'});
    await pending;
    await t.openRail();
    await t.page.getByRole('button', {name: 'Close project', exact: true}).click();
    await t.page.locator('[data-inbox-btn]').waitFor({state: 'detached'});
    await t.openRail();
    await t.rail().locator(`[data-project="${b}"]`).click();
    await t.page.locator('[data-inbox-btn]').waitFor();
    const done = t.page.waitForResponse(r => r.url().includes(`/projects/${a}/stalled`));
    release(); await done;
    await t.page.waitForTimeout(400);
    assert.equal(await t.page.locator('[data-inbox-count]').count(), 0, 'no inbox count of A in B');
    assert.equal(await t.page.getByText('stalled of A failed').count(), 0, 'no error of A in B');
    assert.equal(await t.page.locator('.fail-banner').count(), 0, 'no request failure banner');
    assert.match(await t.page.locator('[data-inbox-btn]').getAttribute('aria-label'), /Inbox(: 0 requests wait for you)?$/);
    assert.match(await t.page.title(), new RegExp(`^Board · .+ · Entropy$`));
    await t.shot(`tabs-context-b-${t.vpName}.png`);
  }},
  {name: 'tabs-context: two tabs changing different preferences keep both changes', needs: ['project'], noWaitRows: true, fn: async t => {
    await t.open({view: 'board'});
    const other = await t.ctx.newPage();
    await other.goto(t.page.url()); await other.locator('.topbar').waitFor();
    // Tab 1 changes the theme; tab 2 then folds a navigation group.
    await t.page.locator('[data-theme-switch]').getByRole('button', {name: 'Light'}).click();
    await other.waitForFunction(() => document.documentElement.dataset.theme === 'light', null, {timeout: 5000});
    await other.getByRole('button', {name: 'Automation', exact: true}).click();
    // The save runs under a Web Lock shared by the tabs, so it finishes after the click.
    await other.waitForFunction(() => JSON.parse(localStorage.getItem('entropy.operator.v2'))?.foldedGroups?.includes('automation'), null, {timeout: 5000}).catch(() => {});
    const stored = JSON.parse(await other.evaluate(() => localStorage.getItem('entropy.operator.v2')));
    assert.equal(stored.theme, 'light', 'tab 2 did not put back the dark theme');
    assert.ok(stored.foldedGroups.includes('automation'), 'tab 2 saved its folded group');
    // Tab 1 takes over the folded group, and keeps its own view.
    await t.page.waitForFunction(() => document.getElementById('rn-automation')?.hidden === true, null, {timeout: 5000});
    assert.equal(await t.page.evaluate(() => document.documentElement.dataset.theme), 'light');
    // The title is the same view and project in both tabs, and tells views apart when one changes.
    await t.go('chat');
    assert.match(await t.page.title(), /^Chat · .+ · Entropy$/);
    assert.match(await other.title(), /^Board · .+ · Entropy$/);
    assert.equal(new URL(other.url()).searchParams.get('view'), 'board', 'tab 2 stays on its own view');
    await other.close();
  }},
  {name: 'tabs-context: another tab switching the board mode does not switch this tab', needs: ['project'], boardMode: 'kanban', noWaitRows: true, fn: async t => {
    await t.open({view: 'board'});
    const other = await t.ctx.newPage();
    await other.goto(t.page.url()); await other.locator('.topbar').waitFor();
    await other.getByRole('button', {name: 'Graph', exact: true}).click();
    await other.getByRole('button', {name: 'Light'}).first().click();
    // The theme comes over, so the storage event arrived; the board mode stays Kanban.
    await t.page.waitForFunction(() => document.documentElement.dataset.theme === 'light', null, {timeout: 5000});
    assert.equal(await t.page.getByRole('button', {name: 'Kanban', exact: true}).getAttribute('aria-pressed'), 'true');
    assert.equal(JSON.parse(await t.page.evaluate(() => localStorage.getItem('entropy.operator.v2'))).boardMode, 'graph');
    await other.close();
  }},
  {name: 'tabs-context: the title names no project while the sign-in state cannot be read', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {error: 'auth state unavailable'}, 503));
    await t.open({view: 'board'});
    await t.page.waitForFunction(() => document.title !== 'Entropy', null, {timeout: 5000});
    assert.equal(await t.page.title(), 'Board · Entropy');
  }}
]);
