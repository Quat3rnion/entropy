const {suite, assert} = require('../lib.cjs');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const planner = {route:'architect'};
const editor = {provider_id:'fixture', model:'editor-model'};
const plans = [{phase:'planner', model:'planner-model', window:50000}, {phase:'editor', model:'editor-model', window:12000}];
const at = '2026-12-02T12:00:00Z';

async function mock(t, role = 'operator', running = false) {
  const card = {...t.data.cards[0], title:'Planner and editor fixture', status:running ? 'running' : 'ready', plan:null};
  const path = `**/api/cards/${card.id}`;
  const profile = {name:'worker', scope:{project:card.project_id}, system_prompt:'Follow the task.', soul_md:'', tool_allow:[], model:''};
  const calls = [];
  let execution = {revision:1};
  await t.page.route('**/api/auth/state', r => json(r, {required:true, has_users:true, principal:{id:role, name:role, role}}));
  await t.page.route('**/api/board?*', r => json(r, {cards:[card], decisions:[]}));
  await t.page.route(`**/api/projects/${card.project_id}/cards`, r => json(r, [card]));
  await t.page.route(`**/api/projects/${card.project_id}/agents`, r => json(r, [profile]));
  await t.page.route('**/api/providers', r => json(r, [{id:'fixture', name:'Fixture', enabled:true, model:'default', models:['editor-model']}]));
  await t.page.route('**/api/providers/fixture/auth', r => json(r, {status:'not_required'}));
  await t.page.route('**/api/model-routes', r => json(r, [
    {key:'architect', project_id:card.project_id, primary:{provider_id:'fixture', model:'planner-model'}, fallbacks:[]},
    {key:'foreign', project_id:'another-project', primary:{provider_id:'fixture', model:'hidden'}, fallbacks:[]},
  ]));
  await t.page.route('**/api/agents/phase-models', r => {
    const patch = r.request().postDataJSON();
    calls.push(patch); Object.assign(profile, patch);
    return json(r, profile);
  });
  await t.page.route(path, r => json(r, card));
  await t.page.route(`${path}/execution`, r => {
    if (r.request().method() === 'PUT') {
      const patch = r.request().postDataJSON();
      calls.push(patch); execution = {...patch, revision:2};
    }
    return json(r, execution);
  });
  if (running) {
    await t.page.route(`${path}/transcript`, r => json(r, {
      session:{id:'session-phase', status:'running'},
      runs:['session-phase'],
      entries:plans.flatMap((model, i) => [
        {at, role:'run_model', text:JSON.stringify(model)}, {at, role:'assistant', text:i === 0 ? 'Change the sum.' : 'Changed the sum.'},
      ]),
    }));
    await t.page.route(`${path}/run-stream`, r => {
      const event = (kind, data) => `event: ${kind}\ndata: ${JSON.stringify(data)}\n\n`;
      return r.fulfill({status:200, contentType:'text/event-stream', body:
        event('session_started', {session_id:'session-phase'})
        + event('run_model', plans[0]) + event('delta', 'Change the sum.')
        + event('context', {tokens:2000, window:50000})
        + event('run_model', plans[1]) + event('delta', 'Changed the sum.')
        + event('context', {tokens:1500, window:12000})
        + event('done', {status:'review'}),
      });
    });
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
  {name:'m789 operator settings change phase models without changing agent identity', needs:['cards'], fn:async t => {
    const {card, calls} = await mock(t);
    await t.open({view:'settings'});
    await t.page.getByRole('button', {name:'Agents', exact:true}).click();
    await t.page.getByRole('button', {name:'Set phase models for project agent worker'}).click();
    await pick(t, 'Planner model', 'arch', /Route architect/);
    await pick(t, 'Editor model', 'editor', /Fixture \/ editor-model/);
    await t.page.getByRole('button', {name:'Save phase models'}).click();
    await t.page.getByText('Planner: Route architect · Editor: editor-model', {exact:true}).waitFor();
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
