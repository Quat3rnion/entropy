const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openFolder(t, surface, viewer = false) {
  const fake = controller(t.page, 'enrollment');
  if (!viewer) {
    await fake.json('GET /api/fs/project-roots', [{path: '/work', can_create: true, can_import: false, problem: ''}]);
    await fake.route('GET /api/fs/browse', r => json(r, new URL(r.request().url()).searchParams.get('path') === '/work'
      ? [{name: 'notes', path: '/work/notes', kind: 'directory', size: 0}] : []));
    if (surface === 'Control Center') await fake.json('GET /api/projects', t.data.projects.map(p => ({...p, directory: null})));
  }
  let form;
  if (surface === 'Projects') {
    await t.open({view: 'projects'}); await t.openCreateForm(); form = t.createForm();
    await form.getByRole('button', {name: 'Import'}).click();
    await form.getByRole('button', {name: 'New project'}).click();
    await form.getByRole('textbox', {name: 'Project name'}).fill('Notes');
  } else {
    await t.open({view: 'settings'});
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
    form = t.page.locator('form.narrow');
  }
  const submit = form.getByRole('button', {name: 'Import directory'});
  const browse = form.getByRole('button', {name: 'Browse...'});
  if (viewer) { assert.ok(await browse.isDisabled()); return {form, submit}; }
  await browse.click();
  const dialog = t.page.getByRole('dialog');
  await dialog.getByRole('list', {name: 'Allowed roots'}).getByRole('button').first().click();
  await dialog.getByRole('button', {name: 'notes'}).click();
  await dialog.getByRole('button', {name: 'Choose this directory'}).click();
  return {form, submit};
}

const BAD = [
  ['https://github.com/org/repo.git', /HTTP and HTTPS/], ['http://host/x', /HTTP and HTTPS/], ['git://host/repo', /Only git@host:path/], ['/srv/repo', /Expected git@host:path/],
  ['ssh://user:hunter2@host/repo', /Passwords and tokens/], ['git@host:repo; rm -rf /', /metacharacters/], ['git@host:a b', /metacharacters/], ['git@host:$(id)', /metacharacters/], ['git@host', /Expected/]
];
const GOOD = ['git@github.com:org/repo.git', 'ssh://git@host.example/org/repo.git', 'ssh://host:2222/srv/repo'];

