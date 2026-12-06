const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm783');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

async function mock(t, role = 'operator') {
  const card = {...t.data.cards[0], status: 'plan_ready', title: 'Plan mode fixture'};
  card.plan = {state: 'ready', revision: 1, draft: {steps: ['Change the sum'], files: ['app.rs'], checks: ['Run the unit tests']}};
  const calls = [], path = `/api/cards/${card.id}`;
  let settings = {publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, auto_triage: false, auto_review_profile: null};
  let execution = {revision: 4, plan_mode: null, auto_run: true};
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'reviewer', name: 'Rae', role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
    if (r.request().method() !== 'GET') {
      const payload = r.request().postDataJSON();
      calls.push(['settings', payload]); settings = {...settings, ...payload};
    }
    return json(r, settings);
  }, {url: `**/api/projects/${card.project_id}/settings`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
  await fake(t.page).route(['GET /api/cards/{card}/run-stream'], r => r.fulfill({status: 204}), {url: `**${path}/run-stream`});
  await fake(t.page).route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
    if (r.request().method() === 'PUT') {
      const payload = r.request().postDataJSON();
      calls.push(['execution', payload]); execution = {...payload, revision: 5};
    }
    return json(r, execution);
  }, {url: `**${path}/execution`});
  await fake(t.page).route(['PATCH /api/cards/{card}/plan'], r => {
    const payload = r.request().postDataJSON();
    calls.push(['edit', payload]); card.plan = {...card.plan, revision: card.plan.revision + 1, draft: payload.draft};
    return json(r, card.plan);
  }, {url: `**${path}/plan`});
  await fake(t.page).route(['POST /api/cards/{card}/plan/approve', 'POST /api/cards/{card}/plan/reject'], r => {
    const name = r.request().url().split('/').at(-1), payload = r.request().postDataJSON();
    calls.push([name, payload]); card.plan.revision++;
    if (name === 'approve') {
      card.status = 'review'; card.plan.state = 'approved'; card.plan.approval_comment = payload.comment;
    } else {
      card.plan.comment = payload.comment;
      card.plan.draft.steps = ['A different approach'];
    }
    return json(r, {status: card.status, card_state: card.status, error: null});
  }, {url: `**${path}/plan/*`});
  return {card, calls};
}

async function open(t, card) {
  await t.open();
  await t.openDrawer(card.title);
  return t.page.getByRole('region', {name: 'Plan', exact: true});
}

module.exports = suite('m783', [
  {name: 'm783 inspector edits a structured plan before approving its new revision', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t);
    const region = await open(t, card);
    await region.getByText('The card waits for plan approval.', {exact: false}).waitFor();
    assert.equal(await t.page.locator('[data-autorun-go]').count(), 0);
    await region.getByRole('button', {name: 'Edit plan'}).click();
    await region.getByRole('textbox', {name: 'Steps'}).fill('Read the source\nUse subtraction');
    await region.getByRole('button', {name: 'Save plan'}).click();
    await region.getByText('Use subtraction', {exact: true}).waitFor();
    await noOverflow(t);
    await t.shot(`m783-plan-${t.vpName}.png`);
    await region.getByRole('textbox', {name: /decision comment/i}).fill('Keep the API unchanged.');
    await region.getByRole('button', {name: 'Approve and run'}).click();
    await region.getByText('Approved plan, revision 3.').waitFor();
    assert.deepEqual(calls, [
      ['edit', {revision: 1, draft: {steps: ['Read the source', 'Use subtraction'], files: ['app.rs'], checks: ['Run the unit tests']}}],
      ['approve', {revision: 2, comment: 'Keep the API unchanged.'}],
    ]);
  }},
  {name: 'm783 rejection requires feedback and displays the new plan', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t);
    const region = await open(t, card);
    const reject = region.getByRole('button', {name: 'Reject plan'});
    await reject.waitFor();
    assert.ok(await reject.isDisabled());
    await region.getByRole('textbox', {name: /decision comment/i}).fill('Use another approach.');
    await reject.click();
    assert.deepEqual(calls, []);
    await region.getByRole('button', {name: 'Confirm rejection'}).click();
    await region.getByText('A different approach', {exact: true}).waitFor();
    assert.deepEqual(calls, [['reject', {revision: 1, comment: 'Use another approach.'}]]);
  }},
  {name: 'm783 a viewer can read the plan but cannot change it', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t, 'viewer');
    const region = await open(t, card);
    await region.getByText('Change the sum', {exact: true}).waitFor();
    for (const name of ['Edit plan', 'Approve and run', 'Reject plan']) {
      assert.ok(await region.getByRole('button', {name}).isDisabled());
    }
    assert.deepEqual(calls, []);
  }},
  {name: 'm783 project plan mode and the explicit card override save independently', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t, 'admin');
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Publication policy', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Plan mode', exact: true});
    await region.getByRole('checkbox', {name: 'Require a plan before changes'}).check();
    await region.getByRole('button', {name: 'Save plan mode'}).click();
    await t.go('board');
    await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name: 'Workspace', exact: true}).click();
    await t.page.getByRole('combobox', {name: 'Plan mode', exact: true}).selectOption('off');
    await t.page.getByRole('button', {name: 'Save run settings'}).click();
    await t.page.getByText('Saved.', {exact: true}).waitFor();
    assert.deepEqual(calls[0], ['settings', {plan_mode: true}]);
    assert.equal(calls[1][0], 'execution');
    assert.equal(calls[1][1].plan_mode, false);
    assert.equal(calls[1][1].auto_run, true);
  }},
]);
