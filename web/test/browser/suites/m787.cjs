const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm787');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const patch = (model) => `diff --git a/calc.txt b/calc.txt\n--- a/calc.txt\n+++ b/calc.txt\n@@ -1 +1 @@\n-base\n+${model}\n`;

async function mock(t, role, state, edits = false) {
  const card = {...t.data.cards[0], title:'Best-of fixture', status:edits ? 'blocked' : state ? 'paused' : 'ready', plan:undefined}; // no plan: the controller omits the field (skip_serializing_if), it never sends null
  const path = `**/api/cards/${card.id}`;
  const calls = [];
  const verified = [
    {id:'attempt-a', status:'verified', model:'model-a', checks:{regression:'passed', base:'passed', shared_tree:'failed'}, patch:patch('model-a'),
      spend:{known_usd:0.25, priced_calls:2, unpriced_calls:0}, duration_ms:1250},
    {id:'attempt-b', status:'verified', model:'model-b', checks:{regression:'passed'}, patch:patch('model-b'),
      spend:{known_usd:0, priced_calls:0, unpriced_calls:3}, duration_ms:3200},
  ];
  const group = {id:'batch-1', state:'awaiting_pick', attempts:verified};
  let batch = state ? group : null;
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required:true, env_forced:false, has_users:true, principal:{id:role, name:role, role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards:[card], decisions:[]}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/projects/{project}/agents'], r => json(r, [{name:'Builder', model:'model-b'}]), {url: `**/api/projects/${card.project_id}/agents`});
  await fake(t.page).route(['GET /api/projects/{id}/spending/cards'], r => json(r,
    edits ? {[card.id]:{paused:'Card limit reached.', paused_attempts_with_edits:1}} : {}), {url: `**/api/projects/${card.project_id}/spending/cards`});
  await fake(t.page).route(['GET /api/providers'], r => json(r, [{id:'p1', name:'Mock', enabled:true, model:'model-a'}]));
  await fake(t.page).route(['GET /api/model-routes'], r => json(r, [{key:'alternate', primary:{provider_id:'p1', model:'model-b'}}]));
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: path});
  await fake(t.page).route(['GET /api/cards/{card}/children'], r => json(r, {children:[]}), {url: `${path}/children`});
  await fake(t.page).route(['GET /api/cards/{id}/spending'], r => {
    const paused = edits ? {paused:'Card limit reached.', paused_attempts_with_edits:1} : {};
    return json(r, {limits:{limit_usd:10}, spend:{known_usd:3, priced_calls:1, unpriced_calls:0}, ...paused});
  }, {url: `${path}/spending`});
  await fake(t.page).route(['POST /api/cards/{id}/spending/resume'], r => {
    calls.push('resumed');
    return json(r, {resumed:true});
  }, {url: `${path}/spending/resume`});
  await fake(t.page).route(['GET /api/cards/{card}/best-of', 'POST /api/cards/{card}/best-of'], r => {
    if (r.request().method() === 'POST') {
      calls.push(r.request().postDataJSON());
      batch = group; card.status = 'paused';
    }
    return json(r, batch);
  }, {url: `${path}/best-of`});
  await fake(t.page).route(['POST /api/cards/{card}/best-of/pick'], r => {
    const data = r.request().postDataJSON();
    calls.push(data);
    if (!data.confirmation) return json(r, {confirmation:'pick-token'});
    card.status = 'review';
    batch = {...group, state:'selected', attempts:verified.map((a, i) => ({...a, status:i ? 'archived' : 'selected'}))};
    return json(r, batch);
  }, {url: `${path}/best-of/pick`});
  await t.open();
  await t.openDrawer(card.title);
  return {calls, dialog:() => t.page.getByRole('dialog')};
}

