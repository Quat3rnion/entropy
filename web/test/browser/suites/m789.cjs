const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm789');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const planner = {route:'architect'};
const editor = {provider_id:'fixture', model:'editor-model'};
const plans = [{phase:'planner', model:'planner-model', window:50000}, {phase:'editor', model:'editor-model', window:12000}];
const at = '2026-12-02T12:00:00Z';

async function mock(t, role = 'operator', running = false) {
  const card = {...t.data.cards[0], title:'Planner and editor fixture', status:running ? 'running' : 'ready', plan:undefined}; // no plan: the controller omits the field (skip_serializing_if), it never sends null
  const path = `**/api/cards/${card.id}`;
  const profile = {name:'worker', scope:{project:card.project_id}, system_prompt:'Follow the task.', soul_md:'', tool_allow:[], model:''};
  const calls = [];
  let execution = {revision:1};
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required:true, env_forced:false, has_users:true, principal:{id:role, name:role, role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards:[card], decisions:[]}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/projects/{project}/agents'], r => json(r, [profile]), {url: `**/api/projects/${card.project_id}/agents`});
  await fake(t.page).route(['GET /api/providers'], r => json(r, [{id:'fixture', name:'Fixture', enabled:true, model:'default', models:['editor-model']}]));
  await fake(t.page).route(['GET /api/providers/{id}/auth'], r => json(r, {status:'not_required'}), {url: '**/api/providers/fixture/auth'});
  await fake(t.page).route(['GET /api/model-routes'], r => json(r, [
    {key:'architect', project_id:card.project_id, primary:{provider_id:'fixture', model:'planner-model'}, fallbacks:[]},
    {key:'foreign', project_id:'another-project', primary:{provider_id:'fixture', model:'hidden'}, fallbacks:[]},
  ]));
  await fake(t.page).route(['PATCH /api/agents/phase-models'], r => {
    const patch = r.request().postDataJSON();
    calls.push(patch); Object.assign(profile, patch);
    return json(r, profile);
  });
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: path});
  await fake(t.page).route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
    if (r.request().method() === 'PUT') {
      const patch = r.request().postDataJSON();
      calls.push(patch); execution = {...patch, revision:2};
    }
    return json(r, execution);
  }, {url: `${path}/execution`});
  if (running) {
    await fake(t.page).route(['GET /api/cards/{card}/transcript'], r => json(r, {
      session:{id:'session-phase', status:'running'},
      runs:['session-phase'],
      entries:plans.flatMap((model, i) => [
        {at, role:'run_model', text:JSON.stringify(model)}, {at, role:'assistant', text:i === 0 ? 'Change the sum.' : 'Changed the sum.'},
      ]),
    }), {url: `${path}/transcript`});
    await fake(t.page).route(['GET /api/cards/{card}/run-stream'], r => {
      const event = (kind, data) => `event: ${kind}\ndata: ${JSON.stringify(data)}\n\n`;
      return r.fulfill({status:200, contentType:'text/event-stream', body:
        event('session_started', {session_id:'session-phase'})
        + event('run_model', plans[0]) + event('delta', 'Change the sum.')
        + event('context', {tokens:2000, window:50000})
        + event('run_model', plans[1]) + event('delta', 'Changed the sum.')
        + event('context', {tokens:1500, window:12000})
        + event('done', {status:'review'}),
      });
    }, {url: `${path}/run-stream`});
  }
  return {card, calls};
}

async function pick(t, name, query, option) {
  const input = t.page.getByRole('combobox', {name, exact:true});
  await input.evaluate(el => el.scrollIntoView({block:'center', behavior:'instant'}));
  await t.page.waitForTimeout(150); // a scroll after the list opened closes it by design (README)
  await input.click();
  await input.fill(query);
  await t.page.getByRole('option', {name:option}).waitFor();
  await input.press('Enter');
  assert.match(await input.inputValue(), option);
}

module.exports = suite('m789', [
  {name:'m789 card phase models use searchable choices and save for an operator', needs:['cards'], viewports:['desktop', 'mobile'], fn:async t => {
    const {card, calls} = await mock(t);
    await t.open();
    await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name:'Workspace', exact:true}).click();
    await pick(t, 'Planner model', 'arch', /Route architect/);
    await pick(t, 'Editor model', 'editor', /Fixture \/ editor-model/);
    await t.page.getByRole('button', {name:'Save run settings'}).click();
    await t.page.getByText('Saved.', {exact:true}).waitFor();
    assert.deepEqual(calls.map(({planner_model, editor_model}) => [planner_model, editor_model]), [[planner, editor]]);
    await noOverflow(t);
    await t.shot(`m789-card-models-${t.vpName}.png`);
  }},
  {name:'m789 operator settings change phase models without changing agent identity', viewports:['desktop', 'mobile'], needs:['cards'], fn:async t => {
    const {card, calls} = await mock(t);
    await t.open({view:'settings'});
    await t.page.getByRole('button', {name:'Agents', exact:true}).click();
    await t.page.getByRole('button', {name:'Set phase models for project agent worker'}).click();
    const dialog = t.page.getByRole('dialog', {name:'Phase models for worker'});
    assert.ok(await dialog.isVisible(), 'Phase model changes belong in a named modal.');
    await pick(t, 'Planner model', 'arch', /Route architect/);
    await pick(t, 'Editor model', 'editor', /Fixture \/ editor-model/);
    t.page.once('dialog', d => d.dismiss()); await dialog.getByRole('button', {name:'Cancel'}).click();
    await t.shot(`agent-phase-models-${t.vpName}.png`);
    await t.page.getByRole('button', {name:'Save phase models'}).click();
    await t.page.getByText('Planner: Route architect · Editor: editor-model', {exact:true}).waitFor();
    assert.ok(await t.page.getByRole('button', {name:'Set phase models for project agent worker'}).evaluate(el => el === document.activeElement));
    assert.deepEqual(calls, [{name:'worker', scope:{project:card.project_id}, planner_model:planner, editor_model:editor}]);
  }},
  {name:'m789 viewer cannot change card phase selections', needs:['cards'], fn:async t => {
    const {card, calls} = await mock(t, 'viewer');
    await t.open();
    await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name:'Workspace', exact:true}).click();
    const input = t.page.getByRole('combobox', {name:'Planner model'});
    await input.waitFor();
    assert.ok(await input.isDisabled());
    assert.ok(await t.page.getByRole('button', {name:'Save run settings'}).isDisabled());
    assert.deepEqual(calls, []);
  }},
  {name:'m789 live run and transcript show each phase and model; the meter switches to the editor', needs:['cards'], fn:async t => {
    const {card} = await mock(t, 'operator', true);
    await t.open();
    await t.openDrawer(card.title);
    const live = t.page.locator('[data-card-live]'), transcript = t.page.locator('[data-card-transcript]');
    for (const region of [live, transcript]) {
      await region.getByText('Planner · planner-model', {exact:true}).waitFor();
      await region.getByText('Editor · editor-model', {exact:true}).waitFor();
    }
    assert.equal(await live.getByRole('meter').getAttribute('aria-valuemax'), '12000');
    assert.equal(await live.getByText('Changed the sum.', {exact:true}).count(), 1);
  }},
]);
