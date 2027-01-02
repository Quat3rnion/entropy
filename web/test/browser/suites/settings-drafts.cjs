// 1.11: unsaved project settings against the 5 s board poll, a real edit by another operator, and a project switch.
// The panels are in Control Center -> Project workflow: Plan mode, Automatic triage, Auto-dispatch, Worker sandbox and
// Adversarial reviewer. The fake keeps one saved settings object per project and counts the settings reads, so a test can
// wait for real polls. A "server edit" changes the saved object directly, as another browser tab or the CLI would.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const OTHER = {id: 'prj-settings-drafts-b', name: 'Beta settings', created_at: '2026-01-01T00:00:00Z', directory: null, git_url: null, default_branch: null};
const saved = over => ({plan_mode: false, auto_triage: true, auto_dispatch: false, auto_review_profile: null,
  sandbox: {mode: 'required', network: 'none', browser_allowlist: []}, ...over});

async function open(t, {projects = {}, other = false} = {}) {
  const fake = controller(t.page, 'settings-drafts');
  await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'admin', role: 'admin'}}));
  const profile = (project, id, name, agent) => ({id, project_id: project, name, agent, archived: false});
  await fake.route('GET /api/projects/{project}/profiles', r => json(r, {profiles: [
    profile(r.params.project, 'general', 'General', 'critic'), profile(r.params.project, 'audit', 'Patch auditor', 'critic'),
    profile(r.params.project, 'other', 'Second opinion', 'critic'),
  ], schedules: []}));
  await fake.json('GET /api/projects/{project}/profiles/choices', {agents: [{name: 'critic'}], orchestrator: 'orchestrator'});
  const A = t.data.projectId, state = {[A]: saved(projects[A]), [OTHER.id]: saved(projects[OTHER.id])};
  const reads = {[A]: [], [OTHER.id]: []}, writes = [];
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
    const p = r.params.project;
    if (r.request().method() === 'GET') reads[p]?.push(Date.now());
    else {
      const body = r.request().postDataJSON();
      writes.push([p, body]);
      const {sandbox, ...rest} = body;
      Object.assign(state[p], rest);
      if (sandbox) state[p].sandbox = {...state[p].sandbox, ...sandbox};
    }
    return json(r, {project_id: p, publish_policy: 'patch_only', enforced_by: 'controller', repo_map_budget: null, ...state[p], ...(state[p].publish_policy ? {publish_policy: state[p].publish_policy} : {})});
  });
  if (other) {
    const here = t.data.projects.find(p => p.id === A);
    await fake.route(['GET /api/projects'], r => json(r, [here, OTHER]));
  }
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = name => t.page.getByRole('region', {name, exact: true});
  const p = {
    region, state, reads, writes, A,
    plan: region('Plan mode').getByRole('checkbox', {name: 'Require a plan before changes'}),
    triage: region('Automatic triage').getByRole('checkbox', {name: 'Enable automatic triage'}),
    dispatch: region('Auto-dispatch').getByRole('checkbox', {name: 'Start Ready cards automatically'}),
    mode: region('Worker sandbox').getByRole('combobox', {name: 'Sandbox mode'}),
    network: region('Worker sandbox').getByRole('combobox', {name: 'Network'}),
    reviewer: region('Adversarial reviewer').getByRole('combobox', {name: 'Reviewer profile'}),
  };
  await p.mode.waitFor({timeout: 5000});
  await p.reviewer.waitFor({timeout: 5000});
  await region('Adversarial reviewer').getByText(/No reviewer configured|Configured reviewer:/).waitFor({timeout: 5000}); // profiles loaded
  return p;
}

// Wait for n settings reads of the project that are at least 4 s apart, so each one is a poll and not a duplicate read.
async function polls(t, p, n = 1, project = p.A) {
  let seen = p.reads[project].length, last = p.reads[project].at(-1) ?? 0, got = 0;
  const deadline = Date.now() + 9000 * n;
  while (got < n && Date.now() < deadline) {
    await t.page.waitForTimeout(250);
    for (; seen < p.reads[project].length; seen++) if (p.reads[project][seen] - last >= 4000) { got++; last = p.reads[project][seen]; }
  }
  assert.ok(got >= n, `expected ${n} board poll(s) of the settings, saw ${got}`);
  await t.page.waitForTimeout(400); // let the panels apply the answer
}

// The Combo list closes on scroll and resize, so scroll first, then choose the option by keyboard.
async function pickReviewer(p, text, label = 'Patch auditor') {
  await p.reviewer.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
  await p.reviewer.page().evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await p.reviewer.evaluate(el => el.focus({preventScroll: true}));
  await p.reviewer.fill(text);
  await p.reviewer.page().getByRole('listbox', {name: 'Reviewer profile'}).getByRole('option').first().waitFor();
  await p.reviewer.press('Enter');
  await p.reviewer.press('Tab');
  assert.equal(await p.reviewer.inputValue(), label, 'the reviewer choice was made');
}
const reviewerLabel = p => p.reviewer.inputValue();

