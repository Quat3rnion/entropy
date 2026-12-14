const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm786');
const {json} = require('./_shared.cjs');

module.exports = suite('m786', [
  {name: 'm786 board creates and manages a standing goal with loaded choices',
    viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
      const {projectId, cards} = t.data;
      const linked = cards[0];
      let goal;
      const detail = () => t.page.locator('[data-goal-detail]');
      const goals = t.page.locator('[data-goals]');
      await fake(t.page).route(['GET /api/projects/{project}/agents'], r => json(r, [{name: 'Release keeper'}]), {url: `**/api/projects/${projectId}/agents`});
      await fake(t.page).route(['GET /api/projects/{project}/goals', 'POST /api/projects/{project}/goals'], r => {
        const req = r.request();
        if (req.method() === 'GET') return json(r, goal ? [goal] : []);
        assert.equal(req.method(), 'POST');
        const body = req.postDataJSON();
        assert.equal(body.owner, 'Release keeper');
        assert.deepEqual(body.card_ids, [linked.id]);
        assert.deepEqual(body.criteria, ['Build passes', 'Review accepted']);
        goal = {...body, id: 'goal-m786', status: 'active',
          last_heartbeat: {started_at: '2026-12-03T08:00:00Z', ok: null, detail: null},
          schedule: {kind: body.kind, enabled: true, next_at: '2026-12-03T10:00:00Z'},
          notes: [], criteria: body.criteria.map((text, i) => ({text, id: i + 1, checked: false})),
          cards: [{id: linked.id, title: linked.title, status: linked.status}],
          spend: {known_usd: 0, priced_calls: 0, unpriced_calls: 0}};
        return json(r, goal, 201);
      }, {url: `**/api/projects/${projectId}/goals`});
      await fake(t.page).route(['PUT /api/goals/{id}'], r => {
        const req = r.request();
        assert.equal(req.method(), 'PUT');
        const body = req.postDataJSON();
        assert.equal(body.objective, 'Ship the demo and check logs.');
        goal.objective = body.objective;
        return json(r, goal);
      }, {url: '**/api/goals/goal-m786*'});
      await fake(t.page).route(['POST /api/goals/{id}/complete', 'POST /api/goals/{id}/pause', 'POST /api/goals/{id}/run'], r => {
        const req = r.request();
        assert.equal(req.method(), 'POST');
        switch (new URL(req.url()).pathname.split('/').at(-1)) {
          case 'pause': goal.schedule.enabled = false; break;
          case 'run':
            goal.last_heartbeat = {started_at: '2026-12-03T09:00:00Z', ok: true};
            goal.next_action = 'Check the release notes.';
            goal.notes.push({id: 'note-m786', author: goal.owner, source: 'agent', at: goal.last_heartbeat.started_at, text: 'Checked CI.'});
            goal.criteria[0] = {...goal.criteria[0], checked: true, evidence: 'CI passed.'};
            goal.spend = {known_usd: 0.25, priced_calls: 2, unpriced_calls: 0};
            return json(r, {ok: true});
          case 'complete': goal.status = 'completed'; break;
          default: throw new Error('unexpected goal action');
        }
        return json(r, goal);
      }, {url: '**/api/goals/goal-m786/*'});
      await t.open();
      await goals.getByText('No standing goals').waitFor();
      await goals.getByRole('button', {name: 'New goal'}).click();
      await goals.getByLabel('Goal title').fill('Release M86');
      await goals.getByLabel('Objective').fill('Ship the demo.');
      await goals.getByLabel('Success criteria (one per line)').fill('Build passes\nReview accepted');
      const owner = t.combo('Owner agent'), links = t.combo('Add linked cards');
      // A scroll after the list opened closes it by design (README), so the low combo is scrolled into view first and given a moment.
      await owner.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'})); await t.page.waitForTimeout(150);
      await owner.fill('keeper');
      await t.page.getByRole('option', {name: 'Release keeper'}).click();
      await links.scrollIntoViewIfNeeded();
      await links.fill(linked.title);
      await t.page.getByRole('option').filter({hasText: linked.title}).first().waitFor();
      await links.press('Enter');
      await goals.getByLabel('Spending limit (USD)').fill('2');
      await goals.getByRole('button', {name: 'Save goal'}).click();
      await detail().getByText('Ship the demo.', {exact: true}).waitFor();
      const pending = detail().getByText(/Heartbeat in progress .*not proof that its worker exited/);
      await pending.waitFor();
      await t.shot(`goal-pending-${t.vpName}.png`);
      await goals.getByText('2026-12-03 10:00:00Z', {exact: true}).waitFor();
      await detail().getByRole('button', {name: 'Edit goal'}).click();
      await goals.getByLabel('Objective').fill('Ship the demo and check logs.');
      await goals.getByRole('button', {name: 'Save goal'}).click();
      await detail().getByText('Ship the demo and check logs.', {exact: true}).waitFor();
      await detail().getByRole('button', {name: 'Pause heartbeats'}).click();
      await detail().getByRole('button', {name: 'Resume heartbeats'}).waitFor();
      await detail().getByRole('button', {name: 'Run heartbeat now'}).click();
      await detail().getByText('Checked CI.').waitFor();
      await pending.waitFor({state: 'hidden'});
      await detail().getByText('CI passed.').waitFor();
      await detail().getByRole('button', {name: linked.title, exact: true}).waitFor();
      await goals.getByText('Check the release notes.').waitFor();
      await goals.getByText('$0.25 / $2.00').waitFor();
      assert.equal(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
      await t.shot(`m786-goal-${t.vpName}.png`);
      await detail().getByRole('button', {name: 'Complete goal'}).click();
      assert.equal(goal.status, 'active');
      await detail().getByRole('button', {name: 'Confirm complete'}).click();
      await goals.getByText('Goal closed', {exact: true}).waitFor();
    }},
  {name: 'm786 board shows a missing goals endpoint honestly', needs: ['project'],
    allowResourceErrors: true, fn: async t => {
      await fake(t.page).route(['GET /api/projects/{project}/goals'], r => json(r, {error: 'not found'}, 404), {url: `**/api/projects/${t.data.projectId}/goals`});
      await t.open();
      await t.page.locator('[data-goals]').getByRole('status').getByText('This controller does not provide standing goals.').waitFor();
    }},
  {name: 'm786 viewer can read a budget-paused goal but cannot change it', needs: ['project'], fn: async t => {
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true,
      principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}}));
    await fake(t.page).route(['GET /api/projects/{project}/goals'], r => json(r, [{
      id: 'goal-paused', title: 'Budget pause', objective: 'Review the release.', owner: 'keeper',
      status: 'active', criteria: [{id: 1, text: 'Review accepted', checked: false}],
      notes: [], cards: [], schedule: {enabled: true, next_at: '2026-12-03T10:00:00Z'},
      limit_usd: 1, spend: {known_usd: 1, priced_calls: 1, unpriced_calls: 0},
      budget_pause: 'Goal limit reached.',
    }]), {url: `**/api/projects/${t.data.projectId}/goals`});
    await t.open();
    const goals = t.page.locator('[data-goals]');
    await goals.getByText('Paused by spending limit').waitFor();
    await goals.getByRole('button', {name: 'Budget pause'}).click();
    await goals.getByText('Goal limit reached.').waitFor();
    for (const name of ['New goal', 'Complete goal', 'Abandon goal', 'Run heartbeat now', 'Edit goal']) {
      assert.ok(await goals.getByRole('button', {name, exact: true}).isDisabled(), name);
    }
  }},
]);
