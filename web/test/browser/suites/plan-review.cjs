// Ultra-plan mode (card t_91ba88ec), slice 3: the plan review surface. The read-only tests drive
// the real scratch controller (empty state) and a mocked Viewer (route-hint gating plus a plan with
// every section filled). The WRITE test runs the full loop on the real controller: create + draft
// against a loopback OpenAI-compatible model, a successful edit, a stale-revision conflict that
// adopts the server copy, request revision, re-draft, reject, re-draft and approve.
const {suite, assert, BASE, getJson} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const http = require('node:http');

const MARKDOWN = '# Bridge rebuild plan\n\n## Steps\n- Inspect the deck\n- Replace the deck\n\n## Acceptance criteria\n- The deck carries the load rating\n';
const TITLE = 'Rebuild the bridge deck';
const iso = () => new Date().toISOString();

// A plan artifact shaped exactly like the controller's GET /api/projects/:id/plans rows.
const artifact = over => ({
  id: 'plan-fixture-1', project_id: 'prj-fixture', title: TITLE, source_prompt: 'Write a plan to rebuild the bridge deck.',
  markdown: MARKDOWN, revision: 'a1'.padEnd(64, '0'), state: 'ready_for_review',
  sections: {research_refs: ['https://example.invalid/deck-report'], stats: ['42 deck segments measured'], acceptance_criteria: ['The deck carries the load rating']},
  steps: [{id: 's1', title: 'Inspect the deck', description: 'Look for damage before replacing it.', deps: []}],
  provenance: [{card: 'card-fixture1', session: 'ses-fixture1', model: 'fixture:plan-model', outcome: 'completed', at: iso()}],
  review: null, cost_ceiling_usd: 0.5, spend: {known_usd: 0.01, priced_calls: 3, unpriced_calls: 0},
  created_at: iso(), updated_at: iso(), ...over
});

// Wait until the open plan's state pill reads `text` (the controller decides; the test never guesses).
const waitState = async (t, text) => {
  await t.page.waitForFunction(tx => {
    const pill = document.querySelector('[data-plan-detail] .pill');
    return !!pill && pill.textContent.trim() === tx;
  }, text, {timeout: 30000});
};

const openPlanRow = async t => {
  await t.page.getByRole('button', {name: new RegExp('^' + TITLE)}).first().click();
  await t.page.locator('[data-plan-detail]').waitFor();
};

