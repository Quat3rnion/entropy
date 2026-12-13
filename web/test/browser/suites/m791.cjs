const {suite, assert, getJson, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm791');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const hash = 'a1'.repeat(32);
const recipe = {
  name: 'inspect', version: 2, description: 'Inspect the test host.',
  parameters: {item: {type: 'string'}, target: {type: 'host'}, key: {type: 'secret'}}
};

async function mock(t, role = 'operator') {
  const card = {...t.data.cards[0], status: 'review', title: 'Recipe: inspect', recipe: {
    name: recipe.name, version: recipe.version, hash, parameters: {item: 'report', target: 'test.internal', key: 'ops-key'}
  }};
  const base = `**/api/projects/${card.project_id}/recipes`, calls = [];
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required:true, env_forced:false, has_users:true, principal:{id:role, name:role, role}}));
  await fake(t.page).route(['GET /api/projects/{project}/recipes'], r => json(r, {recipes:[{...recipe, origin:'library'}]}), {url: base});
  await fake(t.page).route(['GET /api/projects/{project}/recipes/schedules'], r => json(r, []), {url: `${base}/schedules`});
  await fake(t.page).route(['GET /api/projects/{project}/recipes/references'], r => {
    calls.push('references');
    return json(r, {hosts:['test.internal'], secrets:['ops-key']});
  }, {url: `${base}/references`});
  await fake(t.page).route(['GET /api/projects/{project}/recipes/{name}'], r => json(r, {recipe, origin:'library', hash, source:'version = 2'}), {url: `${base}/inspect`});
  await fake(t.page).route(['POST /api/projects/{project}/recipes/{name}/run'], r => {
    calls.push(r.request().postDataJSON());
    return json(r, {card, outcome:{status:'review'}}, 201);
  }, {url: `${base}/inspect/run`});
  await fake(t.page).route(['POST /api/projects/{project}/recipes/{name}/schedule'], r => {
    calls.push(r.request().postDataJSON());
    return json(r, {
      id:'sch-recipe-test', project_id:card.project_id, enabled:true,
      target:{type:'recipe', name:recipe.name, parameters:{item:'report', target:'test.internal', key:'ops-key'}, fingerprint:hash, recipe_agents:['orchestrator']},
      kind:{type:'interval', seconds:3600}, next_at:'2026-12-12T00:00:00Z', last_at:null
    }, 201);
  }, {url: `${base}/inspect/schedule`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
  await fake(t.page).route(['GET /api/cards/{card}/recipe'], r => json(r, {pin:card.recipe, progress:[
    {id:'prompt', kind:'step', evidence:{state:'passed', output:'Fixture result'}},
    {id:'check:missing', kind:'check', evidence:{state:'not_run'}},
    {id:'check:print', kind:'check', evidence:{state:'passed', exit_code:0, output:'check output'}}
  ]}), {url: `**/api/cards/${card.id}/recipe`});
  return {card, calls};
}

async function pick(t, label, value) {
  const input = t.page.getByRole('combobox', {name:label, exact:true});
  await input.evaluate(el => el.scrollIntoView({block:'center', behavior:'instant'}));
  await input.click();
  await input.fill(value.slice(0, 3));
  await t.page.getByRole('option', {name:new RegExp(value)}).waitFor();
  await input.press('Enter');
  assert.equal(await input.inputValue(), value);
}

module.exports = suite('m791', [
  {name: '5.13: recipe interval has a time example before creation', viewports: ['desktop', 'mobile'], needs: ['cards'], noWaitRows: true, fn: async t => {
    await mock(t); await t.open({view: 'recipes'}); await pick(t, 'Recipe', 'inspect');
    const input = t.page.getByLabel('Interval in seconds');
    await input.fill('90');
    const example = t.page.getByText('Example first run for this interval:', {exact: false});
    assert.match(await example.innerText(), /Local:.*UTC:/);
    await input.fill('0'); assert.equal(await example.count(), 0);
    await noOverflow(t);
  }},
  {name:'Unsaved recipe: Cancel keeps the draft, Discard leaves the editor', needs:['cards'], fn:async t => {
    await mock(t);
    await t.open({view:'recipes'});
    await t.page.getByRole('button', {name:'New library recipe'}).click();
    const source = t.page.getByLabel('Recipe TOML');
    await source.fill('name = "unsaved"');
    const board = t.page.locator('#view-board');
    t.page.once('dialog', dialog => dialog.dismiss());
    await board.click();
    assert.equal(await source.inputValue(), 'name = "unsaved"');
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'recipes');
    t.page.once('dialog', dialog => dialog.accept());
    await board.click();
    await t.page.locator('.board-panel').waitFor();
    await t.go('recipes');
    await t.page.getByRole('button', {name:'New library recipe'}).click();
    assert.notEqual(await source.inputValue(), 'name = "unsaved"');
  }},
  {name:'m791 loaded parameter choices create a pinned recipe card with honest check evidence', needs:['cards'], viewports:['desktop', 'mobile'], fn:async t => {
    const {calls} = await mock(t);
    await t.open({view:'recipes'});
    await pick(t, 'Recipe', 'inspect');
    await t.page.getByRole('textbox', {name:'item'}).fill('report');
    assert.ok(await t.page.getByRole('button', {name:'Run recipe', exact:true}).isDisabled());
    await pick(t, 'target', 'test.internal');
    await pick(t, 'key', 'ops-key');
    await noOverflow(t);
    await t.shot(`m791-recipes-${t.vpName}.png`);
    await t.page.getByRole('button', {name:'Run recipe', exact:true}).click();
    assert.deepEqual(calls, ['references', {parameters:{item:'report', key:'ops-key', target:'test.internal'}, hash, start:true}]);
    await t.page.getByRole('button', {name:'Open recipe card'}).click();
    const run = t.page.locator('[data-recipe-run]');
    await run.getByRole('heading', {name:'Recipe: inspect · v2'}).waitFor();
    assert.match(await run.innerText(), new RegExp(hash));
    assert.equal(await run.locator('[data-recipe-step="check:missing"] .state').innerText(), 'not_run');
    assert.match(await run.locator('[data-recipe-step="check:print"]').innerText(), /Exit code: 0/);
    await noOverflow(t);
  }},
  {name:'m791 scheduling sends the displayed recipe hash so a stale review cannot be scheduled', needs:['cards'], fn:async t => {
    const {calls} = await mock(t);
    await t.open({view:'recipes'});
    await pick(t, 'Recipe', 'inspect');
    await t.page.getByRole('textbox', {name:'item'}).fill('report');
    await pick(t, 'target', 'test.internal');
    await pick(t, 'key', 'ops-key');
    await t.page.getByRole('button', {name:'Schedule recipe', exact:true}).click();
    await t.page.getByText('Recipe schedule created.', {exact:false}).waitFor();
    assert.deepEqual(calls, [
      'references',
      {parameters:{item:'report', key:'ops-key', target:'test.internal'}, kind:{type:'interval', seconds:3600}, hash}
    ]);
    await noOverflow(t);
  }},
  {name:'m791 viewer can view recipes but cannot run, edit, or load secret references', needs:['cards'], fn:async t => {
    const {calls} = await mock(t, 'viewer');
    await t.open({view:'recipes'});
    await pick(t, 'Recipe', 'inspect');
    await t.page.getByRole('button', {name:'Run recipe', exact:true}).waitFor();
    for (const name of ['Run recipe', 'Edit library recipe', 'Schedule recipe', 'New library recipe']) {
      assert.ok(await t.page.getByRole('button', {name, exact:true}).isDisabled());
    }
    assert.deepEqual(calls, []);
  }},
  {name:'AI-11: a scratch recipe exposes typed parameters and enables run and schedule', needs:['project'], viewports:['desktop', 'mobile'], fn:async t => {
    if (process.env.SCRATCH_FIXTURES !== '1') throw new Skip('needs the fixture-report recipe from scratch.sh');
    await t.open({view:'recipes'});
    await pick(t, 'Recipe', 'fixture-report');
    const report = t.page.getByRole('textbox', {name:'report', exact:true});
    const run = t.page.getByRole('button', {name:'Run recipe', exact:true});
    const draft = t.page.getByRole('button', {name:'Create draft card', exact:true});
    const schedule = t.page.getByRole('button', {name:'Schedule recipe', exact:true});
    await report.waitFor();
    assert.equal(await t.combo('detail').inputValue(), 'brief');
    for (const button of [run, draft, schedule]) assert.ok(await button.isDisabled());

    await report.fill('scheduler.txt');
    await pick(t, 'detail', 'full');
    for (const button of [run, draft, schedule]) assert.ok(await button.isEnabled());

    const interval = t.page.getByRole('spinbutton', {name:'Interval in seconds'});
    await interval.fill('0');
    assert.ok(await schedule.isDisabled());
    assert.ok(await run.isEnabled());
    await interval.fill('7200');
    assert.ok(await schedule.isEnabled());
    await noOverflow(t);
  }},
  // The controller ships bundled runbook recipes (18bf3be), so the live catalog is not empty. The page must list exactly what the controller
  // returns: "No recipes." for an empty catalog, otherwise every recipe name as a choice in the Recipe select.
  {name:'m791 live read-only catalog lists the recipes the controller has, or reports no recipes', needs:['project'], fn:async t => {
    const listed = (await getJson(`${t.BASE}api/projects/${encodeURIComponent(t.data.projectId)}/recipes`)).recipes;
    await t.open({view:'recipes'});
    if (!listed.length) await t.page.getByText('No recipes.', {exact:false}).waitFor();
    else {
      assert.equal(await t.page.getByText('No recipes.', {exact:false}).count(), 0, 'the page says No recipes while the controller has some');
      const input = t.page.getByRole('combobox', {name:'Recipe', exact:true}); await input.click();
      const opts = t.page.getByRole('listbox').getByRole('option'); await opts.first().waitFor();
      const shown = await opts.allInnerTexts();
      assert.equal(shown.length, listed.length, shown.join(' | '));
      for (const r of listed) assert.ok(shown.some(o => o.includes(r.name)), `${r.name} is not offered: ${shown.join(' | ')}`);
      await t.page.keyboard.press('Escape');
    }
    await noOverflow(t);
  }},
]);
