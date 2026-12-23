// Typed text and choices stay until the operator discards them: the card and board forms ask before they go, a save never writes an old copy
// over a newer value, and a write without an answer is not shown as a refusal. All answers are mocked, so the read-only pass writes nothing.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, emptyCardRead, NO_SPEND} = require('./_shared.cjs');
const {noOverflow, pick} = require('./orchestrator.cjs').helpers;
const fake = t => controller(t.page, 'kept-drafts');

const at = '2026-12-01T10:00:00Z', TEXT = 'unsaved-sentinel-51f';
const both = ['desktop', 'mobile'];
const spec = {viewports: both, needs: ['project'], allowResourceErrors: true, noWaitRows: true};
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});
const group = (t, name) => drawer(t).getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name, exact: true});
const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
const settle = t => t.page.waitForTimeout(200);

// Record each question and answer it with the current mode.
function dialogs(t) {
  const d = {mode: 'dismiss', seen: []};
  t.page.on('dialog', x => { d.seen.push(x.message()); return x[d.mode](); });
  return d;
}
const admin = t => fake(t).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'admin', role: 'admin'}}));

// One card with every form of the Overview tab.
async function card(t, over = {}) {
  const project = t.data.projectId, id = 'card-kept', path = `/api/cards/${id}`, d = dialogs(t);
  const st = {d, writes: [], card: {id, project_id: project, title: 'Keep the typed text', body: 'Fixture', status: 'ready', priority: 1, dependencies: [], created_at: at, allowed_actions: [], ...over},
    children: [], execution: {card_id: id, revision: 3, unlimited_run_budget: null}, events: [], checks: [], fail: {}};
  const F = fake(t);
  await admin(t);
  await F.route(['GET /api/board'], r => json(r, {cards: [st.card], decisions: []}), {url: /\/api\/board\?/});
  await F.route(['GET /api/projects/{project}/cards'], r => json(r, [st.card]), {url: new RegExp(`/api/projects/${project}/cards(\\?.*)?$`)});
  await F.route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children',
    'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => {
    const empty = emptyCardRead(r); if (empty) return empty;
    const p = new URL(r.request().url()).pathname;
    if (p === path) return json(r, st.card);
    if (p.endsWith('/children')) return json(r, st.children);
    if (p.endsWith('/events')) return json(r, st.events);
    return json(r, /\/(patch|attempts)$/.test(p) ? [] : /\/(best-of|transcript)$/.test(p) ? null : {});
  }, {url: new RegExp(`${path}(/[a-z-]+)?(\\?.*)?$`)});
  await F.route(['GET /api/checks/{card}'], r => json(r, st.checks), {url: `**/api/checks/${id}`});
  await F.route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
    if (r.request().method() === 'PUT') { const body = r.request().postDataJSON(); st.writes.push(['execution', body]); Object.assign(st.execution, body, {revision: st.execution.revision + 1}); }
    return json(r, st.execution);
  });
  await F.route(['POST /api/cards/{card}/children'], r => {
    const {children} = r.request().postDataJSON(); st.writes.push(['children', children]);
    st.children = children.map((c, i) => ({card_id: `card-child-${i}`, title: c.title, owner: c.owner, deliverable: c.deliverable, status: 'todo'}));
    return st.lost ? r.abort('connectionreset') : json(r, st.children);
  });
  await F.json('GET /api/agents', {agents: [{name: 'builder', soul_md: '', system_prompt: '', model: '', tool_allow: [], scope: 'global'}], global: {name: 'orchestrator', soul_md: '', system_prompt: '', model: '', tool_allow: [], scope: 'global'}});
  await F.json('GET /api/schedules', []);
  st.open = async () => { await t.open({view: 'board'}); await t.openDrawer(st.card.title); };
  return st;
}
// Leave and return: another tab of the inspector, closing it, and another view each ask once and keep the form.
async function keeps(t, d, label, kept, {tab = true} = {}) {
  const n = d.seen.length + (tab ? 1 : 0);
  await group(t, 'Activity').click(); await settle(t);
  assert.equal(d.seen.length, n, `${label}: another card tab ${tab ? 'did not ask' : 'asked, but it does not remove the form'}`); await kept();
  await drawer(t).getByRole('button', {name: 'Close inspector'}).click(); await settle(t);
  assert.equal(d.seen.length, n + 1, `${label}: closing the card did not ask`); assert.match(d.seen.at(-1), new RegExp(label)); await kept();
  const stored = await t.page.evaluate(() => JSON.stringify([Object.entries(localStorage), Object.entries(sessionStorage)]));
  assert.ok(!stored.includes(TEXT), 'typed text reached browser storage');
}
async function quiet(t, d, label) {
  const n = d.seen.length; await group(t, 'Activity').click(); await settle(t);
  assert.equal(d.seen.length, n, `${label}: a clean form asked: ${d.seen.at(-1)}`);
  await group(t, 'Overview').click(); await settle(t);
}