module.exports = suite('plan-review', [
  {name: 'plans view with no project open: the NoProject panel shows and the rail does not repeat the Get started list', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'plans', project: ''});
    await t.page.getByRole('heading', {name: 'No project open'}).waitFor();
    assert.equal(await t.page.locator('nav.rail [data-readiness="card"]').count(), 0, 'the rail repeats the Get started list the main panel already shows');
    await t.shot('plans-noproject-desktop.png');
  }},
  {name: 'plans view: the honest empty state or the loaded list, with no horizontal overflow at desktop and mobile', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const existing = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/plans`);
    await t.open({view: 'plans'});
    await t.page.locator('[data-plan-list]').waitFor();
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
    if (!existing.length) {
      await t.page.getByRole('heading', {name: 'No plans'}).waitFor();
      assert.match(await t.page.locator('[data-plan-list] .empty').innerText(), /Create a plan/);
      await t.shot(`plans-empty-${t.vpName}.png`);
    } else {
      assert.equal(await t.page.locator('[data-plan-list] .rowbtn').count(), existing.length, 'the list must show exactly the controller plans');
      await t.shot(`plans-list-${t.vpName}.png`);
    }
  }},
  {name: 'plans view for a Viewer: the plan renders with its sections, steps, spend and provenance, and every plan action is disabled with the route-hint reason', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'plan-review');
    await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'u-viewer', name: 'viewer', role: 'viewer'}}));
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [artifact()]));
    await t.open({view: 'plans'});
    await openPlanRow(t);
    const detail = t.page.locator('[data-plan-detail]');
    const review = t.page.locator('[data-plan-review]');
    const text = await detail.innerText();
    assert.match(text, /Ready for review/);
    assert.match(text, /https:\/\/example\.invalid\/deck-report/, 'research references');
    assert.match(text, /42 deck segments measured/, 'stats');
    assert.match(text, /Inspect the deck/, 'steps render read-only');
    assert.match(text, /\$0\.50 per draft run\./, 'the cost ceiling');
    assert.match(text, /\$0\.01 across 3 calls\./, 'the recorded spend');
    assert.match(await review.innerText(), /Completed/, 'the recorded draft run');
    assert.match(await review.innerText(), /Your decision is recorded against revision/, 'the decision form states what it records');
    for (const name of ['Approve', 'Reject', 'Request revision']) {
      assert.ok(await review.getByRole('button', {name, exact: true}).isDisabled(), `${name} must be disabled for a Viewer`);
    }
    assert.ok(await review.locator('textarea').isDisabled(), 'the reason field must be disabled for a Viewer');
    assert.ok(await review.locator('[data-role-need]').count() >= 1, 'no reason shown for the disabled actions');
    assert.ok(await detail.getByRole('button', {name: 'Edit markdown'}).isDisabled(), 'Edit must be disabled for a Viewer');
    await t.page.getByRole('button', {name: 'New plan'}).click();
    const create = t.page.locator('[data-plan-new]');
    assert.ok(await create.getByRole('button', {name: 'Create and draft'}).isDisabled(), 'create must be disabled for a Viewer');
    assert.ok(await create.locator('[data-role-need]').count() >= 1, 'no reason shown for the disabled create');
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
    await t.shot(`plans-viewer-${t.vpName}.png`);
  }},
  {name: 'WRITE plans on the real controller: create and draft against a loopback model, edit, a stale-revision conflict adopts the server copy, request revision, re-draft, reject, re-draft and approve, with every decision recorded', writes: true, needs: ['project'], allowResourceErrors: true, fn: async t => {
    // A loopback OpenAI-compatible model, like the m107 fixture: every request gets one answer.
    let chatCalls = 0;
    const server = http.createServer((req, res) => {
      req.on('data', () => {});
      req.on('end', () => {
        if (req.method === 'POST') chatCalls++; // the chat completion path; model discovery is a GET
        res.setHeader('Content-Type', 'application/json');
        res.end(JSON.stringify({choices: [{message: {content: MARKDOWN}}], usage: {prompt_tokens: 1000, completion_tokens: 10}}));
      });
    });
    await new Promise(r => server.listen(0, '127.0.0.1', r));
    const port = server.address().port;
    let providerId = '';
    try {
      const pr = await fetch(BASE + 'api/providers', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({name: `plan-fixture-${Date.now()}`, kind: 'local', model: 'plan-model', endpoint: `http://127.0.0.1:${port}`, auth: {type: 'none'}, protocol: 'openai'})});
      if (!pr.ok) throw new Error('provider setup failed: ' + await pr.text());
      providerId = (await pr.json()).id;
      const api = async (method, path, body) => {
        const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
        const text = await r.text();
        if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
        return text ? JSON.parse(text) : null;
      };
      // Point the planner at this provider through a model route, so the draft is deterministic
      // even when an earlier suite left another usable provider on the scratch controller.
      await api('POST', '/model-routes', {key: 'planner', project_id: null, primary: {provider_id: providerId, model: 'plan-model'}, fallbacks: []});

      await t.open({view: 'plans'});
      // 1. Create and draft through the UI. The draft is one planner agent run on the controller.
      await t.page.getByRole('button', {name: 'New plan'}).click();
      const form = t.page.locator('[data-plan-new]');
      await form.getByRole('textbox', {name: 'Title'}).fill(TITLE);
      await form.getByRole('textbox', {name: 'Source prompt'}).fill('Write a plan to rebuild the bridge deck before winter.');
      await form.getByRole('button', {name: 'Create and draft'}).click();
      const detail = t.page.locator('[data-plan-detail]');
      await detail.waitFor();
      await t.page.getByText('Bridge rebuild plan').first().waitFor({timeout: 60000});
      await waitState(t, 'Ready for review');
      assert.ok(chatCalls >= 1, 'the planner model was never called');
      const text = await detail.innerText();
      assert.match(text, /No cost ceiling set\./, 'the plan was created without a ceiling');
      assert.match(text, /At least \$0\.00; 1 call unpriced/, 'the unpriced draft spend is stated honestly');
      await t.shot('plans-drafted-desktop.png');

      // 2. A successful edit carries the current revision and moves the plan on.
      await detail.getByRole('button', {name: 'Edit markdown'}).click();
      const editForm = t.page.locator('[data-plan-edit]');
      await editForm.waitFor();
      const mdBox = editForm.locator('textarea');
      await mdBox.fill((await mdBox.inputValue()) + '\n## Notes\n- Operator edit marker\n');
      await editForm.getByRole('button', {name: 'Save plan'}).click();
      await t.page.getByText('Operator edit marker').first().waitFor({timeout: 20000});
      assert.equal(await editForm.count(), 0, 'the edit form closes after a save');

      // 3. A stale save loses the revision race: another writer moves the plan on first.
      await detail.getByRole('button', {name: 'Edit markdown'}).click();
      await editForm.waitFor();
      await mdBox.fill((await mdBox.inputValue()) + '\n- Local edit that must lose\n');
      const rows = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/plans`);
      const mine = rows.find(p => p.title === TITLE);
      if (!mine) throw new Error('the created plan is not in the controller list');
      await api('POST', `/plans/${mine.id}/edit`, {markdown: mine.markdown + '\n## Server note\n- server side change marker\n', revision: mine.revision});
      await editForm.getByRole('button', {name: 'Save plan'}).click();
      await t.page.locator('[data-plan-error]').waitFor({timeout: 20000});
      assert.match(await t.page.locator('[data-plan-error]').innerText(), /changed while you edited it[\s\S]*server copy is shown/);
      assert.equal(await editForm.count(), 0, 'a lost edit must close the form and show the server copy');
      await t.page.getByText('server side change marker').first().waitFor({timeout: 20000});
      assert.equal(await t.page.getByText('Local edit that must lose').count(), 0, 'the lost edit must not show');
      await t.shot('plans-conflict-desktop.png');

      // 4. Request revision needs a recorded reason; the decision is recorded with the reviewer.
      const review = t.page.locator('[data-plan-review]');
      await review.locator('textarea').fill('The winter load figures are missing from the deck report.');
      await review.getByRole('button', {name: 'Request revision'}).click();
      await waitState(t, 'Revision requested');
      assert.match(await review.innerText(), /Request revision[\s\S]*by operator[\s\S]*winter load figures/);
      assert.match(await review.innerText(), /the plan changed after this review|Reviewed revision/);
      await t.shot('plans-revision-requested-desktop.png');

      // 5. Re-draft, then reject with a reason.
      await detail.getByRole('button', {name: 'Draft again'}).click();
      await waitState(t, 'Ready for review');
      await review.locator('textarea').fill('Scope is wrong: the bridge must stay open during the work.');
      await review.getByRole('button', {name: 'Reject'}).click();
      await review.getByRole('button', {name: 'Confirm rejection'}).click();
      await waitState(t, 'Rejected');
      assert.match(await review.innerText(), /Reject[\s\S]*by operator[\s\S]*bridge must stay open/);
      await t.shot('plans-rejected-desktop.png');

      // 6. Re-draft and approve: the terminal state, with all three draft runs recorded.
      await detail.getByRole('button', {name: 'Draft again'}).click();
      await waitState(t, 'Ready for review');
      await review.getByRole('button', {name: 'Approve'}).click();
      await waitState(t, 'Approved');
      assert.match(await review.innerText(), /Approve[\s\S]*by operator/);
      assert.equal(await review.locator('ul.plain li').count(), 3, 'every draft run must be recorded');
      const editBtn = detail.getByRole('button', {name: 'Edit markdown'});
      assert.ok(await editBtn.isDisabled(), 'an approved plan cannot be edited');
      assert.match(await t.page.locator('#plan-lock').innerText(), /final/i);
      await t.shot('plans-approved-desktop.png');
    } finally {
      server.close();
      await fetch(BASE + 'api/model-routes/planner', {method: 'DELETE'}).catch(() => {});
      if (providerId) await fetch(BASE + `api/providers/${providerId}`, {method: 'DELETE'}).catch(() => {});
    }
  }}
]);