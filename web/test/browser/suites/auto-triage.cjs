const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function reviewerProfiles(t, eligible = true) {
  const fake = controller(t.page, 'auto-triage');
  const profile = (id, name, agent, archived = false) => ({id, project_id: t.data.projectId, name, agent, archived});
  await fake.json('GET /api/projects/{project}/profiles', {profiles: [
    profile('general', 'General', 'critic'), profile('retired', 'Retired', 'critic', true),
    profile('implicit', 'No binding', null), profile('default', 'Default agent', 'orchestrator'),
    profile('missing', 'Missing agent', 'missing-agent'), profile('audit', 'Patch auditor', 'critic'),
  ], schedules: []});
  await fake.json('GET /api/projects/{project}/profiles/choices', {agents: eligible ? [{name: 'critic'}] : [], orchestrator: 'orchestrator'});
}
const reviewer = t => t.page.getByRole('region', {name: 'Adversarial reviewer'});

async function openSettings(t, {role = 'admin', settings, patch} = {}) {
  const fake = controller(t.page, 'auto-triage');
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const state = {auto_triage: true, auto_review_profile: null};
  const writes = [];
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
    const project = r.params.project;
    if (r.request().method() === 'PATCH') {
      const body = r.request().postDataJSON();
      writes.push([project, body]);
      if (patch) return patch(r, body);
      Object.assign(state, body);
    }
    return json(r, {project_id: project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null,
      ...state, ...settings?.(project)});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Automatic triage', exact: true});
  return {region, choice: region.getByRole('checkbox', {name: 'Enable automatic triage'}), save: region.getByRole('button', {name: 'Save automatic triage'}), writes};
}