module.exports = suite('m787', [
  {name:'m787 configure attempts, compare sealed results, and confirm exactly one candidate', viewports:['desktop','mobile'], needs:['cards'], fn:async t => {
    const {calls, dialog} = await mock(t, 'operator');
    await t.page.getByRole('button', {name:'Start best-of', exact:true}).click();
    await dialog().getByText('Remaining card budget: $7.00. The attempts share this limit.').waitFor();
    const choose = async (name, query, option) => {
      await dialog().getByRole('combobox', {name}).fill(query);
      await dialog().getByRole('option', {name:option}).click();
    };
    await choose('Agent profile for attempt 1', 'buil', /Builder/);
    await choose('Model or route for attempt 1', 'model-a', /model-a \u00b7 Mock/);
    await choose('Model or route for attempt 2', 'alternate', /Route alternate/);
    await dialog().getByRole('button', {name:'Start 2 attempts'}).click();
    await t.page.getByRole('dialog', {name:'Compare attempts'}).waitFor();
    assert.match(calls[0].request_id, /^[\da-f-]{36}$/);
    assert.deepEqual(calls[0].attempts, [{agent:'Builder', model:{provider_id:'p1', model:'model-a'}}, {route:'alternate'}]);
    const first = dialog().getByRole('article', {name:'Attempt 1'});
    const second = dialog().getByRole('article', {name:'Attempt 2'});
    await first.getByText('$0.25', {exact:true}).waitFor();
    await second.getByText('3 calls unpriced', {exact:true}).waitFor();
    await first.getByText('Regression: passed. Base: passed. Shared tree: failed.', {exact:true}).waitFor();
    assert.equal(await first.locator('[data-shared-tree-hint]').count(), 1);
    await second.getByText('Regression: passed. Base: not_run. Shared tree: not_run.', {exact:true}).waitFor();
    assert.equal(await second.locator('[data-shared-tree-hint]').count(), 0);
    assert.match(await first.locator('pre.udiff').innerText(), /\+model-a/);
    assert.match(await second.locator('pre.udiff').innerText(), /\+model-b/);
    const [a,b] = await Promise.all([first.boundingBox(), second.boundingBox()]);
    if (t.vpName === 'desktop') assert.ok(b.x > a.x && Math.abs(b.y - a.y) < 1, JSON.stringify({a,b}));
    else assert.ok(b.y > a.y);
    await noOverflow(t);
    await t.shot(`m787-compare-${t.vpName}.png`);
    await first.getByRole('button', {name:'Pick attempt 1'}).click();
    await dialog().getByText(/cannot be published/).waitFor();
    assert.deepEqual(calls.slice(1), [{attempt_id:'attempt-a'}]);
    await dialog().getByRole('button', {name:'Confirm attempt 1'}).click();
    await t.page.getByText('Best-of attempt moved to review.', {exact:true}).waitFor();
    assert.deepEqual(calls[2], {attempt_id:'attempt-a', confirmation:'pick-token'});
    await t.page.getByRole('button', {name:'Compare attempts (2)'}).click();
    await dialog().locator('[data-best-of-attempt=archived]').waitFor();
  }},
  {name:'m787 a viewer can compare but not pick', needs:['cards'], fn:async t => {
    const {calls, dialog} = await mock(t, 'viewer', true);
    await t.page.getByRole('button', {name:'Compare attempts (2)'}).click();
    assert.ok(await dialog().getByRole('button', {name:'Pick attempt 1'}).isDisabled());
    assert.equal(calls.length, 0);
  }},
  {name:'m787 warns before resuming with unsealed edits', needs:['cards'], fn:async t => {
    const {calls, dialog} = await mock(t, 'operator', true, true);
    await t.advancedOptions();
    await t.page.getByRole('button', {name:'Resume once', exact:true}).click();
    await dialog().getByText("This attempt's unsaved edits will be discarded.", {exact:true}).waitFor();
    assert.equal(calls.length, 0);
    await dialog().getByRole('button', {name:'Resume once and discard edits'}).click();
    await dialog().waitFor({state:'hidden'});
    await t.page.getByText('The card can make one provider request.', {exact:true}).waitFor();
    assert.deepEqual(calls, ['resumed']);
  }},
]);
