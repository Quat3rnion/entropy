const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openFolder(t, surface, viewer = false) {
  const fake = controller(t.page, 'enrollment');
  if (!viewer) {
    await fake.json('GET /api/fs/project-roots', [{path: '/work', can_create: true, can_import: false, problem: ''}]);
    await fake.route('GET /api/fs/browse', r => json(r, new URL(r.request().url()).searchParams.get('path') === '/work'
      ? [{name: 'notes', path: '/work/notes', kind: 'directory', size: 0}] : []));
  }
  if (surface === 'Control Center') await fake.json('GET /api/projects', t.data.projects.map(p => ({...p, directory: null, ssh_location: null})));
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
  ...['existing', 'plain', 'clone', 'init'].map(mode => ({name: `SSH location: review ${mode} folder separately from attachment and detachment`,
    viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, reducedMotion: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), project = t.data.projectId, profile_id = 'ssh-builder';
      const ops = ['GET /api/ssh/profiles', 'POST /api/ssh/provision', 'POST /api/ssh/browse', 'POST /api/ssh/location', 'POST /api/ssh/checkout'];
      const hints = ops.map(op => { const [method, path] = op.split(' '); return {method, path, allowed: true}; });
      await fake.json('GET /api/auth/state', {required: true, env_forced: false, has_users: true,
        principal: {id: 'admin', name: 'admin', role: 'admin'}, route_hints: hints});
      const previous = t.vpName === 'desktop' ? {directory: '/srv/old', ssh_location: null}
        : {directory: null, ssh_location: {profile_id, directory: '/home/dev/old'}};
      let current = {...t.data.projects.find(p => p.id === project), ...previous}, installs = 0, moves = 0;
      await fake.route('GET /api/projects', r => json(r, [current]));
      await fake.json('GET /api/projects/{project}/git/remotes', {remotes: []});
      await fake.json(ops[0], [{id: profile_id, project_id: project, alias: 'builder', name: 'Build host',
        user: 'dev', address: 'host.invalid', port: 22, key_refs: ['installed'], agent_keys: [], jump: null,
        pin: {key: 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI' + 'A'.repeat(43), fingerprint: 'SHA256:' + 'a'.repeat(43)}, candidate: null}]);
      const create = mode === 'clone' || mode === 'init', name = 'new-repo', url = 'https://git.example.test/team/repo.git';
      const directory = create ? `/home/dev/${name}` : '/home/dev/my app', browse = [];
      let creations = 0;
      await fake.route(ops[4], r => {
        assert.deepEqual(r.request().postDataJSON(), {project, profile_id, directory: '/home/dev', name,
          action: mode, ...(mode === 'clone' ? {url} : {}), approved: true});
        creations++;
        return json(r, {directory, checkout: true});
      });
      await fake.route(ops[1], r => {
        assert.deepEqual(r.request().postDataJSON(), {project, profile_id, approved: true}); installs++;
        return json(r, {project_id: project, profile_id, host_fingerprint: 'SHA256:' + 'a'.repeat(43),
          arch: 'X86_64', digest: 'b'.repeat(64), remote_path: '/home/dev/.local/entropy/helper', installed_at: 1796240000});
      });
      await fake.route(ops[2], r => {
        const body = r.request().postDataJSON();
        browse.push(body.directory);
        assert.deepEqual(body, {project, profile_id, directory: browse.length === 1 ? '' : directory});
        return json(r, {directory: body.directory || '/home/dev', checkout: !!body.directory && mode !== 'plain',
          entries: body.directory ? [] : [{name: 'my app', path: 'my app', kind: 'directory', size: 0, modified: null},
            {name: 'secret', path: 'secret', kind: 'symlink', size: 0, modified: null}]});
      });
      await fake.route(ops[3], r => {
        if (moves) {
          assert.deepEqual(r.request().postDataJSON(), {project, profile_id: null, approved: true, directory: null,
            expected_directory: null, expected_ssh_location: {profile_id, directory}});
          moves++; current = {...current, ssh_location: null};
          return json(r, current);
        }
        assert.deepEqual(r.request().postDataJSON(), {project, profile_id, approved: true, directory,
          expected_directory: previous.directory, expected_ssh_location: previous.ssh_location});
        moves++; current = {...current, directory: null, ssh_location: {profile_id, directory}};
        return json(r, current);
      });
      await t.open({view: 'settings'});
      await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
      const panel = t.page.getByRole('region', {name: 'SSH profiles'}), location = t.page.locator('[aria-labelledby=pl-h]');
      const action = name => panel.getByRole('button', {name, exact: true});
      await panel.getByText('Host key pinned', {exact: true}).waitFor();
      assert.equal(installs, 0); assert.deepEqual(browse, []);
      await action('Set up remote checkout').press('Enter', {timeout: 3500});
      assert.equal(installs, 0);
      await action('Approve helper installation').press('Enter');
      await action('Open my app').waitFor();
      assert.equal(installs, 1); assert.equal(await action('Open secret').count(), 0);
      if (create) {
        await action(mode === 'clone' ? 'Clone repository' : 'Initialize repository').press('Enter', {timeout: 3000});
        const field = panel.getByLabel('New folder name', {exact: true});
        await field.fill('../unsafe');
        assert.ok(await action('Review creation').isDisabled());
        await field.fill(name);
        if (mode === 'clone') {
          const source = panel.getByLabel('Repository URL', {exact: true});
          await source.fill('https://user:password@git.example.test/repo.git');
          assert.ok(await action('Review creation').isDisabled());
          await source.fill(url);
        }
        await action('Review creation').press('Enter');
        assert.equal(creations, 0); assert.equal(moves, 0);
        assert.ok((await panel.innerText()).includes(directory));
        const approve = action(mode === 'clone' ? 'Approve clone' : 'Approve initialization');
        await approve.scrollIntoViewIfNeeded();
        await t.shot(`ssh-${mode}-${t.vpName}.png`);
        await approve.press('Enter');
        await action('Approve checkout change').waitFor({timeout: 4000});
        assert.equal(creations, 1);
      } else {
        await action('Open my app').press('Enter');
        await panel.getByText(directory, {exact: true}).waitFor({timeout: 5000});
        assert.ok(await action('Review checkout').isEnabled());
        await action('Review checkout').press('Enter');
        if (mode === 'plain') assert.match(await panel.innerText(), /Git will not be initialized/i);
      }
      assert.equal(moves, 0);
      assert.match(await panel.innerText(), /board.*No files are copied/i);
      await action('Approve checkout change').scrollIntoViewIfNeeded();
      await t.shot(`ssh-location-${mode}-${t.vpName}.png`);
      await action('Approve checkout change').press('Enter');
      await location.getByText(directory, {exact: true}).waitFor();
      assert.equal(moves, 1); assert.match(await location.innerText(), /SSH/);
      assert.equal(await location.getByRole('button', {name: 'Import directory'}).count(), 0);
      assert.ok(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
      if (mode !== 'existing') {
        await action('Detach SSH checkout').press('Enter', {timeout: 3000});
        assert.equal(moves, 1);
        assert.ok((await panel.innerText()).includes(directory));
        await action('Cancel detachment').press('Enter');
        assert.equal(moves, 1);
        await action('Detach SSH checkout').press('Enter');
        await action('Approve detachment').scrollIntoViewIfNeeded();
        if (mode === 'plain') await t.shot(`ssh-detach-${t.vpName}.png`);
        await action('Approve detachment').press('Enter');
        await location.getByText('no directory', {exact: true}).waitFor({timeout: 4000});
        assert.equal(moves, 2); assert.equal(creations, create ? 1 : 0);
        assert.ok(await location.getByRole('button', {name: 'Import directory'}).isDisabled());
        return;
      }
      await t.go('projects'); await t.openCreateForm();
      const form = t.createForm();
      await form.getByRole('button', {name: 'Import', exact: true}).click();
      await form.getByRole('button', {name: 'Existing project'}).click();
      assert.ok(await form.getByRole('combobox', {name: 'Destination project'}).isDisabled());
    }})),
  {name: 'SSH profiles: create a profile, scan, compare and pin the exact fingerprint',
    viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, reducedMotion: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), project = t.data.projectId;
      const role = t.vpName === 'desktop' ? 'admin' : 'owner';
      const ops = ['GET /api/ssh/profiles', 'POST /api/ssh/profiles', 'GET /api/ssh/keys', 'POST /api/ssh/keys/generate',
        'POST /api/ssh/profiles/{id}/scan', 'POST /api/ssh/profiles/{id}/confirm', 'GET /api/ssh/agent-keys'];
      const hints = ops.map(op => { const [method, path] = op.split(' '); return {method, path, allowed: true}; });
      await fake.json('GET /api/auth/state', {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}, route_hints: hints});
      await fake.route('GET /api/projects', r => json(r, t.data.projects.map(p => ({...p, directory: role === 'admin' ? null : '/srv/service'}))));
      await fake.json('GET /api/projects/{project}/git/remotes', {remotes: []});
      const fingerprint = 'SHA256:' + 'a'.repeat(43), key = 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI' + 'A'.repeat(43);
      const generated = {key_ref: 'controller-test', public_key: key, fingerprint: 'SHA256:' + 'b'.repeat(43)};
      const candidate = {key, fingerprint}, id = 'ssh-test';
      let profile;
      await fake.route(ops[0], r => {
        assert.equal(new URL(r.request().url()).searchParams.get('project'), project);
        return json(r, profile ? [profile] : []);
      });
      const agent = {key_ref: 'SHA256:' + 'c'.repeat(43), public_key: key};
      const agentOnly = role === 'owner';
      await fake.route(ops[2], r => json(r, profile && !agentOnly ? ['installed'] : []));
      await fake.route(ops[6], r => json(r, profile && agentOnly ? [agent] : []));
      await fake.route(ops[3], r => {
        assert.equal(r.request().postData(), null);
        return json(r, generated, 201);
      });
      await fake.route(ops[1], r => {
        const body = r.request().postDataJSON();
        if (profile) {
          assert.deepEqual(body, {project_id: project, alias: 'target', name: 'Target', address: 'target.invalid', user: 'dev',
            port: 22, key_refs: agentOnly ? [] : ['installed'], agent_keys: agentOnly ? [agent] : [], jump: id});
          return json(r, {...body, id: 'ssh-target', pin: null, candidate: null}, 201);
        }
        assert.deepEqual(body, {project_id: project, alias: 'builder', name: 'Build host', address: 'host.invalid', user: 'dev',
          port: 22, key_refs: [generated.key_ref], agent_keys: [], jump: null});
        profile = {...body, id, pin: null, candidate: null};
        return json(r, profile, 201);
      });
      await fake.route(ops[4], r => {
        assert.equal(r.params.id, id); assert.deepEqual(r.request().postDataJSON(), {project});
        profile.candidate = candidate;
        return json(r, profile);
      });
      await fake.route(ops[5], r => {
        assert.equal(r.params.id, id); assert.deepEqual(r.request().postDataJSON(), {project, fingerprint});
        profile.pin = candidate; profile.candidate = null;
        return json(r, profile);
      });
      await t.open({view: 'settings'});
      await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
      const panel = t.page.getByRole('region', {name: 'SSH profiles'});
      const button = name => panel.getByRole('button', {name, exact: true});
      await panel.getByText('No SSH profiles for this project.').waitFor();
      await button('Add SSH profile').press('Enter');
      const agents = panel.getByRole('combobox', {name: 'SSH agent identities'});
      assert.ok(await agents.isDisabled({timeout: 3000}));
      for (const [label, value] of [['Profile name', 'Build host'], ['Alias', 'builder'], ['Host address', 'host.invalid'], ['SSH user', 'dev']]) {
        await panel.getByLabel(label, {exact: true}).fill(value);
      }
      assert.ok(await button('Save profile').isDisabled());
      await button('Generate key pair').press('Enter');
      await panel.getByText(key, {exact: true}).waitFor();
      const keys = panel.getByRole('combobox', {name: 'Controller keys'});
      await keys.scrollIntoViewIfNeeded(); await keys.click(); await keys.fill('controller'); await keys.press('Enter');
      await button('Save profile').press('Enter');
      await button('Scan host key').press('Enter');
      const confirmation = panel.getByLabel('Verified host fingerprint');
      await confirmation.fill(fingerprint.toUpperCase());
      assert.ok(await button('Pin host key').isDisabled());
      await confirmation.fill(fingerprint);
      await confirmation.evaluate(el => el.scrollIntoView({block: 'center'}));
      assert.ok(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
      await t.shot(`ssh-verify-${t.vpName}.png`);
      await button('Pin host key').press('Enter');
      await panel.getByText('Host key pinned', {exact: true}).waitFor();
      assert.equal(await confirmation.count(), 0);
      await button('Add SSH profile').press('Enter');
      for (const [label, value] of [['Profile name', 'Target'], ['Alias', 'target'], ['Host address', 'target.invalid'], ['SSH user', 'dev']]) {
        await panel.getByLabel(label, {exact: true}).fill(value);
      }
      const jump = panel.getByRole('combobox', {name: 'Jump host (optional)'});
      await jump.click(); await jump.fill('Build'); await jump.press('Enter'); await jump.press('Tab');
      assert.equal(await jump.inputValue(), 'Build host');
      const picker = agentOnly ? agents : keys;
      assert.ok(await (agentOnly ? keys : agents).isDisabled());
      await picker.click(); await picker.fill(agentOnly ? 'cccc' : 'installed'); await picker.press('Enter'); await picker.press('Tab');
      assert.equal(await panel.getByRole('textbox', {name: /key/i}).count(), 0);
      assert.ok(await button('Save profile').isEnabled());
      assert.ok(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
      await t.shot(`ssh-form-${t.vpName}.png`);
      await button('Save profile').press('Enter');
      await panel.getByText('Target', {exact: true}).waitFor();
    }},
  {name: 'SSH profiles: an operator cannot access project SSH setup',
    needs: ['project'], noWaitRows: true, fn: async t => {
      const fake = controller(t.page, 'enrollment'), reads = [];
      await fake.json('GET /api/auth/state', {required: true, env_forced: false, has_users: true,
        principal: {id: 'operator', name: 'operator', role: 'operator'}, route_hints: []});
      t.page.on('request', r => { if (r.url().includes('/api/ssh/')) reads.push(r.url()); });
      await t.open({view: 'settings'});
      await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
      await t.page.locator('[aria-labelledby=pl-h]').waitFor();
      assert.match(await t.page.locator('.main').innerText(), /Sign in as an admin or owner to manage SSH profiles/);
      assert.deepEqual(reads, []);
    }},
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
      await fake.route('GET /api/projects', r => json(r, t.data.projects.map(p => p.id === id ? {...p, directory: '/srv/service', ssh_location: null, git_url: null} : p)));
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
      const next = {...original, id: 'prj-bbbbbbbb-1111-4111-8111-bbbbbbbbbbbb', name: 'Other checkout', git_url: 'git@example.org:original.git', directory: '/srv/service', ssh_location: null};
      await fake.route('GET /api/projects', r => json(r, [{...original, directory: '/srv/service', ssh_location: null}, next]));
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
      const project = {...t.data.projects.find(p => p.id === t.data.projectId), directory: null, ssh_location: null};
      await fake.json('GET /api/projects', [project]);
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
      await fake.route('GET /api/projects', r => json(r, t.data.projects.map(p => p.id === id ? {...p, directory: old, ssh_location: null} : p)));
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
    assert.ok(await go.isDisabled());
    await t.createForm().getByRole('button', {name: 'Existing project'}).click();
    if (t.data.projects.some(p => !p.ssh_location)) {
      await t.combo('Destination project').click(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
      assert.ok(await go.isDisabled(), 'enabled before a directory is chosen');
    } else assert.ok(await t.combo('Destination project').isDisabled());
    await t.createForm().getByRole('button', {name: 'New project'}).click(); assert.equal(await t.createForm().getByRole('combobox', {name: 'Destination project'}).count(), 0);
    assert.ok(t.writes.length === 0);
  }},
  {name: 'Control Center project location: full path shown, enroll form validates, SSH note present', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
    const p = t.data.projects.find(p => p.id === t.data.projectId); const txt = await t.page.locator('#cc-panel').innerText();
    const directory = p.ssh_location?.directory ?? p.directory;
    if (directory) assert.ok(txt.includes(directory), 'full directory not shown'); else assert.match(txt, /no directory/i);
    assert.match(txt, /SSH credentials stay on the host/);
    assert.equal(await t.page.getByRole('textbox', {name: /directory on the controller host/}).count(), 0, 'a typed directory field exists');
    const enroll = t.page.locator('form.narrow .btn.primary');
    if (p.ssh_location) assert.equal(await enroll.count(), 0);
    else assert.ok(await enroll.isDisabled(), 'Enroll is enabled before a directory is chosen');
    await t.shot(`after-location-${t.vpName}.png`);
  }}
]);