module.exports = suite('auto-triage', [
  {name: 'automatic triage stays on while auto-dispatch is enabled', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t, {settings: () => ({auto_dispatch: true, auto_triage: false})});
    await choice.waitFor(); assert.ok(await choice.isChecked()); assert.ok(await choice.isDisabled());
    assert.ok(await save.isDisabled()); assert.deepEqual(writes, []);
    assert.match(await region.innerText(), /turn off auto-dispatch/i);
    await choice.scrollIntoViewIfNeeded(); await t.shot(`auto-triage-dispatch-${t.vpName}.png`);
  }},
  {name: 'project reviewer only saves or clears an explicit eligible specialist by keyboard', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    await reviewerProfiles(t);
    const {writes} = await openSettings(t);
    const region = reviewer(t);
    const combo = region.getByRole('combobox', {name: 'Reviewer profile'});
    await combo.waitFor({timeout: 3000});
    await region.getByText('No reviewer configured.').waitFor();
    const save = region.getByRole('button', {name: 'Save reviewer'});
    assert.ok(await save.isDisabled());
    await combo.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    await combo.evaluate(el => el.focus({preventScroll: true}));
    await combo.press('ArrowDown');
    const list = t.page.getByRole('listbox', {name: 'Reviewer profile'});
    await list.getByRole('option', {name: /Patch auditor.*critic/}).waitFor();
    assert.equal(await list.getByRole('option').count(), 1);
    await combo.fill('not-a-loaded-profile');
    await combo.press('Enter');
    assert.ok(await save.isDisabled());
    await combo.fill('auditor');
    await combo.press('Enter');
    assert.deepEqual(writes, []);
    await combo.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    await save.press('Enter');
    await region.getByText('Reviewer saved.').waitFor();
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    const confirm = region.getByRole('button', {name: 'Confirm reviewer'});
    await confirm.waitFor({timeout: 2000});
    await t.shot(`project-reviewer-${t.vpName}.png`);
    await confirm.press('Enter');
    await region.getByText('Reviewer confirmed.').waitFor();
    await region.getByRole('button', {name: 'Clear reviewer'}).press('Enter');
    await region.getByText('Reviewer cleared.').waitFor();
    assert.deepEqual(writes, [
      [t.data.projectId, {auto_review_profile: 'audit'}], [t.data.projectId, {auto_review_profile: 'audit'}], [t.data.projectId, {auto_review_profile: null}],
    ]);
  }},
  {name: 'automatic triage lets an admin opt out and re-enable it for the project', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t);
    await choice.waitFor({timeout: 3000});
    assert.ok(await choice.isChecked());
    assert.match(await region.locator('#auto-triage-help').innerText(), /on by default.*uncheck.*save/i);
    assert.ok(await save.isDisabled());
    await choice.focus();
    await t.page.keyboard.press('Space');
    await t.page.keyboard.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    assert.deepEqual(writes, []);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`auto-triage-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await region.getByText('Automatic triage saved.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [[t.data.projectId, {auto_triage: false}]]);
    await choice.check();
    await save.click();
    await region.getByText('Automatic triage saved.').waitFor();
    assert.ok(await choice.isChecked());
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [[t.data.projectId, {auto_triage: false}], [t.data.projectId, {auto_triage: true}]]);
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `automatic triage is read-only for ${role}`, needs: ['project'], fn: async t => {
      await reviewerProfiles(t);
      const {choice, save, writes} = await openSettings(t, {role, settings: () => ({auto_triage: true, auto_review_profile: 'audit'})});
      assert.ok(await choice.isChecked());
      assert.ok(await choice.isDisabled());
      assert.ok(await save.isDisabled());
      const panel = reviewer(t);
      await panel.getByText(/Configured reviewer:.*Patch auditor/).waitFor();
      assert.ok(await panel.getByRole('combobox').isDisabled());
      assert.ok(await panel.getByRole('button', {name: 'Clear reviewer'}).isDisabled());
      assert.deepEqual(writes, []);
    },
  })),
  {name: 'automatic triage is unavailable on a real older controller, not off', needs: ['project'], fn: async t => {
    // Do not feed an obsolete response through the current controller's contract.
    const response = await t.ctx.request.get(`${t.BASE}api/projects/${encodeURIComponent(t.data.projectId)}/settings`);
    if (!response.ok() || 'auto_triage' in await response.json()) throw new Skip('requires a controller whose settings omit auto_triage');
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Automatic triage', exact: true});
    await region.getByText(/Automatic triage is unavailable/).waitFor();
    assert.equal(await region.getByRole('checkbox').count(), 0);
    assert.equal(await region.getByRole('button').count(), 0);
    await reviewer(t).getByText(/Reviewer settings are unavailable/).waitFor();
    assert.equal(await reviewer(t).getByRole('combobox').count(), 0);
  }},
  {name: 'project reviewer distinguishes an invalid saved reviewer, no eligible profiles, and a rejected clear', needs: ['project'], allowResourceErrors: true, fn: async t => {
    await reviewerProfiles(t, false);
    const {writes} = await openSettings(t, {settings: () => ({auto_review_profile: 'audit'}), patch: r => json(r, {error: 'Clear refused.'}, 403)});
    const panel = reviewer(t);
    await panel.getByText(/configured reviewer is no longer eligible/).waitFor();
    await panel.getByText(/No active specialist profile/).waitFor();
    assert.ok(await panel.getByRole('combobox').isDisabled());
    assert.ok(await panel.getByRole('button', {name: 'Save reviewer'}).isDisabled());
    await panel.getByRole('button', {name: 'Clear reviewer'}).click();
    await panel.getByRole('alert').getByText('Clear refused.').waitFor();
    assert.deepEqual(writes, [[t.data.projectId, {auto_review_profile: null}]]);
  }},
  {name: 'project reviewer does not call a failed profile lookup an invalid reviewer and can retry', needs: ['project'], allowResourceErrors: true, fn: async t => {
    await reviewerProfiles(t);
    const fake = controller(t.page, 'auto-triage');
    await fake.route('GET /api/projects/{project}/profiles/choices', r => json(r, {error: 'Unavailable'}, 503), {times: 1});
    const {writes} = await openSettings(t, {settings: () => ({auto_review_profile: 'audit'})});
    const panel = reviewer(t);
    await panel.getByRole('alert').getByText(/configured reviewer could not be verified/).waitFor();
    await panel.getByRole('button', {name: 'Retry'}).click();
    await panel.getByText(/Configured reviewer:.*Patch auditor/).waitFor();
    assert.deepEqual(writes, []);
  }},
  {name: 'automatic triage keeps a rejected change editable', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {region, choice, save} = await openSettings(t, {patch: r => json(r, {error: 'Setting rejected.'}, 403)});
    await choice.uncheck();
    await save.click();
    await region.getByRole('alert').getByText('Setting rejected.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isEnabled());
  }},
  ...['automatic triage', 'reviewer'].map(setting => ({name: `${setting} does not show the previous project’s save in the new project`, needs: ['multiproject'], fn: async t => {
    const isReviewer = setting === 'reviewer';
    await reviewerProfiles(t);
    let release;
    const gate = new Promise(resolve => { release = resolve; });
    const {region, choice, save, writes} = await openSettings(t, {settings: p => ({auto_triage: false, auto_review_profile: p === t.data.projectId ? 'audit' : null}), patch: async (r, body) => {
      await gate;
      return json(r, {project_id: r.params.project, auto_triage: false, auto_review_profile: 'audit', ...body});
    }});
    const next = t.data.projects.find(p => p.id !== t.data.projectId);
    if (isReviewer) {
      await reviewer(t).getByRole('button', {name: 'Clear reviewer'}).click();
      await reviewer(t).getByText('Saving reviewer…').waitFor();
    } else {
      await choice.check();
      await save.click();
      await region.getByRole('button', {name: 'Saving…'}).waitFor();
    }
    const response = t.page.waitForResponse(r => r.request().method() === 'PATCH' && r.url().endsWith('/settings'));
    try {
      await t.rail().locator(`[data-project="${next.id}"]`).click();
      await t.page.getByRole('region', {name: 'Publication policy', exact: true}).getByText(next.id, {exact: true}).waitFor();
      assert.ok(!(await choice.isChecked()));
    } finally { release(); }
    await (await response).finished();
    await t.page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.ok(!(await choice.isChecked()));
    assert.ok(await save.isDisabled());
    assert.equal(await region.getByText('Automatic triage saved.').count(), 0);
    await reviewer(t).getByText('No reviewer configured.').waitFor();
    assert.equal(await reviewer(t).getByText('Reviewer cleared.').count(), 0);
    assert.deepEqual(writes, [[t.data.projectId, isReviewer ? {auto_review_profile: null} : {auto_triage: true}]]);
  }})),
]);