module.exports = suite('settings-drafts', [
  {name: 'unsaved project settings survive two unchanged polls and can be discarded', needs: ['project'], fn: async t => {
    const p = await open(t);
    await p.plan.check();
    await p.dispatch.check();
    await p.triage.uncheck();
    await p.mode.selectOption('off');
    await pickReviewer(p, 'auditor');
    assert.equal(await reviewerLabel(p), 'Patch auditor');
    await polls(t, p, 2);
    const lost = [];
    if (!await p.plan.isChecked()) lost.push('plan mode');
    if (!await p.dispatch.isChecked()) lost.push('auto-dispatch');
    if (await p.triage.isChecked()) lost.push('automatic triage');
    if (await p.mode.inputValue() !== 'off') lost.push('sandbox mode');
    if (await reviewerLabel(p) !== 'Patch auditor') lost.push('reviewer');
    assert.deepEqual(lost, [], 'unchanged polls dropped unsaved edits');
    const missing = [];
    for (const name of ['Plan mode', 'Automatic triage', 'Auto-dispatch', 'Worker sandbox', 'Adversarial reviewer']) {
      const r = p.region(name);
      if (!await r.getByRole('button', {name: 'Discard changes'}).count() || !await r.getByText('Unsaved changes').count()) missing.push(name);
    }
    assert.deepEqual(missing, [], 'every dirty panel shows Unsaved changes and Discard changes');
    const sandbox = p.region('Worker sandbox');
    await sandbox.getByRole('button', {name: 'Discard changes'}).click();
    assert.equal(await p.mode.inputValue(), 'required');
    assert.ok(await p.mode.evaluate(el => el === document.activeElement), 'Discard returns focus to the first control');
    assert.ok(await sandbox.getByRole('button', {name: 'Save sandbox settings'}).isDisabled());
    assert.equal(await sandbox.getByRole('button', {name: 'Discard changes'}).count(), 0);
    const reviewer = p.region('Adversarial reviewer');
    await reviewer.getByRole('button', {name: 'Discard changes'}).click();
    assert.equal(await reviewerLabel(p), '');
    assert.equal(await p.plan.isChecked(), true, 'Discard in one panel leaves the other drafts');
    assert.deepEqual(p.writes, []);
  }},
  {name: 'a real server edit keeps the draft, adopts untouched fields and shows the conflict', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const p = await open(t);
    const sandbox = p.region('Worker sandbox'), reviewer = p.region('Adversarial reviewer');
    await p.mode.selectOption('off');
    await pickReviewer(p, 'auditor');
    await p.dispatch.check();
    p.state[p.A].sandbox.network = 'host'; // another operator changes a field this browser did not touch
    p.state[p.A].auto_dispatch = true; // and saves the same boolean this browser wants
    await polls(t, p);
    assert.equal(await p.mode.inputValue(), 'off', 'the unsaved mode is kept');
    assert.equal(await p.network.inputValue(), 'host', 'the untouched network follows the saved value');
    assert.equal(await sandbox.locator('[data-draft-conflict]').count(), 0, 'no conflict for an untouched field');
    assert.ok(await p.dispatch.isChecked());
    assert.equal(await p.region('Auto-dispatch').getByText('Unsaved changes').count(), 0, 'a saved value equal to the draft is clean');
    p.state[p.A].sandbox.mode = 'best_effort';
    p.state[p.A].auto_review_profile = 'other';
    await polls(t, p);
    assert.equal(await p.mode.inputValue(), 'off', 'the conflicting draft is kept');
    const conflict = sandbox.locator('[data-draft-conflict]');
    await conflict.waitFor({timeout: 2000});
    assert.match(await conflict.innerText(), /different value was saved.*Best effort/s);
    assert.equal(await reviewerLabel(p), 'Patch auditor', 'the unsaved reviewer is kept');
    await reviewer.getByText(/Configured reviewer:.*Second opinion/).waitFor();
    assert.match(await reviewer.locator('[data-draft-conflict]').innerText(), /different value was saved.*Second opinion/s);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways overflow');
    await sandbox.scrollIntoViewIfNeeded(); await t.shot(`settings-draft-conflict-${t.vpName}.png`);
    await sandbox.getByRole('button', {name: 'Discard changes'}).click();
    assert.equal(await p.mode.inputValue(), 'best_effort');
    assert.equal(await sandbox.locator('[data-draft-conflict]').count(), 0);
    await reviewer.getByRole('button', {name: 'Save reviewer'}).click();
    await reviewer.getByText('Reviewer saved.').waitFor();
    assert.equal(await reviewer.locator('[data-draft-conflict]').count(), 0);
    assert.deepEqual(p.writes, [[p.A, {auto_review_profile: 'audit'}]], 'only the explicit save writes');
  }},
  {name: 'the publication mode keeps an edit when another operator saves a different mode', needs: ['project'], fn: async t => {
    const p = await open(t), mode = t.page.getByLabel('Publication mode'), panel = p.region('Publication policy');
    const [mine, theirs] = (await mode.locator('option').evaluateAll(es => es.map(e => e.value))).filter(v => v !== 'patch_only');
    await mode.selectOption(mine); p.state[p.A].publish_policy = theirs; await polls(t, p);
    assert.equal(await mode.inputValue(), mine, 'the edit was dropped');
    assert.match(await panel.locator('[data-draft-conflict]').innerText(), /different value was saved/);
    await panel.getByRole('button', {name: 'Reset'}).click(); assert.equal(await mode.inputValue(), theirs);
  }},
  {name: 'choosing the latest saved value by hand accepts it, and a later edit is not a conflict', needs: ['project'], fn: async t => {
    const p = await open(t);
    const sandbox = p.region('Worker sandbox'), reviewer = p.region('Adversarial reviewer');
    await p.mode.selectOption('off');
    await pickReviewer(p, 'auditor');
    p.state[p.A].sandbox.mode = 'best_effort';
    p.state[p.A].auto_review_profile = 'other';
    await polls(t, p);
    await sandbox.locator('[data-draft-conflict]').waitFor({timeout: 2000});
    await reviewer.locator('[data-draft-conflict]').waitFor({timeout: 2000});
    // No poll between the choices below: the saved values stay the same.
    await p.mode.selectOption('best_effort');
    await pickReviewer(p, 'opinion', 'Second opinion');
    for (const r of [sandbox, reviewer]) {
      assert.equal(await r.getByText('Unsaved changes').count(), 0, 'the accepted saved value is clean');
      assert.equal(await r.locator('[data-draft-conflict]').count(), 0);
    }
    await p.mode.selectOption('off');
    await pickReviewer(p, 'auditor');
    await t.page.waitForTimeout(300);
    for (const r of [sandbox, reviewer]) {
      await r.getByText('Unsaved changes').waitFor({timeout: 2000});
      assert.equal(await r.locator('[data-draft-conflict]').count(), 0, 'a new edit after accepting is not a conflict with the old base');
    }
    assert.deepEqual(p.writes, []);
  }},
  {name: 'Clear reviewer with an unsaved choice clears the choice, not a false conflict', needs: ['project'], fn: async t => {
    const p = await open(t, {projects: {[t.data.projectId]: {auto_review_profile: 'audit'}}});
    const reviewer = p.region('Adversarial reviewer');
    await reviewer.getByText(/Configured reviewer:.*Patch auditor/).waitFor();
    await pickReviewer(p, 'opinion', 'Second opinion');
    await reviewer.getByText('Unsaved changes').waitFor();
    await reviewer.getByRole('button', {name: 'Clear reviewer'}).click();
    await reviewer.getByText('Reviewer cleared.').waitFor();
    await reviewer.getByText('No reviewer configured.').waitFor();
    await polls(t, p);
    assert.equal(await reviewerLabel(p), '', 'the cleared reviewer shows no choice');
    assert.equal(await reviewer.getByText('Unsaved changes').count(), 0);
    assert.equal(await reviewer.locator('[data-draft-conflict]').count(), 0, 'the confirmed clear is not reported as a concurrent edit');
    assert.deepEqual(p.writes, [[p.A, {auto_review_profile: null}]]);
  }},
  {name: 'a project change asks about drafts, a draft never follows into another project, and a save goes to the open project', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const p = await open(t, {other: true, projects: {[OTHER.id]: {plan_mode: true, sandbox: {mode: 'best_effort', network: 'host', browser_allowlist: []}}}});
    await p.plan.check();
    await p.mode.selectOption('off');
    const asked = [];
    const pickOther = async () => {
      await t.page.locator('.proj-now').click();
      await t.page.getByRole('dialog', {name: 'Switch project'}).locator('.proj-item', {hasText: OTHER.name}).click();
    };
    t.page.once('dialog', d => { asked.push(d.message()); return d.dismiss(); });
    await pickOther(); await t.page.waitForTimeout(200);
    assert.match(asked[0] ?? '', /plan mode.*worker sandbox/); assert.ok(await p.plan.isChecked()); assert.equal(await p.mode.inputValue(), 'off');
    t.page.once('dialog', d => d.accept());
    await pickOther();
    await t.page.waitForFunction(id => new URL(location.href).searchParams.get('project') === id, OTHER.id);
    await t.page.waitForFunction(() => document.querySelector('[data-sandbox-mode]')?.value === 'best_effort', null, {timeout: 8000});
    assert.equal(await p.network.inputValue(), 'host');
    assert.ok(await p.plan.isChecked(), 'plan mode shows the saved value of the new project');
    for (const name of ['Plan mode', 'Worker sandbox']) assert.equal(await p.region(name).getByText('Unsaved changes').count(), 0, `${name} carried a draft across projects`);
    assert.ok(await p.region('Plan mode').getByRole('button', {name: 'Save plan mode'}).isDisabled());
    assert.ok(await p.region('Worker sandbox').getByRole('button', {name: 'Save sandbox settings'}).isDisabled());
    await polls(t, p, 1, OTHER.id);
    await p.network.selectOption('none');
    await p.region('Worker sandbox').getByRole('button', {name: 'Save sandbox settings'}).click();
    await p.region('Worker sandbox').getByText('Sandbox settings saved.').waitFor();
    assert.deepEqual(p.writes, [[OTHER.id, {sandbox: {mode: 'best_effort', network: 'none'}}]]);
  }},
]);