async function project(t, over = {}) {
  await admin(t);
  const st = {reads: 0, writes: [], settings: {auto_triage: true, auto_review_profile: null, max_turns: 200, max_minutes: null, max_cost_usd: null, unlimited_run_budget: false, repo_map_budget: null, session_naming_enabled: true, publish_policy: 'patch_only', ...over}};
  await fake(t).route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
    if (r.request().method() === 'PATCH') { const body = r.request().postDataJSON(); st.writes.push(body); if (st.abort) return r.abort('connectionreset'); Object.assign(st.settings, body); } else st.reads++;
    return json(r, {project_id: r.params.project, enforced_by: 'controller', plan_mode: false, ...st.settings});
  });
  st.poll = async () => { const n = st.reads + 2, end = Date.now() + 15000; while (st.reads < n && Date.now() < end) await t.page.waitForTimeout(100); assert.ok(st.reads >= n, 'no poll of the settings'); await t.page.waitForTimeout(400); };
  st.section = async name => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name, exact: true}).click(); };
  return st;
}

module.exports = suite('kept-drafts', [
  {...spec, name: 'card forms: Split asks before its text goes, and not when it is empty or after it was created', fn: async t => {
    const st = await card(t), {d} = st; await st.open();
    const open = drawer(t).getByRole('button', {name: 'Split into child cards'}); await show(open); await open.click();
    await quiet(t, d, 'an empty split'); await open.click();
    const title = drawer(t).getByRole('form', {name: 'Child card assignments'}).getByLabel('Title'); await title.fill(TEXT);
    await keeps(t, d, 'child cards', async () => assert.equal(await title.inputValue(), TEXT));
    await drawer(t).getByRole('button', {name: 'Cancel split'}).click(); await settle(t);
    assert.equal(d.seen.length, 3, 'Cancel split did not ask'); assert.equal(await title.inputValue(), TEXT);
    d.mode = 'accept'; await drawer(t).getByRole('button', {name: 'Cancel split'}).click(); assert.equal(await title.count(), 0);
    await open.click(); await title.fill('One'); await drawer(t).getByLabel('Goal').fill('Goal'); await drawer(t).getByLabel('Deliverable').fill('File');
    await pick(t, 'Owner', /builder/); await drawer(t).getByRole('button', {name: 'Create child cards'}).click();
    await drawer(t).getByRole('list', {name: 'Child cards'}).waitFor(); assert.equal(st.writes.length, 1); await quiet(t, d, 'a created split');
  }},
  {...spec, name: 'card forms: Schedule, run budget and owner profile ask before their choices go', fn: async t => {
    const st = await card(t, {owner_profile: 'one'}), {d} = st, P = t.data.projectId;
    await fake(t).json('GET /api/projects/{project}/profiles', {profiles: ['one', 'two'].map(id => ({id, project_id: P, name: `Profile ${id}`, agent: 'builder', archived: false})), schedules: []});
    await fake(t).route(['POST /api/cards/{card}/schedule'], r => { st.writes.push(['schedule']); return json(r, {id: 'sch-1', card_id: st.card.id, project_id: P, profile_id: 'general', target: {type: 'card', id: st.card.id}, kind: {type: 'daily', hour: 7, minute: 30}, enabled: true, next_at: at, last_at: null}); });
    await st.open(); await t.advancedOptions();
    const options = async () => { if (!await drawer(t).getByRole('combobox', {name: 'Card run budget'}).isVisible()) await t.advancedOptions(); };
    const budget = drawer(t).getByRole('combobox', {name: 'Card run budget'}); await budget.waitFor();
    await quiet(t, d, 'unchanged options'); await options();
    await budget.selectOption('on'); await keeps(t, d, 'card run budget', async () => assert.equal(await budget.inputValue(), 'on'));
    await drawer(t).getByRole('form', {name: 'Card run budget'}).getByRole('button', {name: 'Reset'}).click();
    const owner = t.combo('Owner profile'); await show(owner); await settle(t); await owner.click(); await owner.fill('two'); await t.page.getByRole('option', {name: /Profile two/}).waitFor(); await owner.press('Enter');
    await keeps(t, d, 'owner profile', async () => assert.equal(await owner.inputValue(), 'Profile two'));
    const profile = drawer(t).locator('[data-card-profile]'); await show(profile); await noOverflow(t); await t.shot(`card-profile-draft-${t.vpName}.png`);
    await profile.getByRole('button', {name: 'Discard changes'}).click(); await owner.press('Tab'); assert.equal(await owner.inputValue(), 'Profile one');
    const add = drawer(t).locator('[data-schedule-card]'); await add.click(); await quiet(t, d, 'an unchanged schedule'); await options(); await add.click();
    const time = drawer(t).getByLabel('Time of day (UTC)'); await time.fill('07:30'); await keeps(t, d, 'card schedule', async () => assert.equal(await time.inputValue(), '07:30'));
    await drawer(t).getByRole('button', {name: 'Create schedule'}).click(); await time.waitFor({state: 'detached'}); await quiet(t, d, 'a created schedule');
    assert.deepEqual(st.writes.map(w => w[0]), ['schedule']);
  }},
  {...spec, name: 'card forms: the plan comment and a plan edit ask before they go', fn: async t => {
    const st = await card(t, {status: 'plan_ready', plan: {state: 'ready', revision: 1, draft: {steps: ['Change the sum'], files: ['app.rs'], checks: ['Run the tests']}}}), {d} = st;
    await st.open(); await quiet(t, d, 'an unread plan');
    // The plan is outside the card tabs, so only another card, view or project removes it.
    const comment = drawer(t).getByLabel('Decision comment (required to reject)'); await comment.fill(TEXT);
    await keeps(t, d, 'card plan', async () => assert.equal(await comment.inputValue(), TEXT), {tab: false});
    await comment.fill(''); await drawer(t).getByRole('button', {name: 'Edit plan'}).click(); await quiet(t, d, 'an unchanged plan edit');
    const steps = drawer(t).getByRole('form', {name: 'Edit card plan'}).getByLabel('Steps'); await steps.fill(TEXT);
    await keeps(t, d, 'card plan', async () => assert.equal(await steps.inputValue(), TEXT), {tab: false});
    const n = d.seen.length; await drawer(t).getByRole('button', {name: 'Cancel edit'}).click(); await settle(t); assert.equal(d.seen.length, n + 1); assert.equal(await steps.inputValue(), TEXT);
    d.mode = 'accept'; await drawer(t).getByRole('button', {name: 'Cancel edit'}).click(); await settle(t); assert.equal(await steps.count(), 0); await quiet(t, d, 'a discarded plan edit');
  }},
  {...spec, name: 'card forms: the run settings of the worktree ask before they go', fn: async t => {
    const st = await card(t), {d} = st;
    await fake(t).json('GET /api/git/branches', []);
    await st.open(); await quiet(t, d, 'unread run settings'); await t.inspect('Workspace');
    const use = drawer(t).locator('[data-override-worktree]'); await use.waitFor(); await group(t, 'Overview').click(); await settle(t); assert.deepEqual(d.seen, [], 'unchanged run settings asked');
    await t.inspect('Workspace'); await use.check();
    await keeps(t, d, 'run settings', async () => assert.ok(await use.isChecked(), 'the choice was lost'));
    await show(use); await noOverflow(t); await t.shot(`run-settings-kept-${t.vpName}.png`);
    d.mode = 'accept'; await group(t, 'Overview').click(); await settle(t); await t.inspect('Workspace'); await use.waitFor(); assert.ok(!await use.isChecked());
    await use.check(); await drawer(t).locator('[data-override-save]').click(); await drawer(t).locator('[data-override-form]').getByText('Saved.', {exact: true}).waitFor();
    await quiet(t, d, 'saved run settings'); assert.deepEqual(st.writes.map(w => [w[0], w[1].worktree]), [['execution', true]]);
  }},
  {...spec, name: 'card plan: a newer plan keeps the typed text, shows what changed, and is not replaced before the next press', fn: async t => {
    const st = await card(t, {status: 'plan_ready', plan: {state: 'ready', revision: 1, draft: {steps: ['Change the sum'], files: ['app.rs'], checks: ['Run the tests']}}}), {d} = st, puts = [];
    await fake(t).route(['PATCH /api/cards/{card}/plan'], r => {
      const {revision, draft} = r.request().postDataJSON(); puts.push([revision, draft.steps, draft.files]);
      if (st.lost === 'before') return r.abort('connectionreset');
      if (st.card.status !== 'plan_ready' || revision !== st.card.plan.revision) return json(r, {error: 'The plan changed or is no longer waiting for review. Reload it and try again.'}, 409);
      st.card.plan = {...st.card.plan, revision: revision + 1, draft};
      return st.lost ? r.abort('connectionreset') : json(r, st.card.plan);
    });
    await st.open(); const form = drawer(t).getByRole('form', {name: 'Edit card plan'}), steps = form.getByLabel('Steps', {exact: true}), files = form.getByLabel('Files', {exact: true});
    const edit = () => drawer(t).getByRole('button', {name: 'Edit plan'}).click(), save = () => form.getByRole('button', {name: 'Save plan'}).click();
    await edit(); await steps.fill(TEXT);
    st.card.plan = {...st.card.plan, revision: 2, draft: {steps: ['Newer step'], files: ['app.rs', 'lib.rs'], checks: ['Run the tests']}};
    await save(); const note = form.locator('[data-edit-conflict]'); await note.waitFor({timeout: 5000});
    assert.deepEqual(puts.map(p => p[0]), [1], 'one press sent more than one save'); assert.equal(st.card.plan.draft.steps[0], 'Newer step');
    assert.equal(await steps.inputValue(), TEXT); assert.equal(await files.inputValue(), 'app.rs\nlib.rs', 'an untouched field did not follow the newer plan');
    assert.equal(await note.locator('[data-newer-field=Steps] pre').innerText(), 'Newer step'); assert.equal(await note.locator('[data-newer-field=Files]').getAttribute('data-kept'), 'false');
    assert.ok(await note.evaluate(e => e === document.activeElement), 'the focus did not move to the note'); assert.equal(await drawer(t).locator('[data-row-error]').count(), 0);
    await show(note); await noOverflow(t); await t.shot(`plan-conflict-${t.vpName}.png`);
    // The user can take the newer plan, after a question; the next press saves from the newer revision.
    await note.getByRole('button', {name: 'Use the newer version'}).click(); assert.match(d.seen.at(-1), /card plan/); assert.equal(await steps.inputValue(), TEXT);
    await form.getByRole('button', {name: 'Save plan'}).press('Enter'); await form.waitFor({state: 'detached'});
    assert.deepEqual(puts[1], [2, [TEXT], ['app.rs', 'lib.rs']]);
    // No answer: the result is not known, the text stays and nothing is sent again.
    await edit(); await steps.fill('Third'); st.lost = 'before'; await save();
    const error = drawer(t).locator('[data-card-plan] [data-row-error]'); await error.waitFor(); assert.match(await error.innerText(), /^Result not known\. The [\s\S]* again\. Your text is still here\.$/); assert.doesNotMatch(await error.innerText(), /not saved/i);
    assert.equal(await steps.inputValue(), 'Third'); assert.equal(puts.length, 3); await show(error); await noOverflow(t); await t.shot(`plan-unknown-${t.vpName}.png`);
    // The controller stored it, but the answer was lost: the plan is read again and the edit is complete.
    st.lost = 'after'; await save(); await form.waitFor({state: 'detached'}); assert.equal(puts.length, 4); await drawer(t).locator('[data-card-plan] li', {hasText: 'Third'}).waitFor();
    // Another user approves the plan during the edit: the text stays until the user cancels.
    await edit(); await steps.fill(TEXT); st.card.status = 'ready'; st.card.plan = {...st.card.plan, state: 'approved', revision: 5, approval_comment: ''};
    const closed = drawer(t).locator('[data-plan-closed]'); await closed.waitFor({timeout: 12000}); assert.equal(await steps.inputValue(), TEXT); assert.ok(await form.getByRole('button', {name: 'Save plan'}).isDisabled());
    await show(closed); await noOverflow(t); await t.shot(`plan-closed-${t.vpName}.png`);
    d.mode = 'accept'; await form.getByRole('button', {name: 'Cancel edit'}).click(); assert.equal(await form.count(), 0); assert.equal(puts.length, 4);
  }},
  {...spec, viewports: ['desktop'], boardMode: 'kanban', name: 'card forms: opening another tab of the same card from the board keeps the plan comment and does not ask', fn: async t => {
    const st = await card(t, {status: 'plan_ready', plan: {state: 'ready', revision: 1, draft: {steps: ['Change the sum'], files: ['app.rs'], checks: ['Run the tests']}}}), {d} = st;
    await t.open({view: 'board'}); const tile = t.page.locator(`[data-card="${st.card.id}"]`); await t.revealColumn('plan_ready'); await tile.click();
    const comment = drawer(t).getByLabel('Decision comment (required to reject)'); await comment.fill(TEXT);
    await tile.click(); await settle(t); assert.equal(await comment.inputValue(), TEXT, 'a press on the open card removed the comment');
    // Done needs the Workflow form, so the board opens that tab of the card.
    await tile.focus(); await t.page.keyboard.press('Space'); const live = t.page.locator('.k-wrap > [role=status]');
    for (let i = 0; i < 12 && !/status done\./.test(await live.innerText()); i++) { await t.page.keyboard.press('ArrowRight'); await t.page.waitForTimeout(50); }
    assert.match(await live.innerText(), /status done\./); await t.page.keyboard.press('Enter');
    await drawer(t).getByRole('tab', {name: /^Workflow/, selected: true}).waitFor({timeout: 3000});
    assert.deepEqual(d.seen, [], 'the plan stays mounted, but the page asked'); assert.equal(await comment.inputValue(), TEXT);
    // Another card, or none, still asks.
    await drawer(t).getByRole('button', {name: 'Close inspector'}).click(); await settle(t); assert.equal(d.seen.length, 1); assert.match(d.seen[0], /card plan/); assert.equal(await comment.inputValue(), TEXT);
  }},
  {...spec, name: 'a split without an answer says to check the child cards first and shows the current list', fn: async t => {
    const st = await card(t); st.lost = true; await st.open();
    const open = drawer(t).getByRole('button', {name: 'Split into child cards'}); await show(open); await open.click();
    const title = drawer(t).getByRole('form', {name: 'Child card assignments'}).getByLabel('Title'); await title.fill('One'); await drawer(t).getByLabel('Goal').fill('Goal'); await drawer(t).getByLabel('Deliverable').fill('File');
    await pick(t, 'Owner', /builder/); await drawer(t).getByRole('button', {name: 'Create child cards'}).click();
    const note = drawer(t).locator('form [data-row-error]'); await note.waitFor(); const text = await note.innerText();
    assert.match(text, /^Result not known\./); assert.match(text, /can exist already\. Check the list of child cards of this card first/); assert.doesNotMatch(text, /press Create again/);
    await drawer(t).getByRole('list', {name: 'Child cards'}).getByText('One', {exact: true}).waitFor({timeout: 3000});
    assert.equal(st.writes.length, 1); assert.equal(await title.inputValue(), 'One');
    await show(note); await noOverflow(t); await t.shot(`split-unknown-${t.vpName}.png`);
  }},
  {...spec, name: 'New card asks before a view change removes its text, and not when it is empty', fn: async t => {
    const d = dialogs(t); await t.open({view: 'board'});
    await t.page.getByRole('button', {name: 'New card', exact: true}).click(); await t.go('queue'); assert.deepEqual(d.seen, []);
    await t.go('board'); await t.page.getByRole('button', {name: 'New card', exact: true}).click();
    const title = t.page.locator('#new-card').getByLabel('Title'); await title.fill(TEXT); await t.go('queue');
    assert.equal(d.seen.length, 1, 'a view change did not ask'); assert.match(d.seen[0], /new card/); assert.equal(await title.inputValue(), TEXT);
    if (await t.page.locator('.rail.open').count()) { await t.page.keyboard.press('Escape'); await t.page.waitForTimeout(260); }
    d.mode = 'accept'; await t.go('queue'); assert.equal(await title.count(), 0);
  }},

  // ---------- no write from an old copy ----------
  {...spec, name: 'spending limits: a save does not remove a limit that another operator saved', fn: async t => {
    const st = await project(t), puts = [], row = {...NO_SPEND, daily_spend: NO_SPEND.spend, limits: {limit_usd: 20, daily_limit_usd: null, block_unpriced: false}};
    await fake(t).route(['GET /api/projects/{project}/spending', 'PUT /api/projects/{project}/spending'], r => {
      if (r.request().method() === 'PUT') { puts.push(r.request().postDataJSON()); row.limits = puts.at(-1); }
      return json(r, row);
    });
    await st.section('Spending limits');
    const total = t.page.getByLabel('Project limit (USD)', {exact: true}), daily = t.page.getByLabel('Daily project limit (USD)'), save = t.page.getByRole('button', {name: 'Save project limits'});
    await total.fill('50'); row.limits = {...row.limits, daily_limit_usd: 10};
    await save.click(); const note = t.page.locator('[data-draft-conflict]'); await note.waitFor({timeout: 3000});
    assert.deepEqual(puts, [], 'the form wrote over a newer limit'); assert.match(await note.innerText(), /daily limit \$10\.00/);
    assert.equal(await total.inputValue(), '50'); assert.equal(await daily.inputValue(), '10');
    await show(note); await noOverflow(t); await t.shot(`spending-conflict-${t.vpName}.png`);
    await save.click(); await t.page.getByText('Spending limits saved.').first().waitFor();
    assert.deepEqual(puts, [{limit_usd: 50, daily_limit_usd: 10, block_unpriced: false}]); assert.equal(await note.count(), 0);
    // The same limit changed on both sides: the edit stays and the second press replaces the saved value.
    await total.fill('60'); row.limits = {...row.limits, limit_usd: 40}; await save.click(); await note.waitFor();
    assert.match(await note.innerText(), /project limit \$40\.00/); assert.equal(await total.inputValue(), '60'); assert.equal(puts.length, 1);
    await save.click(); await note.waitFor({state: 'detached'}); await t.page.waitForTimeout(500); assert.equal(puts.length, 2); assert.equal(puts.at(-1).limit_usd, 60);
  }},
  {...spec, name: 'run budget and repository map: a poll with another saved value keeps the edit and shows the conflict', fn: async t => {
    const st = await project(t); await st.section('Project workflow');
    const run = t.page.getByRole('region', {name: 'Run budget', exact: true}), map = t.page.getByRole('region', {name: 'Repository map', exact: true});
    const turns = run.getByLabel('Model turns'), minutes = run.getByLabel('Minutes'), tokens = map.getByRole('spinbutton');
    await turns.fill('77'); await tokens.fill('1234'); st.settings.max_minutes = 30; await st.poll();
    assert.equal(await turns.inputValue(), '77', 'the edit was dropped'); assert.equal(await minutes.inputValue(), '30', 'an untouched field did not follow the saved value');
    assert.equal(await run.locator('[data-draft-conflict]').count(), 0);
    st.settings.max_turns = 150; st.settings.repo_map_budget = 2000; await st.poll();
    assert.equal(await turns.inputValue(), '77'); assert.equal(await tokens.inputValue(), '1234');
    assert.match(await run.locator('[data-draft-conflict]').innerText(), /model turns 150/); assert.match(await map.locator('[data-draft-conflict]').innerText(), /2000 tokens/);
    await show(run); await noOverflow(t); await t.shot(`run-budget-conflict-${t.vpName}.png`);
    await run.getByRole('button', {name: 'Reset'}).click(); assert.equal(await turns.inputValue(), '150'); assert.equal(await run.locator('[data-draft-conflict]').count(), 0);
    await map.getByRole('button', {name: 'Save map budget'}).click(); await map.getByText('Saved', {exact: true}).waitFor(); assert.equal(await map.locator('[data-draft-conflict]').count(), 0);
    // Clearing a limit that was never set is not an edit; clearing a set one stays until it is saved.
    await minutes.fill(''); st.settings.max_cost_usd = 5; await st.poll(); assert.equal(await minutes.inputValue(), ''); assert.equal(await run.getByLabel('Cost (USD)').inputValue(), '5');
    await run.getByRole('button', {name: 'Save run budget'}).click(); await run.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(st.writes, [{repo_map_budget: 1234}, {max_minutes: null}]);
  }},
  {...spec, name: 'session naming: another saved model is shown, keeps the edit, and is not replaced without a second press', fn: async t => {
    const st = await project(t), puts = []; let model = {provider_id: 'local', model: 'small'};
    await fake(t).json('GET /api/providers', [{id: 'local', name: 'Local models', model: 'large', models: ['small', 'medium'], enabled: true}]);
    await fake(t).route(['GET /api/settings/session-naming', 'PUT /api/settings/session-naming'], r => {
      if (r.request().method() === 'PUT') { puts.push(r.request().postDataJSON()); model = puts.at(-1).model; }
      return json(r, {model});
    });
    await st.section('Session naming');
    const panel = t.page.locator('section[aria-labelledby=naming-heading]'), save = panel.getByRole('button', {name: 'Save naming model'}), field = t.combo('Naming model');
    await panel.getByText('Local models / small', {exact: true}).waitFor(); await pick(t, 'Naming model', /medium/);
    model = {provider_id: 'local', model: 'large'}; if (!await save.isDisabled()) await save.click();
    const note = panel.locator('[data-draft-conflict]'); await note.waitFor({timeout: 8000});
    assert.deepEqual(puts, []); assert.equal(await field.inputValue(), 'medium'); await panel.getByText('Local models / large', {exact: true}).waitFor();
    await show(note); await noOverflow(t); await t.shot(`naming-conflict-${t.vpName}.png`);
    await panel.getByRole('button', {name: 'Discard changes'}).click(); assert.equal(await note.count(), 0); assert.ok(await save.isDisabled());
    await pick(t, 'Naming model', /medium/); assert.equal(await note.count(), 0, 'a new edit is not a conflict with the old base');
    await save.click(); await panel.getByText('Local models / medium', {exact: true}).waitFor(); assert.deepEqual(puts, [{model: {provider_id: 'local', model: 'medium'}}]); assert.equal(await note.count(), 0);
    // An untouched form follows the controller, so the operator can choose the value that the old copy still showed.
    model = null; await panel.getByText('Off by default', {exact: true}).waitFor({timeout: 9000});
    assert.ok(!await panel.getByLabel('Name new chats and sessions automatically').isChecked());
  }},
  {...spec, needs: ['cards'], name: 'review: a failed read of the destinations keeps the choice; a removed destination is named', fn: async t => {
    const row = t.data.cards.find(c => c.status === 'review'); if (!row) throw new Skip('needs a seeded review card');
    const upstream = {platform: 'gitlab', host: 'git.example.com', repository: 'team/app', roles: ['publish_target'], id: 'secondary-1', repository_key: 'upstream:gitlab:git.example.com/team/app', credential_stored: true};
    let rows = [upstream], fail = false, reads = 0;
    await fake(t).route(['GET /api/cards/{card}/review/comments'], r => json(r, {attempt_id: 'attempt-1', patch: 'diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-1\n+2\n', truncated: false,
      checks: {regression: 'passed', base: 'passed', candidate_revision: 'a'.repeat(40)}, attempts: [{id: 'attempt-1', number: 1}], comments: [], history: [], publish_policy: 'approval', publish_requested: null, manual_rework: false}));
    await fake(t).route(['GET /api/projects/{project}/forge/upstreams'], r => { reads++; return fail ? json(r, {error: 'busy'}, 503) : json(r, rows); });
    await t.open(); await t.openDrawer(row.title); await t.inspect('Workflow');
    const review = t.page.getByRole('region', {name: 'Review', exact: true}), picker = review.getByRole('combobox', {name: 'Secondary destination'});
    await show(picker); await settle(t); await picker.click(); await t.page.getByRole('option', {name: /team\/app/}).waitFor(); await picker.press('Enter');
    const branch = review.getByText(/Push branch only on/); await branch.waitFor();
    const next = async () => { const n = reads + 1, end = Date.now() + 15000; while (reads < n && Date.now() < end) await t.page.waitForTimeout(100); await t.page.waitForTimeout(400); };
    fail = true; await next(); assert.equal(await branch.count(), 1, 'a failed read removed the chosen destination'); assert.match(await review.innerText(), /last list is shown/);
    await show(picker); await noOverflow(t); await t.shot(`review-destination-kept-${t.vpName}.png`);
    fail = false; rows = []; await next(); await next(); assert.equal(await branch.count(), 0);
    const note = review.locator('[data-destination-removed]'); assert.match(await note.innerText(), /git\.example\.com\/team\/app[\s\S]*primary upstream/); await show(note); await t.shot(`review-destination-removed-${t.vpName}.png`);
  }},

  // ---------- outcomes ----------
  {...spec, name: 'a publication policy save without an answer is not shown as a refusal', fn: async t => {
    const st = await project(t); await st.section('Project workflow'); const panel = t.page.getByRole('region', {name: 'Publication policy', exact: true});
    await panel.getByLabel('Publication mode').selectOption('approval'); st.abort = true; await panel.getByRole('button', {name: 'Save publication policy'}).click();
    const note = panel.locator('[data-row-error]'); await note.waitFor(); const text = await note.innerText();
    assert.match(text, /^Result not known\./); assert.doesNotMatch(text, /not saved|refused/i);
    await show(panel); await noOverflow(t); await t.shot(`policy-unknown-${t.vpName}.png`);
  }},
  {...spec, name: 'a worktree removal without an answer is not shown as a refusal', fn: async t => {
    const st = await card(t); let exists = true;
    await fake(t).json('GET /api/projects', t.data.projects.map(p => ({...p, directory: '/srv/project'})));
    await fake(t).route(['GET /api/git/branches'], r => json(r, [{name: `entropy/${st.card.id}`, current: false, head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: exists ? '/srv/wt' : null}]));
    await fake(t).route(['DELETE /api/cards/{card}/worktree'], r => r.abort('connectionreset'));
    await st.open(); await t.inspect('Workspace'); const w = t.page.locator('[data-card-worktree]'), remove = w.getByRole('button', {name: 'Remove worktree'});
    await remove.click(); await w.getByRole('button', {name: 'Confirm remove'}).click();
    const note = w.locator('[data-worktree-remove-error]'); await note.waitFor(); assert.match(await note.innerText(), /^Result not known\./); assert.doesNotMatch(await note.innerText(), /Not removed/);
    await show(note); await noOverflow(t); await t.shot(`worktree-unknown-${t.vpName}.png`);
    // The list is read again: a removal that did finish shows no worktree.
    exists = false; await remove.click(); await w.getByRole('button', {name: 'Confirm remove'}).click(); await w.locator('[data-no-worktree]').waitFor({timeout: 5000});
  }},
  {...spec, name: 'the contract does not warn about a check that has a recorded pass', fn: async t => {
    const st = await card(t);
    st.events = [{seq: 1, card_id: st.card.id, at, kind: 'completion.contract_set', detail: JSON.stringify(['unit-tests', 'lint'])}];
    st.checks = [{name: 'unit-tests', passed: true, revision: 'rev-1', recorded_at: at, card_id: st.card.id}];
    await st.open(); await t.inspect('Workflow'); const warn = t.page.locator('[data-uncounted-checks]').first(); await warn.waitFor();
    assert.match(await warn.innerText(), /does not record lint/); assert.doesNotMatch(await warn.innerText(), /unit-tests/);
    await show(warn); await noOverflow(t); await t.shot(`contract-recorded-${t.vpName}.png`);
  }},
  {...spec, needs: ['project', 'cards'], name: 'Reclaim lists the runs by the controller clock when the browser clock is behind', fn: async t => {
    const [a, b] = t.data.cards; if (!b) throw new Skip('needs two cards');
    const posts = [], ago = m => new Date(Date.now() - m * 60000).toISOString(), ahead = 20 * 60000;
    const run = (id, c, last) => ({id, card_id: c, attempt_id: `attempt-${id}`, worker: 'worker', state: 'active', terminal: null, failures: 0, started_at: ago(60), last_heartbeat: last});
    const runs = [run('run-silent', a.id, ago(24)), run('run-behind', b.id, ago(1))];
    await fake(t).route(['GET /api/runs'], r => r.fulfill({status: 200, contentType: 'application/json', headers: {'content-type': 'application/json', date: new Date(Date.now() + ahead).toUTCString()}, body: JSON.stringify(runs)}));
    await fake(t).route(['POST /api/runs/reclaim'], r => { posts.push(r.request().postDataJSON()); return json(r, {reclaimed: [], blocked: [], failed_runs: 2}); });
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click(); const rc = t.page.locator('section[aria-labelledby=rc-h]');
    await rc.locator('[data-reclaim-run]').first().waitFor();
    assert.deepEqual(await rc.locator('[data-reclaim-run]').evaluateAll(es => es.map(e => e.dataset.reclaimRun)), ['run-silent', 'run-behind'], 'the list leaves out a run that the controller marks');
    await rc.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`reclaim-clock-${t.vpName}.png`);
    await rc.getByRole('button', {name: 'Reclaim', exact: true}).click(); await rc.getByRole('button', {name: 'Confirm reclaim'}).click(); await rc.locator('[data-reclaimed]').waitFor(); assert.equal(posts.length, 1);
  }}
]);
