const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const names = {forgejo: 'Forgejo', gitea: 'Gitea', codeberg: 'Codeberg'};
const op = suffix => `GET /api/projects/{project}/forge/${suffix}`;
const cred = '/api/projects/{project}/forge/connected/credential';
const credOps = [`GET ${cred}`, `PUT ${cred}`, `POST ${cred}/remove`];
async function signedIn(t, fake, role, supported = true) {
  const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles[role].hints.filter(h => !h.path.startsWith(cred));
  if (supported) for (const operation of credOps) {
    const [method, path] = operation.split(' ');
    hints.push({method, path, allowed: role === 'admin', ...(role === 'admin' ? {} : {required: 'admin'})});
  }
  await fake.json('GET /api/auth/state', {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}, route_hints: hints});
}
const row = (iid, title, kind = 'issues') => ({iid, title, state: 'opened', author: 'rae', labels: ['bug'], web_url: `https://code.example.test/team/app/${kind}/${iid}`});
const stamp = '2026-11-01T12:00:00Z';
const forgeLink = (card, source, kind, item) => ({
  id: `flnk-${card.id}-${kind}-${item.iid}`, card_id: card.id, project_id: card.project_id,
  forge: source.forge, gitlab_project: source.repository_key, kind, iid: item.iid,
  title: item.title, web_url: item.web_url, state: item.state, created_at: stamp, updated_at: stamp,
});
async function choose(t, combo, text) {
  await combo.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
  await combo.click();
  await combo.fill(text);
  await t.page.getByRole('option').filter({hasText: text}).first().waitFor();
  await combo.press('Enter');
}
async function fixture(t, provider = 'forgejo') {
  const fake = controller(t.page, 'connected-forge'), writes = [];
  const instance = provider === 'codeberg' ? 'https://codeberg.org' : 'https://code.example.test/team';
  const connected = {forge: provider, instance, repository: 'team/app', repository_key: `connected:${provider}:${instance}/team/app`};
  await fake.json(op('source'), {github: null, connected});
  await fake.json(op('connected/whoami'), {username: 'rae', repository_key: connected.repository_key});
  await fake.route(op('connected/issues'), r => json(r, {repository_key: connected.repository_key, items: [row(2, 'Fix access')], next: null}));
  await fake.route(op('connected/pulls'), r => {
    const q = new URL(r.request().url()).search;
    assert.match(q, /^\?page=[12]$/);
    return json(r, {repository_key: connected.repository_key, ...(q === '?page=2' ? {items: [row(9, 'Review routing', 'pulls')], next: null} : {items: [row(5, 'Update tests', 'pulls')], next: 2})});
  });
  await fake.route(['POST /api/cards/{card}/forge/link', 'POST /api/cards/{card}/forge/import'], r => {
    const path = new URL(r.request().url()).pathname, body = r.request().postDataJSON();
    writes.push([path, body]);
    const item = body.kind === 'merge_request' ? row(body.iid, 'Review routing', 'pulls') : row(body.iid, 'New project issue');
    if (path.endsWith('/link')) {
      const card = t.data.cards.find(c => c.id === r.params.card);
      return json(r, forgeLink(card, body, body.kind, item), 201);
    }
    const card = {id: 'card-new', project_id: body.project_id, title: item.title, body: `Source: ${item.web_url}`,
      status: 'triage', priority: 5, dependencies: [], created_at: stamp};
    return json(r, {card, link: forgeLink(card, body, body.kind, item)}, 201);
  });
  return {fake, connected, instance, writes};
}

