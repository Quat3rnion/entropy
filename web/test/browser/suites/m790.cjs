const {suite, assert} = require('../lib.cjs');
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
  await t.page.route('**/api/auth/state', r => json(r, {required:true, has_users:true, principal:{id:role, name:role, role}}));
  await t.page.route('**/api/board?*', r => json(r, {cards:[card], decisions:[]}));
  await t.page.route(`**/api/projects/${card.project_id}/cards`, r => json(r, [card]));
  await t.page.route(route, r => json(r, card));
  await t.page.route(`${base}s`, r => {
    if (errorStatus) return r.fulfill({status:errorStatus, contentType:'application/json', body:JSON.stringify({error:'Fixture refused the read.'})});
    if (r.request().method() === 'POST') {
      const data = r.request().postDataJSON(); calls.push(['create', data]);
      const row = {id:'env-2', ...data}; rows.push(row); return json(r, row);
    }
    return json(r, rows);
  });
  await t.page.route(`${base}s/secret-refs`, r => json(r, ['stored-token']));
  await t.page.route(`${base}s/env-2`, r => {
    const data = r.request().postDataJSON(); calls.push(['edit', data]); Object.assign(rows[1], data);
    return json(r, rows[1]);
  });
  await t.page.route(`${base}s/env-2/rebuild`, r => {
    calls.push(['rebuild']); rows[1].build = build; return json(r, {built:true});
  });
  await t.page.route(base, r => {
    if (r.request().method() === 'PUT') {
      project = r.request().postDataJSON().environment_id; calls.push(['project', project]);
    }
    return json(r, {environment_id:project});
  });
  await t.page.route(`${route}/environment`, r => {
    if (r.request().method() === 'PUT') {
      selection = r.request().postDataJSON().environment_id; calls.push(['card', selection]);
    }
    return json(r, {
      environment_id:selection, project_environment_id:project,
      last_run:{backend:'docker', id:'env-1', name:'Rust toolchain', revision:build.revision},
    });
  });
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
    await t.page.getByRole('tab', {name:'Workspace', exact:true}).click();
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
