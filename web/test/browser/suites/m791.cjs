const {suite, assert} = require('../lib.cjs');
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
  await t.page.route('**/api/auth/state', r => json(r, {required:true, has_users:true, principal:{id:role, name:role, role}}));
  await t.page.route(base, r => json(r, {recipes:[{...recipe, origin:'library'}]}));
  await t.page.route(`${base}/schedules`, r => json(r, []));
  await t.page.route(`${base}/references`, r => {
    calls.push('references');
    return json(r, {hosts:['test.internal'], secrets:['ops-key']});
  });
  await t.page.route(`${base}/inspect`, r => json(r, {recipe, origin:'library', hash, source:'version = 2'}));
  await t.page.route(`${base}/inspect/run`, r => {
    calls.push(r.request().postDataJSON());
    return json(r, {card, outcome:{status:'review'}}, 201);
  });
  await t.page.route(`**/api/cards/${card.id}`, r => json(r, card));
  await t.page.route(`**/api/cards/${card.id}/recipe`, r => json(r, {pin:card.recipe, progress:[
    {id:'prompt', kind:'step', evidence:{state:'passed', output:'Fixture result'}},
    {id:'check:missing', kind:'check', evidence:{state:'not_run'}},
    {id:'check:print', kind:'check', evidence:{state:'passed', exit_code:0, output:'check output'}}
  ]}));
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
  {name:'m791 live read-only empty catalog reports no recipes', needs:['project'], fn:async t => {
    await t.open({view:'recipes'});
    await t.page.getByText('No recipes.', {exact:false}).waitFor();
    await noOverflow(t);
  }},
]);
