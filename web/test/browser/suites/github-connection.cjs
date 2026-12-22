const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const prefix = '/api/projects/{project}/forge/github';
const credential = `${prefix}/credential`;
const tokenOps = [`GET ${credential}`, `PUT ${credential}`, `POST ${credential}/remove`];
const origin = 'https://github.com';

async function fixture(t, role, required = true) {
  const fake = controller(t.page, 'github-connection');
  const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles[role].hints;
  await fake.json('GET /api/auth/state', {required, has_users: true, env_forced: false, principal: {id: role, name: role, role}, route_hints: hints});
  await fake.json('GET /api/projects/{project}/forge/source', {github: 'example/app', connected: null});
  return fake;
}

module.exports = suite('github-connection', [
  {name: 'Secondary upstreams: bind a token, read only the chosen repository and confirm a card link', needs: ['project', 'cards'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fake = await fixture(t, 'admin');
    const base = '/api/projects/{project}/forge/upstreams/{id}', pat = `${base}/credential`;
    if (!require('../fake-controller.cjs').catalogue().raw.paths[pat]) {
      throw Object.assign(new Error('The controller catalogue does not yet expose secondary credentials and feeds.'), {skip: true});
    }
    const row = {platform: 'github', host: 'github.com', repository: 'group/app', roles: ['mirror'], id: 'secondary-1', repository_key: 'upstream:github:github.com/group/app', credential_stored: false};
    const other = {...row, repository: 'other/app', id: 'secondary-2', repository_key: 'upstream:github:github.com/other/app'};
    const sample = 'fixture-' + require('node:crypto').randomUUID();
    const {pick} = require('./orchestrator.cjs').helpers;
    let saves = 0, deletes = 0, links = 0, reads = 0, leaks = 0;
    t.page.on('request', req => {
      if ((req.url() + (req.postData() ?? '')).includes(sample) &&
          !(req.method() === 'PUT' && req.url().endsWith('/upstreams/secondary-1/credential'))) leaks++;
    });
    await fake.json('GET /api/projects/{project}/forge/upstreams', [other, row]);
    await fake.json(`GET ${credential}`, {origin, stored: false});
    await fake.route([`GET ${pat}`, `PUT ${pat}`, `POST ${pat}/remove`], r => {
      assert.equal(r.params.id, row.id);
      const req = r.request();
      if (req.method() === 'PUT') {
        assert.deepEqual(req.postDataJSON(), {repository_key: row.repository_key, token: sample});
        saves++; row.credential_stored = true;
      } else if (req.method() === 'POST') {
        assert.deepEqual(req.postDataJSON(), {repository_key: row.repository_key});
        deletes++; row.credential_stored = false;
      }
      return json(r, row);
    });
    await fake.route(`GET ${base}/issues`, r => {
      reads++; assert.equal(r.params.id, row.id);
      return json(r, {items: [{iid: 7, title: 'Check upstream', state: 'open', web_url: 'https://github.com/group/app/issues/7'}], next: null});
    });
    await fake.route('POST /api/cards/{card}/forge/link', r => {
      assert.deepEqual(r.request().postDataJSON(), {upstream_id: row.id, repository_key: row.repository_key, kind: 'issue', iid: 7});
      links++; const at = new Date().toISOString();
      return json(r, {id: 'link-1', card_id: r.params.card, project_id: t.data.projectId, kind: 'issue', iid: 7, title: 'Check upstream', gitlab_project: row.repository_key, state: 'open', web_url: '', created_at: at, updated_at: at}, 201);
    });
    await t.open({view: 'gitlab'});
    const box = t.page.getByRole('region', {name: 'github.com/group/app'});
    const button = name => box.getByRole('button', {name, exact: true});
    await button('Manage token').press('Enter');
    await button('Add token').click();
    const input = box.getByLabel('New access token');
    assert.equal(await input.getAttribute('type'), 'password');
    await input.fill(sample); await input.press('Tab'); await t.page.keyboard.press('Enter');
    await box.getByText('Token stored.', {exact: true}).waitFor();
    assert.equal(saves, 1); assert.equal(reads, 0); assert.ok(await button('Remove upstream').isDisabled());
    await button('Manage token').click(); await button('Issues').click();
    await button('Link to card').click();
    await pick(t, 'Card to link #7 to', /./);
    assert.equal(links, 0);
    await button('Confirm link').click(); await box.getByText(/Linked #7 to/).waitFor();
    assert.equal(links, 1); assert.equal(reads, 1);
    await box.scrollIntoViewIfNeeded(); await t.shot(`upstream-feed-${t.vpName}.png`);
    await button('Manage token').click(); await button('Remove token').click();
    assert.equal(deletes, 0); await button('Confirm removal').click();
    await box.getByText('No token stored.', {exact: true}).waitFor();
    assert.equal(deletes, 1); assert.equal(leaks, 0);
    assert.ok(!await t.page.evaluate(v => [document.body.innerText, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some(s => s.includes(v)), sample));
  }},
  {name: 'Secondary upstreams: a Viewer sees each feed but cannot modify upstreams or credentials', needs: ['project'], noWaitRows: true, fn: async t => {
    const fake = await fixture(t, 'viewer');
    const row = {platform: 'github', host: 'github.com', repository: 'group/app', roles: ['mirror'], id: 'secondary-1', repository_key: 'upstream:github:github.com/group/app', credential_stored: true};
    await fake.json('GET /api/projects/{project}/forge/upstreams', [row]);
    await t.open({view: 'gitlab'});
    const box = t.page.getByRole('region', {name: 'Secondary upstreams'});
    assert.ok(await box.getByRole('button', {name: 'Add upstream'}).isDisabled());
    assert.ok(await box.getByRole('button', {name: 'Remove upstream'}).isDisabled());
    assert.equal(await box.getByRole('button', {name: /token/i}).count(), 0);
    assert.equal(await box.getByRole('button', {name: 'Issues'}).count(), 1);
    assert.equal(await box.getByRole('button', {name: 'Pull requests'}).count(), 1);
  }},
  {name: 'Secondary upstreams: review identity and roles, add and remove without changing origin', needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fake = await fixture(t, 'operator');
    const path = '/api/projects/{project}/forge/upstreams';
    const draft = {platform: 'gitlab', host: 'git.example:9443', repository: 'group/sub/app', roles: ['mirror', 'publish_target']};
    const row = {...draft, id: 'secondary-1', repository_key: 'upstream:gitlab:git.example:9443/group/sub/app', credential_stored: false};
    let rows = [], writes = 0;
    await fake.route(`GET ${path}`, r => json(r, rows));
    await fake.route(`POST ${path}`, r => {
      assert.deepEqual(r.request().postDataJSON(), draft);
      writes++; rows = [row]; return json(r, row, 201);
    });
    await fake.route(`DELETE ${path}/{id}`, r => {
      assert.equal(r.params.id, row.id);
      writes++; rows = []; return json(r, {id: row.id, deleted: true});
    });
    await t.open({view: 'gitlab'});
    const box = t.page.getByRole('region', {name: 'Secondary upstreams'});
    const button = name => box.getByRole('button', {name, exact: true});
    await button('Add upstream').press('Enter', {timeout: 3000});
    await box.getByLabel('Platform').selectOption('gitlab');
    await box.getByLabel('Host', {exact: true}).fill('https://user:secret@git.example');
    await box.getByLabel('Repository path').fill(draft.repository);
    await box.getByLabel('Mirror').check();
    await box.getByLabel('Publish target').check();
    assert.ok(await button('Review upstream').isDisabled());
    await box.getByLabel('Host', {exact: true}).fill(draft.host);
    await button('Review upstream').press('Enter');
    assert.equal(writes, 0);
    await button('Confirm addition').press('Enter');
    await button('Remove upstream').waitFor();
    assert.equal(writes, 1);
    assert.match(await box.innerText(), /git.example:9443\/group\/sub\/app/);
    await box.scrollIntoViewIfNeeded();
    await t.shot(`upstreams-${t.vpName}.png`);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await button('Remove upstream').press('Enter');
    assert.equal(writes, 1);
    await button('Confirm removal').press('Enter');
    await box.getByText('No secondary upstreams.').waitFor();
    assert.equal(writes, 2);
    assert.match(await t.page.getByRole('region', {name: 'GitHub connection'}).innerText(), /example\/app/);
  }},
  {name: 'GitHub connection: save, test, rotate and remove without automatic verification', needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fake = await fixture(t, t.vpName === 'mobile' ? 'owner' : 'admin', t.vpName === 'mobile');
    const sample = 'fixture-' + require('node:crypto').randomUUID();
    let tests = 0, stored = false, saves = 0, removes = 0, leaks = 0;
    t.page.on('request', req => {
      if ((req.url() + (req.postData() ?? '')).includes(sample) &&
        !(req.method() === 'PUT' && req.url() === `${t.BASE}api/projects/${t.data.projectId}/forge/github/credential`)) leaks++;
    });
    await fake.route(tokenOps, r => {
      const req = r.request();
      if (req.method() === 'PUT') { assert.deepEqual(req.postDataJSON(), {origin, token: sample + saves}); saves++; stored = true; }
      if (req.method() === 'POST') { assert.deepEqual(req.postDataJSON(), {origin}); removes++; stored = false; }
      return json(r, {origin, stored});
    });
    await fake.route(`GET ${prefix}/whoami`, r => { tests++; return json(r, {username: 'octocat'}); });
    await t.open({view: 'gitlab'});
    await t.shot(`github-forge-${t.vpName}.png`);
    const panel = t.page.getByRole('region', {name: 'GitHub connection'});
    await panel.getByText('gh auth login --hostname github.com', {exact: true}).waitFor({timeout: 2500});
    assert.equal(await t.page.locator('[data-gitlab], [data-card-import]').count(), 0);
    const pat = panel.getByRole('region', {name: 'Personal access token'});
    const field = pat.getByLabel('New access token');
    await pat.getByRole('button', {name: 'Add token'}).press('Enter');
    assert.equal(await field.getAttribute('type'), 'password'); assert.equal(await field.inputValue(), '');
    await field.fill(sample + saves); await field.press('Tab'); await t.page.keyboard.press('Enter');
    await pat.getByText('Token stored.', {exact: true}).waitFor(); assert.equal(tests, 0);
    await panel.getByRole('button', {name: 'Test connection'}).press('Enter');
    await panel.getByText('Connected as octocat.', {exact: true}).waitFor(); assert.equal(tests, 1);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`github-connected-${t.vpName}.png`);
    await pat.getByRole('button', {name: 'Replace token'}).click(); assert.equal(await field.inputValue(), '');
    await field.fill(sample + saves); await pat.getByRole('button', {name: 'Save replacement'}).click();
    await pat.getByText('Token stored.', {exact: true}).waitFor();
    await panel.getByText('Not tested.', {exact: true}).waitFor();
    await pat.getByRole('button', {name: 'Remove token'}).click(); assert.equal(removes, 0);
    await pat.getByRole('button', {name: 'Confirm removal'}).click();
    await pat.getByText('No token stored.', {exact: true}).waitFor();
    assert.deepEqual([saves, removes, tests, leaks], [2, 1, 1, 0]);
    assert.ok(!await t.page.evaluate(v => [location.href, document.body.innerText, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some(s => s.includes(v)), sample));
  }},
  {name: 'GitHub connection: a Viewer can test the account but never reads credential status', needs: ['project'], noWaitRows: true, fn: async t => {
    const fake = await fixture(t, 'viewer');
    let reads = 0, tests = 0;
    await fake.route(tokenOps, r => { reads++; return json(r, {origin, stored: true}); });
    await fake.route(`GET ${prefix}/whoami`, r => { tests++; return json(r, {username: 'host-user'}); });
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'GitHub connection'});
    const pat = panel.getByRole('region', {name: 'Personal access token'});
    await pat.getByText(/signed-in Admin or Owner/).waitFor();
    assert.equal(await pat.locator('input,button').count(), 0); assert.equal(tests, 0);
    await panel.getByRole('button', {name: 'Test connection'}).click();
    await panel.getByText('Connected as host-user.').waitFor(); assert.equal(reads, 0); assert.equal(tests, 1);
  }},
  {name: 'GitHub connection: unknown origin and older endpoints do not expose the editor or an error body', needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const fake = await fixture(t, 'admin');
    let missing = false;
    await fake.route(`GET ${credential}`, r => missing ? json(r, {error: 'fixture detail'}, 404) : json(r, {origin: 'https://other.example', stored: false}));
    await fake.json(`GET ${prefix}/whoami`, {error: 'fixture detail'}, 404);
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'GitHub connection'});
    const pat = panel.getByRole('region', {name: 'Personal access token'});
    await pat.getByText(/did not confirm the token status/).waitFor(); missing = true;
    await pat.getByRole('button', {name: 'Refresh token status'}).click();
    await pat.getByText(/unavailable on this controller/).waitFor(); assert.equal(await pat.locator('input').count(), 0);
    await panel.getByRole('button', {name: 'Test connection'}).click();
    await panel.getByText('The connection test is unavailable on this controller.').waitFor();
    assert.ok(!(await panel.innerText()).includes('fixture detail'));
  }},
  {name: 'GitHub connection: a late account test cannot expire the next project session', needs: ['project', 'multiproject'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const fake = await fixture(t, 'admin');
    const next = t.data.projects.find(p => p.id !== t.data.projectId).id, pending = Promise.withResolvers();
    await fake.json(`GET ${credential}`, {origin, stored: false});
    await fake.route(`GET ${prefix}/whoami`, async r => {
      if (r.params.project === next) return json(r, {username: 'new-user'});
      await pending.promise; return json(r, {error: 'expired'}, 401);
    });
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'GitHub connection'}), test = panel.getByRole('button', {name: 'Test connection'});
    const started = t.page.waitForRequest(r => r.url().endsWith('/github/whoami'));
    await test.click(); await started;
    await t.rail().locator(`[data-project="${next}"]`).click();
    await test.click(); await panel.getByText('Connected as new-user.').waitFor();
    const settled = t.page.waitForResponse(r => r.url().endsWith('/github/whoami') && r.status() === 401);
    pending.resolve(); await settled; await test.click(); await panel.getByText('Connected as new-user.').waitFor();
    assert.ok(await panel.getByRole('button', {name: 'Add token'}).isVisible());
  }},
]);
