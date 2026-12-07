const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openSettings(t, {role = 'admin', settings = {}, patch} = {}) {
  const fake = controller(t.page, 'auto-dispatch');
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const state = {auto_triage: true, auto_dispatch: true, auto_review_profile: null, ...settings};
  const writes = [];
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
    if (r.request().method() === 'PATCH') {
      const body = r.request().postDataJSON();
      writes.push(body);
      if (patch) return patch(r, body);
      Object.assign(state, body);
    }
    return json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, ...state});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Auto-dispatch', exact: true});
  return {region, choice: region.getByRole('checkbox', {name: 'Start Ready cards automatically'}), save: region.getByRole('button', {name: 'Save auto-dispatch'}), writes};
}

module.exports = suite('auto-dispatch', [
  {name: 'auto-dispatch is on by default and an admin can switch it off and on by keyboard', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t);
    await choice.waitFor({timeout: 3000});
    assert.ok(await choice.isChecked());
    assert.ok(await save.isDisabled());
    const note = region.getByRole('button', {name: 'About auto-dispatch'});
    await note.click();
    assert.match(await region.getByRole('tooltip').innerText(), /on by default.*Ready card.*Review/is);
    await t.page.keyboard.press('Escape');
    await choice.focus();
    await t.page.keyboard.press('Space');
    await t.page.keyboard.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    assert.deepEqual(writes, []);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`auto-dispatch-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await region.getByText('Auto-dispatch saved.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [{auto_dispatch: false}]);
    await choice.check();
    await save.click();
    await t.page.getByText('Auto-dispatch saved.').waitFor();
    assert.ok(await choice.isChecked());
    assert.deepEqual(writes, [{auto_dispatch: false}, {auto_dispatch: true}]);
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `auto-dispatch is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {choice, save, writes} = await openSettings(t, {role, settings: {auto_dispatch: false}});
      await choice.waitFor({timeout: 3000});
      assert.equal(await choice.isChecked(), false);
      assert.ok(await choice.isDisabled());
      assert.ok(await save.isDisabled());
      assert.deepEqual(writes, []);
    },
  })),
  {name: 'auto-dispatch says so when the controller does not report it', needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'auto-dispatch');
    await fake.route(['GET /api/projects/{project}/settings'], r => json(r, {
      project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null,
      auto_triage: true, auto_review_profile: null,
    }));
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Auto-dispatch', exact: true});
    await region.getByText(/Auto-dispatch is unavailable/).waitFor();
    assert.equal(await region.getByRole('checkbox').count(), 0);
  }},
  {name: 'a rejected auto-dispatch save shows the controller error and keeps the choice unsaved', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {region, choice, save, writes} = await openSettings(t, {patch: r => json(r, {error: 'Auto-dispatch refused.'}, 403)});
    await choice.waitFor({timeout: 3000});
    await choice.uncheck();
    await save.click();
    await region.getByText('Auto-dispatch refused.').waitFor();
    assert.deepEqual(writes, [{auto_dispatch: false}]);
    assert.equal(await region.getByText('Auto-dispatch saved.').count(), 0);
  }},
]);
