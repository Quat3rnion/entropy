const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openSettings(t, {role = 'admin', settings = {}} = {}) {
  const fake = controller(t.page, 'run-budget');
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const state = {auto_triage: true, auto_review_profile: null, max_turns: 200, max_minutes: null, max_cost_usd: null, ...settings};
  const writes = [], reads = {count: 0};
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
    if (r.request().method() === 'GET') reads.count++;
    if (r.request().method() === 'PATCH') {
      const body = r.request().postDataJSON();
      writes.push(body);
      Object.assign(state, body);
    }
    return json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, ...state});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Run budget', exact: true});
  return {
    region, writes, reads,
    turns: region.getByRole('spinbutton', {name: 'Model turns'}),
    minutes: region.getByRole('spinbutton', {name: 'Minutes'}),
    cost: region.getByRole('spinbutton', {name: 'Cost (USD)'}),
    save: region.getByRole('button', {name: 'Save run budget'}),
  };
}

module.exports = suite('run-budget', [
  {name: 'run budget shows the 200 turn default and saves a time and cost limit', needs: ['project'], viewports: ['desktop', 'laptop', 'mobile'], fn: async t => {
    const {region, turns, minutes, cost, save, writes} = await openSettings(t);
    await turns.waitFor({timeout: 3000});
    assert.equal(await turns.inputValue(), '200');
    assert.equal(await minutes.inputValue(), '');
    assert.equal(await cost.inputValue(), '');
    assert.ok(await save.isDisabled());
    await region.getByRole('button', {name: 'About the run budget'}).waitFor();
    await turns.fill('0');
    assert.ok(await save.isDisabled());
    assert.equal(await turns.getAttribute('aria-invalid'), 'true');
    assert.match(await region.innerText(), /1 to 10,000/);
    await turns.fill('40');
    await minutes.fill('45');
    await cost.fill('1.005');
    assert.ok(await save.isDisabled());
    assert.equal(await cost.getAttribute('aria-invalid'), 'true');
    await region.getByRole('button', {name: 'Reset'}).click();
    assert.equal(await turns.inputValue(), '200');
    assert.equal(await cost.inputValue(), '');
    await turns.fill('40');
    await minutes.fill('45');
    await cost.fill('5.5');
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await save.scrollIntoViewIfNeeded();
    await t.shot(`run-budget-${t.vpName}.png`);
    assert.match(await region.innerText(), /Unsaved changes/);
    await save.click();
    await t.page.getByText(/Run budget saved\./).waitFor();
    await region.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes, [{max_turns: 40, max_minutes: 45, max_cost_usd: 5.5}]);
    assert.ok(await save.isDisabled());
    await minutes.fill('');
    await cost.fill('');
    await save.click();
    await t.page.getByText(/Run budget saved\./).first().waitFor();
    assert.deepEqual(writes[1], {max_turns: 40, max_minutes: null, max_cost_usd: null});
  }},
  {name: 'run budget keeps unsaved edits when the board polls again', needs: ['project'], fn: async t => {
    const {turns, minutes, reads} = await openSettings(t);
    await turns.waitFor({timeout: 3000});
    await turns.fill('77');
    await minutes.fill('12');
    const seen = reads.count;
    await t.page.waitForFunction(() => true);
    const deadline = Date.now() + 12000;
    while (reads.count <= seen && Date.now() < deadline) await t.page.waitForTimeout(250);
    assert.ok(reads.count > seen, 'the board did not poll the settings again');
    await t.page.waitForTimeout(300);
    assert.equal(await turns.inputValue(), '77');
    assert.equal(await minutes.inputValue(), '12');
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `run budget is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {turns, minutes, cost, save, writes} = await openSettings(t, {role, settings: {max_turns: 60, max_minutes: 30}});
      await turns.waitFor({timeout: 3000});
      assert.equal(await turns.inputValue(), '60');
      assert.equal(await minutes.inputValue(), '30');
      assert.ok(await turns.isDisabled() && await minutes.isDisabled() && await cost.isDisabled());
      assert.ok(await save.isDisabled());
      assert.deepEqual(writes, []);
    },
  })),
  {name: 'run budget says so when an older controller does not report it', needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'run-budget');
    await fake.route(['GET /api/projects/{project}/settings'], r => json(r, {
      project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null,
      auto_triage: true, auto_review_profile: null,
    }));
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Run budget', exact: true});
    await region.getByText(/did not report a run budget/).waitFor();
    assert.equal(await region.getByRole('spinbutton').count(), 0);
  }},
]);
