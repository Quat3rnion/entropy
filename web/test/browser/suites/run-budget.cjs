const {suite, assert, BASE, getJson} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openSettings(t, {role = 'admin', settings = {}, ignore = false} = {}) {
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
      if (!ignore) Object.assign(state, body);
    }
    return json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, ...state});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Run budget', exact: true});
  return {
    region, writes, reads, state,
    turns: region.getByRole('spinbutton', {name: 'Model turns'}),
    minutes: region.getByRole('spinbutton', {name: 'Minutes'}),
    cost: region.getByRole('spinbutton', {name: 'Cost (USD)'}),
    save: region.getByRole('button', {name: 'Save run budget'}),
  };
}

async function openCard(t, {role = 'operator', execution = {}, ignore = false} = {}) {
  const fake = controller(t.page, 'run-budget');
  const card = t.data.cards[0], writes = [];
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const row = {card_id: card.id, revision: 3, ...execution};
  await fake.route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
    if (r.request().method() === 'PUT') {
      const body = r.request().postDataJSON();
      writes.push(body);
      if (!ignore) Object.assign(row, body, {revision: row.revision + 1});
    }
    return json(r, row);
  });
  await t.open();
  await t.openDrawer(card.title);
  await t.advancedOptions();
  return {writes, mode: t.page.getByRole('combobox', {name: 'Card run budget'}), save: t.page.getByRole('button', {name: 'Save card run budget'})};
}