module.exports = suite('connected-forge', [
  {name: '5.11 retry keeps the selected card; linked work opens without importing', needs: ['cards'], viewports: ['desktop','mobile'], allowResourceErrors: true, fn: async t => {
    const {fake, connected, writes} = await fixture(t);
    const card = t.data.cards[0], item = row(2, 'Fix access');
    await fake.json(op('links'), [forgeLink(card, connected, 'issue', item)]);
    let reads = 0, checks = 0;
    await fake.route(op('connected/whoami'), r => { checks++; return json(r, {repository_key: connected.repository_key, username: 'rae'}); });
    await fake.route(op('connected/issues'), r => ++reads === 1 ? json(r, {error: 'Repository unavailable'}, 503)
      : json(r, {repository_key: connected.repository_key, items: [item], next: null}));
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'Forgejo'});
    await choose(t, panel.getByRole('combobox', {name: 'Existing card'}), card.title);
    await panel.getByRole('button', {name: 'Retry loading issues'}).press('Enter');
    await choose(t, panel.getByRole('combobox', {name: 'Issue', exact: true}), 'Fix access');
    await panel.getByText('Already linked to this card.').waitFor();
    await t.shot(`forge-recovery-${t.vpName}.png`);
    assert.equal(checks, 0, 'reading the forge must not test the account');
    await panel.getByRole('button', {name: 'Create another card'}).press('Enter');
    await panel.getByRole('button', {name: 'Confirm second import'}).waitFor();
    await panel.getByRole('button', {name: 'Cancel import'}).press('Enter');
    await panel.getByRole('button', {name: `Open linked card: ${card.title}`}).press('Enter');
    await t.page.getByRole('tab', {name: /^Links/}).waitFor();
    assert.deepEqual(writes, []);
  }},
  {name: 'forge credential: signed-in admin saves a masked value and confirms removal without automatic verification', needs: ['project'], viewports: ['desktop','mobile'], fn: async t => {
    const {fake, connected} = await fixture(t);
    await signedIn(t, fake, 'admin');
    let stored = false, saves = 0, removes = 0, who = 0;
    const generated = 'fixture-' + require('node:crypto').randomUUID();
    await fake.route(op('connected/whoami'), r => { who++; return json(r, {repository_key: connected.repository_key, username: 'rae'}); });
    await fake.route(credOps, r => {
      const req = r.request(), method = req.method();
      assert(!new URL(req.url()).search);
      if (method !== 'GET') {
        const payload = req.postDataJSON();
        assert.equal(payload.repository_key, connected.repository_key);
        if (method === 'PUT') {
          assert.deepEqual(Object.keys(payload).sort(), ['repository_key','token']);
          assert(payload.token === generated, 'wrong fixture value');
          saves++; stored = true;
        } else { assert.deepEqual(Object.keys(payload), ['repository_key']); removes++; stored = false; }
      }
      return json(r, {repository_key: connected.repository_key, stored});
    });
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'Forgejo'});
    const box = panel.getByRole('region', {name: 'Instance token'});
    await box.getByText('No token stored.', {exact: true}).waitFor({timeout: 2500});
    await box.getByRole('button', {name: 'Add token'}).click();
    const input = box.getByLabel('New access token');
    assert.equal(await input.getAttribute('type'), 'password');
    assert.equal(await input.getAttribute('autocomplete'), 'off');
    await input.fill(generated);
    await box.getByRole('button', {name: 'Cancel'}).click();
    await box.getByRole('button', {name: 'Add token'}).click();
    assert.equal(await input.inputValue(), '');
    await input.fill(generated);
    await input.press('Tab'); await t.page.keyboard.press('Enter');
    await box.getByText('Token stored.', {exact: true}).waitFor();
    assert.equal(await input.count(), 0);
    assert.equal(who, 0); assert.equal(saves, 1);
    await panel.getByText('Account not checked since the token changed.').waitFor();
    await panel.getByRole('button', {name: 'Check account'}).click();
    await panel.getByText('Verified as rae.').waitFor();
    assert.equal(who, 1);
    const leaked = await t.page.evaluate(v => document.body.innerText.includes(v) || location.href.includes(v) || [sessionStorage,localStorage].some(s => Object.values(s).some(x => x.includes(v))), generated);
    assert(!leaked, 'fixture value appeared outside the password input');
    await t.shot(`forge-credential-${t.vpName}.png`);
    await box.getByRole('button', {name: 'Remove token'}).click();
    assert.equal(removes, 0);
    await box.getByRole('button', {name: 'Confirm removal'}).click();
    await box.getByText('No token stored.', {exact: true}).waitFor();
    assert.equal(removes, 1); assert.equal(who, 1);
  }},
  {name: 'forge credential: source 400 is not a GitLab fallback', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {fake} = await fixture(t);
    await fake.json(op('source'), {error: 'Invalid configured forge origin.'}, 400);
    await t.open({view: 'gitlab'});
    await t.page.getByRole('alert').filter({hasText: 'Invalid configured forge origin.'}).waitFor();
    assert.equal(await t.page.locator('[data-gitlab], [data-connected-forge]').count(), 0);
  }},
  ...['anonymous', 'operator', 'no hints'].map(mode => ({
    name: `forge credential: ${mode} cannot read or change token status`, needs: ['project'], fn: async t => {
      const {fake} = await fixture(t);
      if (mode !== 'anonymous') await signedIn(t, fake, mode === 'operator' ? 'operator' : 'admin', mode !== 'no hints');
      let calls = 0;
      await fake.route(credOps, r => { calls++; return json(r, {error: 'forbidden'}, 403); });
      await t.open({view: 'gitlab'});
      const panel = t.page.getByRole('region', {name: names.forgejo});
      await panel.getByText(mode === 'no hints' ? /does not grant token management/ : mode === 'anonymous' ? /Sign-in is off on this controller/ : /Only a signed-in administrator/).waitFor();
      assert.equal(await panel.getByRole('button', {name: 'Add token'}).count(), 0);
      assert.equal(await panel.locator('input[type=password]').count(), 0);
      assert.equal(calls, 0);
    },
  })),
  {name: 'forge credential: a reflected error cannot expose a token; refresh cannot replay the input', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {fake, connected} = await fixture(t);
    await signedIn(t, fake, 'admin');
    const sample = 'fixture-' + require('node:crypto').randomUUID();
    let puts = 0, failRead = false;
    await fake.route(`GET ${cred}`, r => json(r, failRead ? {error: sample} : {stored: false, repository_key: connected.repository_key}, failRead ? 500 : 200));
    await fake.route(`PUT ${cred}`, r => { puts++; return json(r, {error: sample}, 400); });
    await t.open({view: 'gitlab'});
    const box = t.page.getByRole('region', {name: 'Instance token'}), input = box.getByLabel('New access token');
    await box.getByRole('button', {name: 'Add token'}).click();
    await input.fill(sample);
    await box.getByRole('button', {name: 'Save token'}).click();
    await box.getByRole('alert').filter({hasText: 'could not confirm'}).waitFor();
    assert.equal(await input.count(), 0);
    assert(!(await t.page.locator('body').innerText()).includes(sample));
    failRead = true; await box.getByRole('button', {name: 'Refresh token status'}).click();
    await box.getByText(/Could not read token status/).waitFor();
    assert(!(await t.page.locator('body').innerText()).includes(sample));
    failRead = false; await box.getByRole('button', {name: 'Refresh token status'}).click();
    await box.getByRole('button', {name: 'Add token'}).click();
    assert.equal(await input.inputValue(), '');
    assert.equal(puts, 1);
  }},
  {name: 'forge credential: a late status after project switch cannot open the wrong token editor', needs: ['project','multiproject'], fn: async t => {
    const {fake, connected} = await fixture(t);
    const p = t.data.projectId, second = t.data.projects.find(other => other.id !== p).id;
    await signedIn(t, fake, 'admin');
    let release;
    const delayed = new Promise(r => release = r);
    await fake.route(`GET ${cred}`, async r => {
      const first = r.params.project === p;
      if (first) await delayed;
      return json(r, {stored: true, repository_key: first ? connected.repository_key : connected.repository_key + '-wrong'});
    });
    await t.open();
    const started = t.page.waitForRequest(r => r.url().endsWith(`/projects/${p}/forge/connected/credential`));
    await t.page.locator('#view-gitlab').click();
    await started;
    await t.rail().locator(`[data-project="${second}"]`).click();
    const box = t.page.getByRole('region', {name: 'Instance token'});
    await box.getByRole('alert').filter({hasText: 'did not confirm'}).waitFor();
    const finished = t.page.waitForResponse(r => r.url().endsWith(`/projects/${p}/forge/connected/credential`));
    release(); await finished;
    assert.equal(await box.getByRole('button', {name: 'Replace token'}).count(), 0);
    assert.equal(await box.getByRole('button', {name: 'Remove token'}).count(), 0);
  }},
  {name: 'forge credential: switching project clears the draft even on its detached input', needs: ['project','multiproject'], fn: async t => {
    const {fake, connected} = await fixture(t);
    await signedIn(t, fake, 'admin');
    await fake.json(`GET ${cred}`, {repository_key: connected.repository_key, stored: false});
    await t.open({view: 'gitlab'});
    const box = t.page.getByRole('region', {name: 'Instance token'}), add = box.getByRole('button', {name: 'Add token'});
    await add.click();
    const input = box.getByLabel('New access token'), old = await input.elementHandle();
    await input.fill('scratch-only-unsaved');
    const next = t.data.projects.find(p => p.id !== t.data.projectId);
    await t.rail().locator(`[data-project="${next.id}"]`).click();
    await add.waitFor();
    assert(await old.evaluate(el => !el.isConnected && el.value === ''), 'old input must be empty and detached');
    await add.click();
    assert.equal(await input.inputValue(), '');
  }},
  {name: 'connected forge: operator reads a paged pull request, links a loaded card and imports a new one', needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {connected, instance, writes} = await fixture(t);
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: 'Forgejo'});
    await panel.getByText(instance, {exact: true}).waitFor();
    await panel.getByRole('button', {name: 'Check account'}).click();
    await panel.getByText('Verified as rae.').waitFor();
    await panel.getByRole('button', {name: 'Pull request', exact: true}).click();
    await panel.getByRole('button', {name: 'Load more'}).click();
    const pick = panel.getByRole('combobox', {name: 'Pull request'});
    await choose(t, pick, 'Review routing');
    const target = panel.getByRole('combobox', {name: 'Existing card'});
    await choose(t, target, t.data.cards[0].title);
    await target.press('Tab');
    await panel.getByRole('button', {name: 'Link to card'}).press('Enter');
    await panel.getByText('Linked pull request #9 to this card.').waitFor();
    await panel.getByRole('button', {name: 'Create a new card'}).click();
    await panel.getByText('Created card: Review routing.').waitFor();
    assert.deepEqual(writes, [
      [`/api/cards/${t.data.cards[0].id}/forge/link`, {forge: 'forgejo', repository_key: connected.repository_key, kind: 'merge_request', iid: 9}],
      ['/api/cards/new/forge/import', {forge: 'forgejo', repository_key: connected.repository_key, kind: 'merge_request', iid: 9, project_id: t.data.projectId}],
    ]);
    assert(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`connected-forge-${t.vpName}.png`);
  }},
  {name: 'connected forge: viewer reads Codeberg issues in the card inspector; both writes remain disabled', needs: ['cards'], fn: async t => {
    const {fake, writes} = await fixture(t, 'codeberg');
    await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'viewer', name: 'viewer', role: 'viewer'}}));
    await t.open();
    await t.openDrawer(t.data.cards[0].title);
    await t.page.getByRole('tab', {name: /^Links/}).click();
    const panel = t.page.getByRole('region', {name: names.codeberg});
    await choose(t, panel.getByRole('combobox', {name: 'Issue'}), 'Fix access');
    assert(await panel.getByRole('button', {name: 'Link to this card'}).isDisabled());
    assert(await panel.getByRole('button', {name: 'Create a new card'}).isDisabled());
    assert.equal(await panel.locator('[data-role-need]').getAttribute('data-role-need'), 'operator');
    assert.deepEqual(writes, []);
  }},
  {name: 'connected forge: failed account verification and empty issue page do not claim success', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {fake, connected, writes} = await fixture(t, 'gitea');
    await fake.json(op('connected/whoami'), {error: 'account unavailable'}, 502);
    await fake.json(op('connected/issues'), {repository_key: connected.repository_key, items: [], next: null});
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: names.gitea});
    await panel.getByRole('button', {name: 'Check account'}).click();
    await panel.getByRole('alert').filter({hasText: 'account unavailable'}).waitFor();
    await panel.getByText('No issues returned for this repository.').waitFor();
    assert(await panel.getByRole('button', {name: 'Create a new card'}).isDisabled());
    assert.deepEqual(writes, []);
  }},
  {name: 'connected forge: inspector matches previously linked issues by repository key and does not repeat a link', needs: ['cards'], viewports: ['mobile'], allowResourceErrors: true, fn: async t => {
    const {fake, connected, writes} = await fixture(t, 'gitea');
    const card = t.data.cards[0];
    const item = {...row(2, 'Needs investigation ' + 'x'.repeat(250)), author: null};
    await fake.json(op('links'), [forgeLink(card, connected, 'issue', item)]);
    await fake.json(op('connected/issues'), {repository_key: connected.repository_key, items: [item], next: null});
    await fake.json(op('connected/pulls'), {error: 'repository unavailable'}, 502);
    await t.open(); await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name: /^Links/}).click();
    const panel = t.page.getByRole('region', {name: names.gitea});
    const pick = panel.getByRole('combobox', {name: 'Issue'});
    // The portaled list closes on scroll. Finish scrolling the inspector before opening it.
    await pick.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await pick.click();
    await pick.fill('999999');
    await t.page.getByRole('option', {name: /No loaded option matches/}).waitFor();
    assert(await panel.getByRole('button', {name: 'Create a new card'}).isDisabled());
    await choose(t, pick, 'Needs investigation');
    await panel.getByText('Already linked to this card.').waitFor();
    assert(await panel.getByRole('button', {name: 'Link to this card'}).isDisabled());
    assert(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await panel.getByRole('button', {name: 'Pull request', exact: true}).click();
    await panel.getByText(/Could not load:.*repository unavailable/).waitFor();
    assert(await panel.getByRole('button', {name: 'Create a new card'}).isDisabled());
    assert.deepEqual(writes, []);
  }},
  {name: 'connected forge: switching projects clears selected IDs and ignores a late list before link or import', needs: ['cards', 'multiproject'], fn: async t => {
    const {fake, connected, writes} = await fixture(t);
    const second = t.data.projects.find(p => p.id !== t.data.projectId);
    const currentKey = `connected:gitea:${connected.instance}/other/project`;
    await fake.json({op: op('source'), params: {project: second.id}}, {github: null, connected: {...connected, forge: 'gitea', repository: 'other/project', repository_key: currentKey}});
    await fake.json({op: op('connected/whoami'), params: {project: second.id}}, {username: 'rae', repository_key: currentKey});
    await fake.json({op: op('connected/issues'), params: {project: second.id}}, {repository_key: currentKey, items: [row(28, 'New project issue')], next: null});
    let release;
    const delayed = new Promise(r => { release = r; });
    await fake.route({op: op('connected/pulls'), params: {project: t.data.projectId}}, async r => {
      await delayed; return json(r, {repository_key: connected.repository_key, items: [row(93, 'Old project pull')], next: null});
    });
    await t.open({view: 'gitlab'});
    const first = t.page.getByRole('region', {name: names.forgejo});
    await choose(t, first.getByRole('combobox', {name: 'Issue'}), 'Fix access');
    await choose(t, first.getByRole('combobox', {name: 'Existing card'}), t.data.cards[0].title);
    assert(!(await first.getByRole('button', {name: 'Link to card'}).isDisabled()));
    const pending = t.page.waitForRequest(r => r.url().includes('/forge/connected/pulls?page=1'));
    await first.getByRole('button', {name: 'Pull request', exact: true}).click();
    await pending;
    await t.rail().locator(`[data-project="${second.id}"]`).click();
    const current = t.page.getByRole('region', {name: names.gitea});
    await current.getByRole('button', {name: 'Check account'}).click();
    await current.getByText('Verified as rae.').waitFor();
    const finished = t.page.waitForResponse(r => r.url().includes('/forge/connected/pulls?page=1'));
    release();
    await finished;
    assert(await current.getByRole('button', {name: 'Link to card'}).isDisabled());
    assert(await current.getByRole('button', {name: 'Create a new card'}).isDisabled());
    const pick = current.getByRole('combobox', {name: 'Issue'});
    await pick.fill('Old project');
    await t.page.getByRole('option', {name: /No loaded option matches/}).waitFor();
    await choose(t, pick, 'New project issue');
    await current.getByRole('button', {name: 'Create a new card'}).click();
    await current.getByText('Created card: New project issue.').waitFor();
    assert.deepEqual(writes, [['/api/cards/new/forge/import', {forge: 'gitea', repository_key: currentKey, kind: 'issue', iid: 28, project_id: second.id}]]);
  }},
  {name: 'connected forge: a changed repository key on page two clears even the selection from page one', needs: ['cards'], fn: async t => {
      const {fake, connected, writes} = await fixture(t);
      await fake.route(op('connected/issues'), r => {
        const first = new URL(r.request().url()).searchParams.get('page') === '1';
        const key = first ? connected.repository_key : connected.repository_key + '-elsewhere';
        return json(r, {repository_key: key, items: [row(2, first ? 'Original issue' : 'Different issue')], next: first ? 2 : null});
      });
      await t.open({view: 'gitlab'});
      const panel = t.page.getByRole('region', {name: names.forgejo});
      const pick = panel.getByRole('combobox', {name: 'Issue'});
      await choose(t, pick, 'Original issue');
      await choose(t, panel.getByRole('combobox', {name: 'Existing card'}), t.data.cards[0].title);
      assert(!(await panel.getByRole('button', {name: 'Link to card'}).isDisabled()));
      const response = t.page.waitForResponse(r => r.url().includes('issues?page=2'));
      await panel.getByRole('button', {name: 'Load more'}).click();
      await response;
      await panel.getByRole('button', {name: 'Retry repository list'}).waitFor({timeout: 2500});
      assert(await pick.isDisabled());
      assert(await panel.getByRole('button', {name: 'Create a new card'}).isDisabled());
      assert(await panel.getByRole('button', {name: 'Link to card'}).isDisabled());
      assert.deepEqual(writes, []);
    },
  },
  {name: 'connected forge review: account from another repository is not verified', needs: ['project'], fn: async t => {
    const {fake, connected} = await fixture(t);
    await fake.json(op('connected/whoami'), {username: 'wrong-account', repository_key: connected.repository_key + '-other'});
    await t.open({view: 'gitlab'});
    const panel = t.page.getByRole('region', {name: names.forgejo});
    await panel.getByRole('button', {name: 'Check account'}).click();
    await panel.getByText(/Account not verified: the repository changed/).waitFor({timeout: 2500});
    assert(!(await panel.innerText()).includes('wrong-account'));
  }},
  ...['link', 'import'].map(action => ({
    name: `connected forge review: unknown ${action} outcome requires a fresh read, never a second write`, needs: ['cards'], allowResourceErrors: true, fn: async t => {
      const {fake, connected} = await fixture(t);
      const importing = action === 'import';
      let posts = 0, failRefresh = false, confirmed = false;
      await fake.route(`POST /api/cards/{card}/forge/${action}`, r => { posts++; return r.abort('timedout'); });
      await fake.route(op('links'), r => failRefresh ? json(r, {error: 'links unavailable'}, 503)
        : json(r, confirmed ? [forgeLink(t.data.cards[0], connected, 'issue', row(2, 'Fix access'))] : []));
      await t.page.addInitScript(() => {
        const timeout = AbortSignal.timeout.bind(AbortSignal), signals = new WeakMap(), fetch = window.fetch;
        AbortSignal.timeout = ms => { const s = timeout(ms); signals.set(s, ms); return s; };
        window.fetch = function (url, options) {
          if (options?.method === 'POST' && /\/forge\/(link|import)$/.test(url)) window.connectedWriteTimeout = signals.get(options.signal);
          return fetch.call(this, url, options);
        };
      });
      await t.open({view: 'gitlab'});
      const panel = t.page.getByRole('region', {name: names.forgejo});
      await choose(t, panel.getByRole('combobox', {name: 'Issue'}), 'Fix access');
      await choose(t, panel.getByRole('combobox', {name: 'Existing card'}), t.data.cards[0].title);
      const write = panel.getByRole('button', {name: importing ? 'Create a new card' : 'Link to card'});
      await write.click();
      await panel.getByText(/could not confirm/i).waitFor({timeout: 2500});
      assert.equal(await t.page.evaluate(() => window.connectedWriteTimeout), 30000);
      assert(await write.isDisabled());
      if (!importing) {
        await t.go('board'); await t.go('gitlab');
        await panel.getByText(/could not confirm/i).waitFor();
        await choose(t, panel.getByRole('combobox', {name: 'Issue'}), 'Fix access');
        await choose(t, panel.getByRole('combobox', {name: 'Existing card'}), t.data.cards[0].title);
        assert(await write.isDisabled());
      }
      const refresh = panel.getByRole('button', {name: /Refresh (board and )?links/i});
      failRefresh = true;
      await refresh.click();
      await panel.getByText(/links unavailable/).waitFor();
      assert(await write.isDisabled());
      failRefresh = false; confirmed = !importing;
      const read = t.page.waitForRequest(r => r.method() === 'GET' && r.url().includes(`/api/projects/${t.data.projectId}/${importing ? 'cards' : 'forge/links'}`));
      await refresh.click();
      await read;
      await panel.getByText(importing ? /No matching link/ : /A matching link exists/).waitFor();
      assert.equal(posts, 1);
      assert.equal(await write.isDisabled(), !importing);
    },
  })),
]);
