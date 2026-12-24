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
  const row = {card_id: card.id, revision: 3, ...execution}, lost = {mode: ''};
  await fake.route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
    if (r.request().method() === 'PUT') {
      const body = r.request().postDataJSON();
      writes.push(body);
      if (lost.mode === 'before') return r.abort('connectionreset');
      if (body.revision !== row.revision) return json(r, {error: 'override error: stale override revision'}, 400);
      // The controller stores every field, also the ones without a value.
      if (!ignore) Object.assign(row, lost.full && {auto_run: false, auto_max_attempts: 3, plan_mode: null}, body, {revision: row.revision + 1});
      if (lost.mode) return r.abort('connectionreset');
    }
    return json(r, row);
  });
  await t.open();
  await t.openDrawer(card.title);
  await t.advancedOptions();
  return {writes, row, lost, mode: t.page.getByRole('combobox', {name: 'Card run budget'}), save: t.page.getByRole('button', {name: 'Save card run budget'})};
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
  {name: 'card settings: after another save each form keeps its choices, names what changed and saves on the next press', needs: ['cards'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const {writes, row, mode, save} = await openCard(t, {execution: {worktree: false, base_branch: null, plan_mode: null, unlimited_run_budget: null}});
    const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'})), flat = async () => assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    const conflict = async (form, field, value, kept) => {
      const note = form.locator('[data-edit-conflict]'); await note.waitFor({timeout: 5000}); const newer = note.locator(`[data-newer-field="${field}"]`);
      assert.equal(await newer.locator('pre').innerText(), value); assert.equal(await newer.getAttribute('data-kept'), String(kept)); assert.equal(await t.page.locator('.fail-banner').count(), 0, 'a second message is above the conflict');
      assert.equal(await form.locator('[role=alert]').count(), 0); assert.ok(await note.evaluate(e => e === document.activeElement)); await show(note); await flat(); return note;
    };
    // The run budget form: the worktree form saved first.
    const budget = t.page.getByRole('form', {name: 'Card run budget'}); await mode.selectOption('on'); Object.assign(row, {worktree: true, base_branch: 'main', revision: 4}); await save.click();
    const first = await conflict(budget, 'Run in the worktree', 'on', false); await t.shot(`card-budget-newer-${t.vpName}.png`);
    assert.equal(writes.length, 1, 'one press sent more than one save'); assert.equal(row.unlimited_run_budget, null); assert.equal(await mode.inputValue(), 'on');
    await save.click(); await budget.getByText('Saved', {exact: true}).waitFor(); assert.equal(await first.count(), 0);
    assert.deepEqual([writes[1].revision, writes[1].unlimited_run_budget, writes[1].worktree, writes[1].base_branch], [4, true, true, 'main']);
    // The run settings form: the budget form and another user saved first. A field that both changed keeps the choice of the user.
    await t.inspect('Workspace'); const form = t.page.locator('[data-override-form]'), use = form.locator('[data-override-worktree]'), plan = form.getByLabel('Plan mode'), saveRun = form.locator('[data-override-save]');
    await use.waitFor(); assert.ok(await use.isChecked()); await use.uncheck(); if (await plan.count()) await plan.selectOption('on');
    Object.assign(row, {unlimited_run_budget: false, base_branch: 'release', plan_mode: false, revision: 9}); await saveRun.click();
    const second = await conflict(form, 'Card run budget', 'Use saved limits', false); await t.shot(`run-settings-newer-${t.vpName}.png`);
    if (await plan.count()) assert.equal(await second.locator('[data-newer-field="Plan mode"]').getAttribute('data-kept'), 'true');
    assert.equal(writes.length, 3); assert.ok(!await use.isChecked(), 'the choice was lost');
    await saveRun.press('Enter'); await form.getByText('Saved.', {exact: true}).waitFor(); assert.equal(await second.count(), 0);
    assert.deepEqual([writes[3].revision, writes[3].worktree, writes[3].base_branch, writes[3].unlimited_run_budget], [9, false, 'release', false]);
    // "Use the newer version" asks, then takes the stored values.
    await use.check(); Object.assign(row, {base_branch: 'main', revision: 20}); await saveRun.click(); await second.waitFor(); t.page.once('dialog', d => d.accept());
    await second.getByRole('button', {name: 'Use the newer version'}).press('Enter'); await second.waitFor({state: 'detached'}); assert.ok(!await use.isChecked()); assert.ok(await saveRun.isDisabled()); assert.equal(writes.length, 5);
  }},
  {name: 'card settings: a save without an answer is compared with the stored settings', needs: ['cards'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const {writes, row, lost, mode, save} = await openCard(t, {execution: {worktree: false, base_branch: null, unlimited_run_budget: null}}), budget = t.page.getByRole('form', {name: 'Card run budget'});
    // It did not arrive: the choice stays and the next press saves it.
    await mode.selectOption('on'); lost.mode = 'before'; await save.click(); const banner = t.page.locator('.fail-banner'); await banner.waitFor(); assert.match(await banner.innerText(), /^Result not known\./);
    assert.equal(await mode.inputValue(), 'on'); lost.mode = ''; await save.click(); await budget.getByText('Saved', {exact: true}).waitFor(); assert.equal(writes.length, 2);
    // It did arrive: the edit is complete, and nothing is sent again.
    await t.inspect('Workspace'); const form = t.page.locator('[data-override-form]'), use = form.locator('[data-override-worktree]'); await use.waitFor(); await use.check(); lost.mode = 'after'; await form.locator('[data-override-save]').click();
    await form.getByText('Saved.', {exact: true}).waitFor(); assert.equal(writes.length, 3); assert.equal(row.worktree, true); assert.equal(row.unlimited_run_budget, true);
    await use.uncheck(); lost.mode = 'before'; await form.locator('[data-override-save]').click(); const error = form.locator('[data-override-save-error]'); await error.waitFor(); assert.match(await error.innerText(), /^Result not known\. /); assert.ok(!await use.isChecked());
    await error.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'})); await t.shot(`run-settings-unknown-${t.vpName}.png`);
  }},
  {name: 'card settings: the first save of a card without saved settings is complete although no answer came', needs: ['cards'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const {writes, row, lost, mode, save} = await openCard(t, {execution: {revision: 0, unlimited_run_budget: null}}), budget = t.page.getByRole('form', {name: 'Card run budget'});
    lost.full = true; lost.mode = 'after'; await mode.selectOption('on'); await save.click(); await budget.getByText('Saved', {exact: true}).waitFor({timeout: 5000}); assert.equal(writes.length, 1); assert.equal(await budget.locator('[data-edit-conflict]').count(), 0);
    // A real change of another user names only that change, not the defaults.
    await t.inspect('Workspace'); const form = t.page.locator('[data-override-form]'), use = form.locator('[data-override-worktree]'); await use.waitFor(); lost.mode = ''; await use.check(); Object.assign(row, {base_branch: 'main', revision: 7});
    await form.locator('[data-override-save]').click(); const note = form.locator('[data-edit-conflict]'); await note.waitFor(); assert.deepEqual(await note.locator('[data-newer-field]').evaluateAll(all => all.map(e => e.dataset.newerField)), ['Base branch']);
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
