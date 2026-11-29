const {suite, assert} = require('../lib.cjs');

const BAD = [
  ['https://github.com/org/repo.git', /HTTP and HTTPS/], ['http://host/x', /HTTP and HTTPS/], ['git://host/repo', /Only git@host:path/], ['/srv/repo', /Expected git@host:path/],
  ['ssh://user:hunter2@host/repo', /Passwords and tokens/], ['git@host:repo; rm -rf /', /metacharacters/], ['git@host:a b', /metacharacters/], ['git@host:$(id)', /metacharacters/], ['git@host', /Expected/]
];
const GOOD = ['git@github.com:org/repo.git', 'ssh://git@host.example/org/repo.git', 'ssh://host:2222/srv/repo'];

module.exports = suite('enrollment', [
  {name: 'invalid SSH remotes show a reason, set aria-invalid and keep Clone disabled; valid ones enable it', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.rail().getByRole('button', {name: 'Clone from SSH remote'}).click();
    await t.rail().getByRole('textbox', {name: 'Name for the cloned project'}).fill('x'); const url = t.rail().getByRole('textbox', {name: 'SSH remote'}), go = t.rail().getByRole('button', {name: 'Clone and create'});
    for (const [v, re] of BAD) { await url.fill(v); assert.match(await t.rail().locator('.hint.bad-t').innerText(), re, v); assert.ok(await go.isDisabled(), 'Clone enabled for ' + v); assert.equal(await url.getAttribute('aria-invalid'), 'true'); }
    await url.fill('https://github.com/org/repo.git'); await t.shot(`after-enroll-invalid-${t.vpName}.png`);
    for (const v of GOOD) { await url.fill(v); assert.equal(await t.rail().locator('.hint.bad-t').count(), 0, v); assert.ok(!(await go.isDisabled()), 'Clone disabled for ' + v); assert.equal(await url.getAttribute('aria-invalid'), null); }
    assert.ok(t.writes.length === 0);
  }},
  {name: 'the clone form states that SSH credentials stay on the host and has no credential field', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.rail().getByRole('button', {name: 'Clone from SSH remote'}).click();
    const note = await t.rail().getByRole('note').innerText(); assert.match(note, /SSH credentials stay on the host/); assert.match(note, /SSH agent/); assert.match(note, /no credential field/);
    const f = await t.page.evaluate(() => [...document.querySelectorAll('input, textarea')].map(e => ({type: e.type, name: e.name, label: (e.closest('label')?.textContent || e.getAttribute('aria-label') || e.placeholder || '').trim()})));
    assert.equal(f.filter(x => x.type === 'password').length, 0, 'password input present'); assert.deepEqual(f.filter(x => /passw|token|secret|credential|private key|passphrase/i.test(x.label + x.name)), []);
  }},
  {name: 'enroll validation: relative paths are rejected, absolute ones accepted; project must be chosen from the select', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.rail().getByRole('button', {name: 'Enroll existing checkout'}).click();
    const go = t.rail().locator('form[aria-label="Enroll existing checkout"] .btn.primary'), dir = t.rail().getByRole('textbox', {name: /Checkout directory/});
    assert.ok(await go.isDisabled()); await dir.fill('relative/path'); assert.match(await t.rail().locator('.hint.bad-t').innerText(), /absolute path/); assert.ok(await go.isDisabled());
    await dir.fill('/srv/some/checkout'); assert.ok(await go.isDisabled(), 'enabled before a project is chosen'); await t.combo('Project to enroll into').click(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
    assert.ok(!(await go.isDisabled())); assert.ok(t.writes.length === 0);
    await t.rail().getByRole('button', {name: 'New project'}).click(); assert.equal(await t.rail().getByRole('combobox', {name: 'Project to enroll into'}).count(), 0);
  }},
  {name: 'Control Center project location: full path shown, enroll form validates, SSH note present', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
    const p = t.data.projects.find(p => p.id === t.data.projectId); const txt = await t.page.locator('#cc-panel').innerText();
    if (p.directory) assert.ok(txt.includes(p.directory), 'full directory not shown'); else assert.match(txt, /no directory/i);
    assert.match(txt, /SSH credentials stay on the host/);
    const f = t.page.getByRole('textbox', {name: /directory on the controller host/}); await f.fill('nope'); assert.match(await t.page.locator('#reloc-h').innerText(), /absolute path/);
    assert.ok(await t.page.locator('form.narrow .btn.primary').isDisabled()); await t.shot(`after-location-${t.vpName}.png`);
  }}
]);
