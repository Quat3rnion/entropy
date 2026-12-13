const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm790');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

async function mock(t, role = 'operator', errorStatus) {
  const card = {...t.data.cards[0], title:'Environment fixture', status:'ready'};
  const base = `**/api/projects/${card.project_id}/environment`;
  const route = `**/api/cards/${card.id}`;
  const build = {state:'ready', revision:'b'.repeat(64), log:'Setup completed.\n', size:1234};
  const calls = [];
  let rows = [{id:'env-1', name:'Rust toolchain', image:'alpine:3.23', setup:'true', build, last_used:'2026-12-02T12:00:00Z'}];
  let project = null, selection = null;
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required:true, env_forced:false, has_users:true, principal:{id:role, name:role, role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards:[card], decisions:[]}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: route});
  await fake(t.page).route(['GET /api/projects/{project}/environments', 'POST /api/projects/{project}/environments'], r => {
    if (errorStatus) return r.fulfill({status:errorStatus, contentType:'application/json', body:JSON.stringify({error:'Fixture refused the read.'})});
    if (r.request().method() === 'POST') {
      const data = r.request().postDataJSON(); calls.push(['create', data]);
      const row = {id:'env-2', ...data}; rows.push(row); return json(r, row);
    }
    return json(r, rows);
  }, {url: `${base}s`});
  await fake(t.page).route(['GET /api/projects/{project}/environments/secret-refs'], r => json(r, ['stored-token']), {url: `${base}s/secret-refs`});
  await fake(t.page).route(['PUT /api/projects/{project}/environments/{id}'], r => {
    const data = r.request().postDataJSON(); calls.push(['edit', data]); Object.assign(rows[1], data);
    return json(r, rows[1]);
  }, {url: `${base}s/env-2`});
  await fake(t.page).route(['POST /api/projects/{project}/environments/{id}/rebuild'], r => {
    calls.push(['rebuild']); rows[1].build = build; return json(r, {built:true});
  }, {url: `${base}s/env-2/rebuild`});
  await fake(t.page).route(['GET /api/projects/{project}/environment', 'PUT /api/projects/{project}/environment'], r => {
    if (r.request().method() === 'PUT') {
      project = r.request().postDataJSON().environment_id; calls.push(['project', project]);
    }
    return json(r, {environment_id:project});
  }, {url: base});
  await fake(t.page).route(['GET /api/cards/{card}/environment', 'PUT /api/cards/{card}/environment'], r => {
    if (r.request().method() === 'PUT') {
      selection = r.request().postDataJSON().environment_id; calls.push(['card', selection]);
    }
    return json(r, {
      environment_id:selection, project_environment_id:project,
      last_run:{backend:'docker', id:'env-1', name:'Rust toolchain', revision:build.revision},
    });
  }, {url: `${route}/environment`});
  return {card, calls};
}

async function openEnvironments(t) {
  await t.open({view:'settings'});
  await t.page.getByRole('navigation', {name:'Control Center sections'}).getByRole('button', {name:'Environments', exact:true}).click();
}

async function pick(t, label, search, option) {
  const input = t.page.getByRole('combobox', {name:label, exact:true});
  await input.evaluate(el => el.scrollIntoView({block:'center', behavior:'instant'}));
  await input.click();
  await input.fill(search);
  await t.page.getByRole('option', {name:option}).waitFor();
  await input.press('Enter');
}