module.exports = suite('run-budget', [
  {name: 'WRITE unlimited project and card modes persist on the controller', writes: true, needs: ['cards'], fn: async t => {
    const card = t.data.cards[0];
    const settings = `${BASE}api/projects/${t.data.projectId}/settings`;
    const execution = `${BASE}api/cards/${card.id}/execution`;
    const initial = await getJson(settings);
    assert.equal(initial.unlimited_run_budget, false);
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Run budget', exact: true});
    await region.getByRole('checkbox', {name: 'Unlimited card runs'}).check();
    await region.getByRole('button', {name: 'Save run budget'}).click();
    await region.getByText('Saved', {exact: true}).waitFor();
    const updated = await getJson(settings);
    assert.equal(updated.unlimited_run_budget, true);
    assert.equal(updated.max_turns, initial.max_turns);
    await t.go('board');
    await t.openDrawer(card.title);
    await t.advancedOptions();
    const mode = t.page.getByRole('combobox', {name: 'Card run budget'});
    for (const [value, expected] of [['off', false], ['on', true], ['inherit', null]]) {
      await mode.selectOption(value);
      const response = t.page.waitForResponse(r => r.url() === execution && r.request().method() === 'PUT');
      await t.page.getByRole('button', {name: 'Save card run budget'}).click();
      assert.ok((await response).ok());
      assert.equal((await getJson(execution)).unlimited_run_budget, expected);
    }
  }},
  {name: 'older execution settings do not imply support for unlimited runs', needs: ['cards'], fn: async t => {
    const {mode} = await openCard(t);
    await t.page.locator('.drawer').getByText(/does not report support for unlimited/).waitFor();
    assert.equal(await mode.count(), 0);
  }},
  {name: 'a viewer cannot change the card budget', needs: ['cards'], fn: async t => {
    const {mode, save} = await openCard(t, {role: 'viewer', execution: {unlimited_run_budget: true}});
    assert.equal(await mode.inputValue(), 'on');
    assert.ok(await mode.isDisabled() && await save.isDisabled());
  }},
  {name: 'a card budget draft survives a poll and an unconfirmed save', needs: ['cards'], fn: async t => {
    const {mode, save} = await openCard(t, {execution: {unlimited_run_budget: false}, ignore: true});
    await mode.selectOption({label: 'Unlimited'});
    await t.page.waitForResponse(r => r.url().includes('/api/board?'), {timeout: 12000});
    assert.equal(await mode.inputValue(), 'on');
    await save.click();
    await t.page.locator('.drawer form').getByText(/did not confirm the card run budget/).waitFor();
    assert.ok(await save.isEnabled());
  }},
  {name: 'project budget ignores a success status without a matching echo', needs: ['project'], fn: async t => {
    const {region, save} = await openSettings(t, {settings: {unlimited_run_budget: false}, ignore: true});
    await region.getByRole('checkbox', {name: 'Unlimited card runs'}).check();
    await save.click();
    await region.getByText(/did not confirm the run budget/).waitFor();
    assert.ok(await save.isEnabled());
  }},
  {name: 'card run budget overrides preserve execution settings in both forms', needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
    const other = {model: 'fast', provider: 'local', skills: ['review'], tool_allow: ['read'], credential_scope: 'local',
      worktree: false, base_branch: 'main', plan_mode: false, planner_model: {route: 'plan'}, editor_model: {route: 'edit'},
      auto_run: true, auto_max_attempts: 5, max_turns: 88};
    const {writes, mode, save} = await openCard(t, {execution: {...other, unlimited_run_budget: null}});
    await t.page.locator('.drawer summary').filter({hasText: 'Advanced options'}).evaluate(el => el.scrollIntoView({block: 'start'}));
    await t.shot(`card-budget-${t.vpName}.png`);
    await mode.waitFor({timeout: 2000});
    assert.equal(await mode.inputValue(), 'inherit');
    await mode.press('ArrowDown');
    await mode.press('Tab');
    await save.press('Enter');
    const form = t.page.getByRole('form', {name: 'Card run budget'});
    await form.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes[0], {...other, revision: 3, unlimited_run_budget: true});
    await mode.selectOption({label: 'Use saved limits'});
    await save.click();
    await form.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes[1], {...other, revision: 4, unlimited_run_budget: false});
    await mode.selectOption({label: 'Inherit project'});
    await save.click();
    await form.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes[2], {...other, revision: 5, unlimited_run_budget: null});
    await t.inspect('Workspace');
    await t.page.locator('[data-override-worktree]').check();
    await t.page.locator('[data-override-save]').click();
    await t.page.locator('[data-override-form]').getByText('Saved.', {exact: true}).waitFor();
    assert.deepEqual(writes[3], {...other, worktree: true, revision: 6, unlimited_run_budget: null});
  }},
  {name: 'unlimited project runs keep saved limits for later', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, turns, minutes, cost, save, writes} = await openSettings(t, {settings: {
      unlimited_run_budget: false, max_turns: 77, max_minutes: 31, max_cost_usd: 4,
    }});
    const toggle = region.getByRole('checkbox', {name: 'Unlimited card runs'});
    await toggle.waitFor({timeout: 2000});
    await toggle.focus();
    await toggle.press('Space');
    assert.ok(await turns.isDisabled() && await minutes.isDisabled() && await cost.isDisabled());
    await toggle.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    await save.press('Enter');
    await region.getByText('Saved', {exact: true}).waitFor();
    await region.evaluate(el => el.scrollIntoView({block: 'center'}));
    await t.shot(`unlimited-project-${t.vpName}.png`);
    await toggle.uncheck();
    assert.equal(await turns.inputValue(), '77');
    assert.equal(await minutes.inputValue(), '31');
    assert.equal(await cost.inputValue(), '4');
    await save.click();
    await region.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes, [{unlimited_run_budget: true}, {unlimited_run_budget: false}]);
  }},
  {name: 'run budget shows the 200 turn default and saves a time and cost limit', needs: ['project'], viewports: ['desktop', 'laptop', 'mobile'], fn: async t => {
    const {region, turns, minutes, cost, save, writes} = await openSettings(t);
    await turns.waitFor({timeout: 3000});
    assert.equal(await turns.inputValue(), '200');
    await region.getByText(/does not report support for unlimited/).waitFor();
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
    assert.deepEqual(writes[1], {max_minutes: null, max_cost_usd: null});
  }},
  {name: 'a changed limit is saved alone, so it does not write over another limit that changed meanwhile', needs: ['project'], fn: async t => {
    const {region, turns, minutes, save, writes, state} = await openSettings(t, {settings: {unlimited_run_budget: false, max_minutes: 60}});
    await turns.fill('90'); state.max_minutes = 15; await save.click();
    await region.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(writes, [{max_turns: 90}]); assert.equal(state.max_minutes, 15); assert.equal(await minutes.inputValue(), '15');
  }},
  {name: 'run budget keeps unsaved edits when the board polls again', needs: ['project'], fn: async t => {
    const {turns, minutes, reads, region} = await openSettings(t, {settings: {unlimited_run_budget: false}});
    await turns.waitFor({timeout: 3000});
    await turns.fill('77');
    await minutes.fill('12');
    const toggle = region.getByRole('checkbox', {name: 'Unlimited card runs'});
    await toggle.check();
    const seen = reads.count;
    await t.page.waitForFunction(() => true);
    const deadline = Date.now() + 12000;
    while (reads.count <= seen && Date.now() < deadline) await t.page.waitForTimeout(250);
    assert.ok(reads.count > seen, 'the board did not poll the settings again');
    await t.page.waitForTimeout(300);
    assert.equal(await turns.inputValue(), '77');
    assert.equal(await minutes.inputValue(), '12');
    assert.ok(await toggle.isChecked());
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `run budget is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {turns, minutes, cost, save, writes, region} = await openSettings(t, {role, settings: {max_turns: 60, max_minutes: 30, unlimited_run_budget: false}});
      assert.ok(await region.getByRole('checkbox', {name: 'Unlimited card runs'}).isDisabled());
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