module.exports = suite('enrollment', [
  {name: 'Android New uses private storage and Import accepts only HTTPS without a directory picker',
    viewports: ['mobile'], needs: ['project'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), writes = [], checks = [];
      await fake.route('GET /api/health', async r => json(r, {...await (await r.fetch()).json(), platform: 'android_local'}));
      await fake.route('GET /api/fs/project-roots', r => { checks.push(r.op); return json(r, []); });
      await fake.route('POST /api/projects', r => { writes.push(r.request().postDataJSON()); return json(r, t.data.projects[0], 201); });
      await t.open({view: 'projects'}); await t.openCreateForm();
      const form = t.createForm();
      await form.getByText(/private workspace on this phone/).waitFor();
      await form.getByRole('button', {name: 'Import', exact: true}).click();
      assert.equal(await form.getByRole('button', {name: 'Browse...'}).count(), 0);
      const remote = form.getByRole('textbox', {name: 'HTTPS remote'});
      await form.getByRole('textbox', {name: 'Name for the cloned project'}).fill('Notes');
      await remote.fill('git@host:org/repo.git');
      assert.ok(await form.getByRole('button', {name: 'Clone and create'}).isDisabled());
      await remote.fill('https://host/org/repo.git');
      assert.ok(await form.getByRole('button', {name: 'Clone and create'}).isEnabled());
      await form.getByRole('button', {name: 'New', exact: true}).click();
      await form.getByRole('button', {name: 'Create project'}).click();
      await t.page.locator('.note.ok', {hasText: 'Project created'}).waitFor();
      assert.deepEqual(checks, []); assert.deepEqual(writes, [{name: 'Notes'}]);
    }},
  {name: 'New checks roots, previews a single child and sends only its trimmed name and parent root',
    viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), writes = [];
      await fake.json('GET /api/fs/project-roots', [
        {path: '/locked', can_create: false, can_import: false, problem: 'Permission denied'},
        {path: '/work', can_create: true, can_import: false, problem: ''},
      ]);
      await fake.route('POST /api/projects', r => {
        writes.push(r.request().postDataJSON());
        return json(r, {...t.data.projects[0], name: 'Notes', directory: '/work/Notes'}, 201);
      });
      await t.open({view: 'projects'}); await t.openCreateForm();
      const form = t.createForm(), submit = form.getByRole('button', {name: 'Create project'});
      await form.getByText(/Permission denied/).waitFor();
      assert.ok(await form.locator('option[value="/locked"]').evaluate(option => option.disabled));
      assert.equal(await form.locator('select').inputValue(), '/work');
      const name = form.getByRole('textbox', {name: 'Project name'});
      await name.fill('../escape'); assert.ok(await submit.isDisabled());
      await name.fill('  Notes  '); await form.getByText('/work/Notes', {exact: true}).waitFor();
      assert.deepEqual(writes, []); await t.shot(`project-new-${t.vpName}.png`);
      await submit.press('Enter'); await t.page.locator('.note.ok', {hasText: 'Project created'}).waitFor();
      assert.deepEqual(writes, [{name: 'Notes', root: '/work'}]);
    }},
  {name: 'Import browses a plain root without selecting it and accepts a directly mounted checkout',
    viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), writes = [];
      await fake.json('GET /api/fs/project-roots', [
        {path: '/work', can_create: true, can_import: false, problem: ''},
        {path: '/checkout', can_create: false, can_import: true, problem: ''},
      ]);
      await fake.json('GET /api/fs/browse', []);
      await fake.json('GET /api/fs/enrollment', {kind: 'checkout'});
      await fake.route('POST /api/projects', r => { writes.push(r.request().postDataJSON()); return json(r, t.data.projects[0], 201); });
      await fake.route('POST /api/projects/{project}/location', r => { writes.push(r.request().postDataJSON()); return json(r, {...t.data.projects[0], directory: '/checkout'}); });
      await t.open({view: 'projects'}); await t.openCreateForm();
      const form = t.createForm(), dlg = t.page.getByRole('dialog');
      await form.getByRole('button', {name: 'Import', exact: true}).press('Enter');
      await form.getByRole('textbox', {name: 'Project name'}).fill('Notes');
      await form.getByRole('button', {name: 'Browse...'}).press('Enter');
      await dlg.getByRole('button', {name: '/work'}).press('Enter');
      await dlg.getByText(/Choose a subfolder/).waitFor();
      const choose = dlg.getByRole('button', {name: 'Choose this directory'});
      assert.ok(await choose.isDisabled()); await t.shot(`project-root-${t.vpName}.png`);
      await dlg.getByRole('button', {name: 'Up', exact: true}).press('Enter');
      await dlg.getByRole('button', {name: '/checkout'}).press('Enter');
      await choose.click(); await form.getByRole('button', {name: 'Import directory'}).click();
      await t.page.locator('.note.ok', {hasText: '/checkout'}).waitFor();
      assert.deepEqual(writes, [{name: 'Notes'}, {directory: '/checkout'}]);
    }},
  {name: 'Project remotes: a local checkout shows every named remote in the rail and Control Center',
    viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, reducedMotion: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), id = t.data.projectId, reads = [];
      const shared = 'git.example:engineering/service.git', fetchUrl = `https://example.org/${'long-name-'.repeat(12)}.git`;
      const pushUrls = ['mirror.example:engineering/service.git', 'backup.example:engineering/service.git'];
      await fake.route('GET /api/projects', r => json(r, t.data.projects.map(p => p.id === id ? {...p, directory: '/srv/service', git_url: null} : p)));
      await fake.route('GET /api/projects/{project}/git/remotes', r => {
        reads.push(r.params.project);
        return json(r, {remotes: [{name: 'origin', fetch: [shared], push: [shared]}, {name: 'github', fetch: [fetchUrl], push: pushUrls}]});
      });
      await t.open({view: 'projects'}); await t.openRail(); assert.deepEqual(reads, []);
      const rail = t.rail().locator('[aria-labelledby=rail-loc]'), disclosure = rail.locator('summary', {hasText: 'Git remotes'});
      await disclosure.focus(); await t.page.keyboard.press('Enter');
      async function check(panel) {
        const remotes = panel.getByRole('list', {name: 'Git remotes'});
        await remotes.waitFor(); const rows = remotes.getByRole('listitem');
        assert.equal(await rows.count(), 2); assert.match(await rows.first().innerText(), /origin/);
        assert.equal(await rows.first().getByText(shared, {exact: true}).count(), 1);
        assert.match(await rows.last().innerText(), /github[\s\S]*Fetch[\s\S]*Push/);
        for (const url of [fetchUrl, ...pushUrls]) assert.ok(await rows.last().getByText(url, {exact: true}).isVisible());
        assert.equal(await remotes.getByRole('link').count(), 0);
        assert.ok(await remotes.evaluate(e => e.scrollWidth <= e.clientWidth + 1));
      }
      await check(rail); await rail.scrollIntoViewIfNeeded(); await t.shot(`remotes-rail-${t.vpName}.png`);
      await t.page.keyboard.press('Enter'); await rail.getByRole('list', {name: 'Git remotes'}).waitFor({state: 'detached'});
      await rail.getByRole('button', {name: 'Details'}).click();
      const panel = t.page.locator('[aria-labelledby=pl-h]'); await check(panel); await panel.scrollIntoViewIfNeeded();
      assert.ok(reads.length > 0 && reads.every(p => p === id)); await t.shot(`remotes-location-${t.vpName}.png`);
    }},
  {name: 'Project remotes: a late result cannot replace the next checkout; empty, unavailable and failed reads differ',
    needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), original = t.data.projects.find(p => p.id === t.data.projectId);
      const next = {...original, id: 'prj-bbbbbbbb-1111-4111-8111-bbbbbbbbbbbb', name: 'Other checkout', git_url: 'git@example.org:original.git', directory: '/srv/service'};
      await fake.route('GET /api/projects', r => json(r, [{...original, directory: '/srv/service'}, next]));
      let release, status = 200;
      const gate = new Promise(r => { release = r; });
      await fake.route('GET /api/projects/{project}/git/remotes', async r => {
        if (r.params.project === original.id) { await gate; return json(r, {remotes: [{name: 'old-remote', fetch: [], push: []}]}); }
        return status === 200 ? json(r, {remotes: []}) : json(r, {error: 'unavailable'}, status);
      });
      await t.open({view: 'settings'});
      const location = t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}), panel = t.page.locator('[aria-labelledby=pl-h]');
      await location.click(); await panel.getByText('Reading Git remotes…').waitFor();
      await t.rail().getByRole('button', {name: /Other checkout/}).click();
      await panel.getByText('No Git remotes configured.').waitFor();
      const finished = t.page.waitForResponse(r => r.url().endsWith(`${original.id}/git/remotes`)); release(); await finished;
      assert.equal(await panel.getByText('old-remote').count(), 0);
      assert.match(await panel.innerText(), /Clone source[\s\S]*git@example.org:original.git/);
      for (const [code, text] of [[404, /Git remotes are unavailable/], [500, /Could not read Git remotes/]]) {
        status = code;
        await t.page.locator('.cc-nav').getByRole('button', {name: 'Health', exact: true}).click(); await location.click();
        await panel.getByText(text).waitFor();
        assert.equal(await panel.getByText('No Git remotes configured.').count(), 0);
        status = 200;
        await panel.getByRole('button', {name: 'Retry Git remotes'}).press('Enter');
        await panel.getByText('No Git remotes configured.').waitFor();
      }
    }},
  {name: 'Project remotes: remembered projects do not imply that no checkout is enrolled',
    needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
      await t.open();
      const fake = controller(t.page, 'enrollment');
      await fake.route('GET /api/projects', r => json(r, {error: 'unavailable'}, 500));
      await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
      const panel = t.page.locator('[aria-labelledby=pl-h]');
      assert.match(await panel.innerText(), /location is unknown/i);
      assert.doesNotMatch(await panel.innerText(), /Import a checkout to use Git and Files|No Git remotes configured/);
    }},
  ...['Projects', 'Control Center'].map(surface => ({
    name: `${surface}: plain folder confirmation uses the chosen path and permits keyboard cancel without writes`,
    viewports: ['desktop', 'mobile'], needs: ['project', 'fs'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), directory = '/work/notes', writes = [], checks = [];
      const project = t.data.projects.find(p => p.id === t.data.projectId);
      await fake.route('GET /api/fs/enrollment', r => { checks.push(new URL(r.request().url()).searchParams.get('path')); return json(r, {kind: 'plain', agents_md: 'missing'}); });
      await fake.route('POST /api/projects', r => { writes.push(r.request().postDataJSON()); return json(r, {...project, name: 'Notes'}, 201); });
      await fake.route('POST /api/projects/{project}/location', r => { writes.push(r.request().postDataJSON()); return json(r, {...project, directory}); });
      const {form, submit} = await openFolder(t, surface);
      await submit.click(); const preview = form.getByRole('group', {name: 'Confirm folder import'});
      await preview.waitFor(); assert.equal(await preview.locator('code').first().innerText(), directory);
      const guidance = preview.getByRole('checkbox', {name: /Create AGENTS\.md if missing/});
      assert.ok(await guidance.isChecked({timeout: 2000}));
      assert.match(await preview.innerText(), /without Git[\s\S]*files stay in place/i);
      assert.equal(await preview.getByRole('checkbox', {name: 'Also initialize Git'}).isChecked(), false);
      assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      await t.shot(`enroll-confirm-${surface.replace(' ', '-')}-${t.vpName}.png`);
      assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'Cancel');
      await t.page.keyboard.press('Enter'); await preview.waitFor({state: 'detached'}); assert.deepEqual(writes, []);
      await t.page.keyboard.press('Enter'); await preview.waitFor(); await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Enter');
      await t.page.locator('.note.ok', {hasText: directory}).waitFor();
      assert.deepEqual(checks, [directory, directory]);
      assert.deepEqual(writes, [...(surface === 'Projects' ? [{name: 'Notes'}] : []), {directory, create_agents_md: true}]);
    }
  })),
  ...[
    {kind: 'checkout', status: 'missing', selection: 'default', flags: {create_agents_md: true}},
    {kind: 'checkout', status: 'missing', selection: 'opt-out', flags: {}},
    {kind: 'checkout', status: 'existing', selection: 'keep', flags: {}},
    {kind: 'plain', status: 'missing', selection: 'opt-out', flags: {}},
  ].map(({kind, status, selection, flags}) => ({
    name: `Control Center: ${kind} enrollment reviews ${status} root guidance (${selection})`,
    viewports: ['desktop', 'mobile'], needs: ['project', 'fs'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), writes = [], directory = '/work/notes';
      const project = t.data.projects.find(p => p.id === t.data.projectId);
      await fake.route('GET /api/fs/enrollment', r => json(r, {kind, agents_md: status}));
      await fake.route('POST /api/projects/{project}/location', r => { writes.push(r.request().postDataJSON()); return json(r, {...project, directory}); });
      const {form, submit} = await openFolder(t, 'Control Center');
      await submit.click(); const preview = form.getByRole('group', {name: kind === 'plain' ? 'Confirm folder import' : 'Confirm checkout import'});
      await preview.waitFor(); assert.deepEqual(writes, []);
      assert.equal(await preview.locator('code').first().innerText(), directory);
      assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'Cancel');
      const guidance = preview.getByRole('checkbox', {name: /Create AGENTS\.md if missing/});
      if (status === 'existing') {
        assert.match(await preview.innerText(), /already contains AGENTS\.md.*leave it unchanged/s);
        assert.equal(await guidance.count(), 0);
      } else {
        assert.ok(await guidance.isChecked());
        if (selection === 'opt-out') {
          await t.page.keyboard.press('Shift+Tab'); await t.page.keyboard.press('Space');
          assert.equal(await guidance.isChecked(), false); await t.page.keyboard.press('Tab');
        }
      }
      await t.shot(`enroll-${kind}-${selection}-${t.vpName}.png`);
      await t.page.keyboard.press('Tab'); await t.page.keyboard.press('Enter');
      await t.page.locator('.note.ok', {hasText: directory}).waitFor();
      assert.deepEqual(writes, [{directory, ...flags}]);
    }
  })),
  {name: 'Control Center: classification failure blocks changes; legacy and checkout enrollment send no initialization flag',
    needs: ['project', 'fs'], allowResourceErrors: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), writes = [], directory = '/work/notes';
      let status = 403;
      await fake.route('GET /api/fs/enrollment', r => status === 200 ? json(r, {kind: 'checkout'}) : json(r, {error: 'unavailable'}, status));
      await fake.route('POST /api/projects/{project}/location', r => { writes.push(r.request().postDataJSON()); return json(r, {error: 'location refused'}, 400); });
      const {form, submit} = await openFolder(t, 'Control Center');
      await form.getByText(/Otherwise, import does not create the file/).waitFor();
      await submit.click(); await form.getByRole('alert').filter({hasText: 'unavailable'}).waitFor(); assert.deepEqual(writes, []);
      for (status of [404, 200]) {
        await submit.click(); await t.page.getByRole('alert').filter({hasText: 'location refused'}).waitFor();
        await t.page.getByRole('button', {name: 'Dismiss'}).first().click();
      }
      assert.deepEqual(writes, [{directory}, {directory}]);
    }},
  {name: 'Projects: a location failure after project creation names the created project and retry reuses it',
    needs: ['project', 'fs'], allowResourceErrors: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), calls = [], directory = '/work/notes';
      const project = t.data.projects.find(p => p.id === t.data.projectId);
      await fake.route('GET /api/fs/enrollment', r => json(r, {kind: 'plain'}));
      await fake.route('POST /api/projects', r => { calls.push('create'); return json(r, {...project, name: 'Notes'}, 201); });
      await fake.route('POST /api/projects/{project}/location', r => {
        calls.push(r.params.project);
        assert.deepEqual(r.request().postDataJSON(), {directory, initialize_git: true});
        return calls.length === 2 ? json(r, {error: 'permission denied'}, 400) : json(r, {...project, directory});
      });
      const {form, submit} = await openFolder(t, 'Projects');
      await submit.click(); await form.getByText(/controller did not offer to create/).waitFor();
      await form.getByRole('checkbox', {name: 'Also initialize Git'}).check();
      await form.getByRole('button', {name: 'Initialize Git and import'}).click();
      await t.page.getByRole('alert').filter({hasText: /Project Notes was created.*permission denied.*UID and GID/}).waitFor();
      await form.getByRole('button', {name: 'Import directory'}).click();
      await form.getByRole('checkbox', {name: 'Also initialize Git'}).check();
      await form.getByRole('button', {name: 'Initialize Git and import'}).click();
      await t.page.locator('.note.ok', {hasText: directory}).waitFor();
      assert.deepEqual(calls, ['create', project.id, project.id]);
    }},
  {name: 'Projects: enrolling into a project that has a directory always asks to confirm the replacement and names the old directory (CD-7)',
    viewports: ['desktop', 'mobile'], needs: ['project', 'fs'], fn: async t => {
      const fake = controller(t.page, 'enrollment'), id = t.data.projectId, old = '/srv/old-checkout', posts = [];
      await fake.route('GET /api/projects', r => json(r, t.data.projects.map(p => p.id === id ? {...p, directory: old} : p)));
      await fake.route('GET /api/fs/enrollment', r => json(r, {kind: 'checkout'}));
      await fake.route('POST /api/projects/{project}/location', r => { posts.push(r.params.project); return json(r, {...t.data.projects.find(p => p.id === id), directory: '/x'}); });
      const {form} = await openFolder(t, 'Projects');
      await form.getByRole('button', {name: 'Existing project'}).click();
      await t.combo('Destination project').click(); await t.page.getByRole('option').filter({hasText: old}).first().click();
      await form.locator('[data-enroll-replace-hint]').waitFor();
      await form.getByRole('button', {name: 'Import directory'}).click();
      const group = form.getByRole('group', {name: 'Confirm directory replacement'}); await group.waitFor();
      assert.match(await group.locator('[data-enroll-replaces]').innerText(), /already uses \/srv\/old-checkout[\s\S]*does not delete/);
      assert.deepEqual(posts, [], 'a POST went out before the confirmation');
      await t.shot(`enroll-replace-${t.vpName}.png`);
      await group.getByRole('button', {name: 'Cancel'}).click(); assert.equal(await group.count(), 0); assert.deepEqual(posts, []);
    }},
  {name: 'Projects: changing the destination discards both a pending folder check and an open confirmation',
    needs: ['project', 'fs'], fn: async t => {
      const fake = controller(t.page, 'enrollment');
      let release, started;
      const gate = new Promise(r => { release = r; }), checking = new Promise(r => { started = r; });
      await fake.route('GET /api/fs/enrollment', async r => { started(); await gate; return json(r, {kind: 'plain'}); });
      const {form, submit} = await openFolder(t, 'Projects');
      await submit.click(); await checking;
      const checked = t.page.waitForResponse(r => r.url().includes('/fs/enrollment?'));
      await form.getByRole('button', {name: 'Existing project'}).click(); release(); await checked;
      const confirm = form.getByRole('group', {name: 'Confirm folder import'});
      await form.getByRole('button', {name: 'New project'}).click(); assert.equal(await confirm.count(), 0);
      await submit.click(); await confirm.waitFor();
      await form.getByRole('button', {name: 'Clear the chosen directory'}).click();
      assert.equal(await confirm.count(), 0); assert.ok(await submit.isDisabled());
    }},
  ...['Projects', 'Control Center'].map(surface => ({
    name: `${surface}: a viewer cannot start a folder check or enroll`,
    needs: ['project', 'fs'], fn: async t => {
      const fake = controller(t.page, 'enrollment');
      await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true,
        principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}, route_hints: null}));
      const {form, submit} = await openFolder(t, surface, true);
      assert.ok(await submit.isDisabled()); await form.locator('[data-role-need=operator]').waitFor();
    }
  })),
  {name: 'invalid SSH remotes show a reason, set aria-invalid and keep Clone disabled; valid ones enable it', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import', exact: true}).click(); await t.createForm().getByRole('button', {name: 'Clone remote'}).click();
    await t.createForm().getByRole('textbox', {name: 'Name for the cloned project'}).fill('x'); const url = t.createForm().getByRole('textbox', {name: 'SSH remote'}), go = t.createForm().getByRole('button', {name: 'Clone and create'});
    for (const [v, re] of BAD) { await url.fill(v); assert.match(await t.createForm().locator('.hint.bad-t').innerText(), re, v); assert.ok(await go.isDisabled(), 'Clone enabled for ' + v); assert.equal(await url.getAttribute('aria-invalid'), 'true'); }
    await url.fill('https://github.com/org/repo.git'); await t.shot(`after-enroll-invalid-${t.vpName}.png`);
    for (const v of GOOD) { await url.fill(v); assert.equal(await t.createForm().locator('.hint.bad-t').count(), 0, v); assert.ok(!(await go.isDisabled()), 'Clone disabled for ' + v); assert.equal(await url.getAttribute('aria-invalid'), null); }
    assert.ok(t.writes.length === 0);
  }},
  {name: 'the clone form states that SSH credentials stay on the host and has no credential field', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import', exact: true}).click(); await t.createForm().getByRole('button', {name: 'Clone remote'}).click();
    const note = await t.createForm().getByRole('note').innerText(); assert.match(note, /SSH credentials stay on the host/); assert.match(note, /SSH agent/); assert.match(note, /no credential field/);
    const f = await t.page.evaluate(() => [...document.querySelectorAll('input, textarea')].map(e => ({type: e.type, name: e.name, label: (e.closest('label')?.textContent || e.getAttribute('aria-label') || e.placeholder || '').trim()})));
    assert.equal(f.filter(x => x.type === 'password').length, 0, 'password input present'); assert.deepEqual(f.filter(x => /passw|token|secret|credential|private key|passphrase/i.test(x.label + x.name)), []);
  }},
  {name: 'enroll: the directory is chosen with Browse, there is no typed path field, and the button needs a project and a directory', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click();
    const go = t.createForm().locator('form[aria-label="Import project"] .btn.primary');
    assert.equal(await t.createForm().getByRole('textbox', {name: /directory/i}).count(), 0, 'a typed directory field exists'); assert.equal(await t.createForm().locator('output.pf-out').innerText(), 'No directory chosen');
    assert.ok(await go.isDisabled()); await t.createForm().getByRole('button', {name: 'Existing project'}).click(); await t.combo('Destination project').click(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter'); assert.ok(await go.isDisabled(), 'enabled before a directory is chosen');
    await t.createForm().getByRole('button', {name: 'New project'}).click(); assert.equal(await t.createForm().getByRole('combobox', {name: 'Destination project'}).count(), 0);
    assert.ok(t.writes.length === 0);
  }},
  {name: 'Control Center project location: full path shown, enroll form validates, SSH note present', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
    const p = t.data.projects.find(p => p.id === t.data.projectId); const txt = await t.page.locator('#cc-panel').innerText();
    if (p.directory) assert.ok(txt.includes(p.directory), 'full directory not shown'); else assert.match(txt, /no directory/i);
    assert.match(txt, /SSH credentials stay on the host/);
    assert.equal(await t.page.getByRole('textbox', {name: /directory on the controller host/}).count(), 0, 'a typed directory field exists');
    assert.ok(await t.page.locator('form.narrow .btn.primary').isDisabled(), 'Enroll is enabled before a directory is chosen'); await t.shot(`after-location-${t.vpName}.png`);
  }}
]);