module.exports = suite('m790', [
  {name:'Slow rebuild keeps board polling and admits another card action', needs:['cards'], fn:async t => {
    const {card, calls} = await mock(t);
    const gate = Promise.withResolvers();
    let builds = 0;
    await fake(t.page).route(['POST /api/projects/{project}/environments/{id}/rebuild'], async r => {
      builds++;
      await gate.promise;
      return json(r, {built:true});
    });
    await openEnvironments(t);
    try {
      await t.page.getByRole('button', {name:'Rebuild', exact:true}).click();
      await t.page.getByRole('button', {name:'Run setup', exact:true}).click();
      await t.page.locator('[data-pending-action]').waitFor({timeout:3000});
      assert.ok(await t.page.getByRole('button', {name:'Rebuild', exact:true}).isDisabled());
      const poll = t.page.waitForResponse(r => r.url().includes('/api/board?') && r.ok(), {timeout:9500});
      await poll;
      await t.go('board');
      await t.openDrawer(card.title);
      await t.inspect('Workspace');
      await pick(t, 'Card environment', 'Rust', /Rust toolchain/);
      await t.page.getByRole('button', {name:'Save card environment'}).click();
      await t.page.getByText(/Environment selection saved\./).waitFor();
      assert.deepEqual(calls, [['card', 'env-1']]);
      assert.equal(builds, 1);
    } finally { gate.resolve(); }
    await t.page.locator('[data-pending-action]').waitFor({state:'detached'});
  }},
  {name:'m790 manages environments and searches the project default', needs:['cards'], viewports:['desktop', 'mobile'], fn:async t => {
    const {calls} = await mock(t);
    await openEnvironments(t);
    await t.page.getByRole('button', {name:'Create environment'}).click();
    await t.page.getByLabel('Environment name').fill('Node checks');
    await t.page.getByLabel('Image reference').fill('alpine:3.23');
    await t.page.getByLabel('Setup script').fill('echo setup');
    await t.page.getByRole('checkbox', {name:'npm', exact:true}).check();
    await t.page.getByRole('button', {name:'Add secret reference'}).click();
    await t.page.getByLabel('Secret 1 variable').fill('CHECK_TOKEN');
    await pick(t, 'Stored secret 1', 'stored', 'stored-token');
    await t.page.getByRole('button', {name:'Save environment', exact:true}).click();
    await t.page.getByRole('button', {name:'Edit Node checks'}).click();
    await t.page.getByLabel('Setup script').fill('echo updated');
    await t.page.getByRole('button', {name:'Save environment', exact:true}).click();
    await t.page.getByRole('button', {name:'Build now', exact:true}).click();
    await t.page.getByRole('button', {name:'Run setup', exact:true}).click();
    const row = t.page.locator('.item-card').filter({has:t.page.getByRole('button', {name:'Edit Node checks'})});
    await row.getByText('Setup log', {exact:true}).click();
    await row.getByText('Setup completed.', {exact:true}).waitFor();
    await pick(t, 'Project environment', 'Node', /Node checks/);
    await t.page.getByRole('button', {name:'Save project environment'}).click();
    await t.page.getByText(/Environment selection saved\./).waitFor();
    assert.deepEqual(calls.map(([kind]) => kind), ['create', 'edit', 'rebuild', 'project']);
    assert.deepEqual(calls[0][1].secrets, {CHECK_TOKEN:'stored-token'});
    assert.deepEqual(calls[0][1].caches, ['npm']);
    assert.equal(calls[1][1].setup, 'echo updated');
    assert.deepEqual(calls[3], ['project', 'env-2']);
    await noOverflow(t);
    await t.shot(`m790-environments-${t.vpName}.png`);
  }},
  {name:'m790 card override shows recorded environment and revision', needs:['cards'], fn:async t => {
    const {card, calls} = await mock(t);
    await t.open();
    await t.openDrawer(card.title);
    await t.inspect('Workspace');
    const section = t.page.locator('[data-environment-selection]');
    await section.getByText('bbbbbbbbbbbb', {exact:true}).waitFor();
    await pick(t, 'Card environment', 'Rust', /Rust toolchain/);
    await section.getByRole('button', {name:'Save card environment'}).click();
    await t.page.getByText(/Environment selection saved\./).waitFor();
    assert.deepEqual(calls, [['card', 'env-1']]);
  }},
  {name:'m790 viewer sees setup status but cannot edit', needs:['cards'], fn:async t => {
    await mock(t, 'viewer');
    await openEnvironments(t);
    await t.page.getByText('Rust toolchain', {exact:true}).waitFor();
    assert.ok(await t.page.getByRole('button', {name:'Create environment'}).isDisabled());
    assert.ok(await t.page.getByRole('combobox', {name:'Project environment', exact:true}).isDisabled());
  }},
  {name:'m790 older controller has an honest unavailable state', needs:['cards'], allowResourceErrors: true, fn:async t => {
    await mock(t, 'operator', 404);
    await openEnvironments(t);
    await t.page.getByText('This controller does not offer project environments.', {exact:true}).waitFor();
  }},
]);
