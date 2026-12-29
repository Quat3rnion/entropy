// Opt in with SUITES=checkout. Never edit a developer checkout or start a shell on a remote controller.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const button = (t, name) => t.page.getByRole('button', {name, exact: true});
const entry = (t, path) => t.page.locator(`[data-path="${path}"]`);
const both = {viewports: ['desktop', 'mobile'], needs: ['directory']};
function scratch(t) {
  assert.equal(new URL(BASE).hostname, '127.0.0.1');
  assert.equal(process.env.SCRATCH_FIXTURES, '1', 'set SCRATCH_FIXTURES=1 only on a disposable seeded controller');
  assert.match(t.data.directory, /^\/arboretum\/.+\/fs\/checkout$/);
}
const noOverflow = async t => assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
const shellText = (t, text) => t.page.waitForFunction(value => document.querySelector('.xterm-rows')?.textContent.includes(value), text);
function fileRequest(t, path, op, extra = {}) {
  return t.page.evaluate(async ({url, payload}) => {
    const res = await fetch(url, {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(payload)});
    if (!res.ok) throw new Error(`File request failed: ${res.status}`);
    return res.json();
  }, {url: `${BASE}api/fs/${op}`, payload: {project: t.data.projectId, path, ...extra}});
}

module.exports = suite('checkout', [
  {...both, name: 'SSH checkout uses remote Files and reconnects only the original terminal without replay', allowResourceErrors: true, fn: async t => {
    const fake = controller(t.page, 'checkout'), project = t.data.projectId, directory = '/home/dev/checkout', session = 'original';
    const page = t.page, inputs = [];
    let opens = 0, offline = false, closes = 0;
    await page.clock.install();
    await fake.json('GET /api/projects', t.data.projects.map(p => ({...p, directory: null, ssh_location: {profile_id: 'remote', directory}})));
    await fake.route('GET /api/fs/project', r => {
      assert.equal(new URL(r.request().url()).searchParams.get('project'), project);
      return json(r, [{name: 'remote.md', path: 'remote.md', kind: 'file', size: 10}]);
    });
    await fake.json('GET /api/fs/read', {text: 'SSH preview', truncated: false});
    await fake.json('POST /api/fs/access', {edit: true, terminal: true});
    await fake.route('POST /api/terminal/open', r => {
      assert.equal(r.request().postDataJSON().project, project); opens++;
      return json(r, {session});
    });
    await fake.route('POST /api/terminal/input', r => {
      const body = r.request().postDataJSON();
      assert.equal(body.session, session);
      inputs.push(Buffer.from(body.data, 'base64').toString());
      if (inputs.length === 1) return json(r, {error: 'lost the reply'}, 503);
      return json(r, {});
    });
    await fake.route('POST /api/terminal/poll', r => {
      assert.deepEqual(r.request().postDataJSON(), {project, session});
      return offline ? json(r, {error: 'offline'}, 503) : json(r, {output: '', exited: false});
    });
    await fake.json('POST /api/terminal/resize', {});
    await fake.route('POST /api/terminal/close', r => { closes++; return json(r, {}); });
    await t.open({view: 'files'});
    const tree = page.locator('[aria-labelledby=ft-h]');
    await tree.waitFor({timeout: 4000});
    assert.match(await tree.innerText(), /SSH.*\/home\/dev\/checkout/);
    await entry(t, 'remote.md').press('Enter');
    await page.getByText('SSH preview', {exact: false}).waitFor();
    await t.shot(`ssh-files-${t.vpName}.png`);
    await t.go('terminal');
    const shell = page.locator('[aria-labelledby=terminal-h]');
    assert.match(await shell.innerText(), /remote SSH account/);
    assert.ok((await shell.innerText()).includes(directory));
    assert.equal(opens, 0);
    await button(t, 'Open terminal').press('Enter');
    await shell.getByText('Connected', {exact: true}).waitFor();
    const input = page.locator('.xterm-helper-textarea');
    await input.press('a');
    await shell.getByText('Reconnecting', {exact: true}).waitFor({timeout: 4000});
    await input.press('b');
    await t.shot(`ssh-reconnect-${t.vpName}.png`);
    await shell.getByText('Connected', {exact: true}).waitFor({timeout: 5000});
    const sent = page.waitForResponse(r => r.url().endsWith('/terminal/input') && r.ok());
    await input.press('c'); await sent;
    assert.deepEqual(inputs, ['a', 'c']);
    offline = true;
    await shell.getByText('Reconnecting', {exact: true}).waitFor();
    await page.clock.fastForward(120001);
    await shell.getByText('Closed', {exact: true}).waitFor({timeout: 4000});
    assert.equal(opens, 1); assert.equal(closes, 1);
    await noOverflow(t);
  }},
  {...both, name: 'Files masks secrets and Terminal waits for an explicit open', fn: async t => {
    await t.open({view: 'files'});
    await entry(t, 'settings.conf').click();
    const preview = t.page.getByLabel('Contents of settings.conf');
    await preview.waitFor();
    assert.doesNotMatch(await preview.innerText(), /hunter2hunter2/);
    await button(t, 'Edit file').waitFor();
    await t.page.getByText(/including unmasked secrets/).waitFor();
    await entry(t, 'big.log').click();
    await t.page.getByText(/Truncated: the controller/).waitFor();
    await button(t, 'Edit file').waitFor();
    await entry(t, 'data.bin').click();
    await t.page.getByLabel('Contents of data.bin').waitFor();
    assert.equal(await button(t, 'Edit file').count(), 0);
    await t.go('terminal');
    await button(t, 'Open terminal').waitFor();
    await t.page.getByText('Host shell.', {exact: true}).waitFor();
    assert.equal(await t.page.locator('.screen').isVisible(), false);
    await noOverflow(t);
    await t.shot(`terminal-closed-${t.vpName}.png`);
  }},
  {...both, writes: true, name: 'WRITE Files opens fresh unmasked text, saves CRLF and forgets it on project close', fn: async t => {
    scratch(t);
    const path = 'settings.conf', page = t.page;
    await t.open({view: 'files'});
    await entry(t, path).click();
    await t.page.getByLabel(`Contents of ${path}`).waitFor();
    assert.equal((await fileRequest(t, path, 'access')).edit, true);
    const source = await fileRequest(t, path, 'edit');
    const text = 'fresh\r\n' + source.text.replace(/\r?\n/g, '\r\n');
    await fileRequest(t, path, 'save', {version: source.version, text});
    await button(t, 'Edit file').click();
    const editor = page.getByLabel(`Edit ${path}`, {exact: true});
    await editor.waitFor();
    assert.ok((await editor.innerText()).includes('hunter2hunter2'), 'expected the original fixture');
    assert.ok((await editor.innerText()).includes('fresh'), 'expected a fresh read');
    await editor.press('Control+Home'); await page.keyboard.insertText('updated ');
    await button(t, 'Save').click();
    await page.getByText('Saved', {exact: true}).waitFor();
    const current = await fileRequest(t, path, 'edit');
    assert.ok(current.text === `updated ${text}`, 'CRLF or original text changed');
    await fileRequest(t, path, 'save', {version: current.version, text: source.text});
    await t.openRail();
    await button(t, 'Close project').click();
    await editor.waitFor({state: 'detached'});
    assert.equal(await page.locator('.cm-editor').count(), 0);
    assert.ok(!(await page.locator('body').textContent()).includes('hunter2hunter2'));
  }},
  {...both, writes: true, allowResourceErrors: true, name: 'WRITE Files saves the full source and keeps conflicting edits', fn: async t => {
    scratch(t);
    const page = t.page, path = 'src/main.rs';
    const post = (op, extra) => fileRequest(t, path, op, extra);
    await t.open({view: 'files'});
    await entry(t, 'src').click();
    await entry(t, path).click();
    await button(t, 'Edit file').press('Enter');
    const editor = page.getByLabel(`Edit ${path}`, {exact: true});
    await editor.waitFor();
    const source = await post('edit');
    assert.ok(await editor.locator('.cm-line span').count() > 0, 'expected syntax highlighting');
    const extra = '// test é';
    await editor.press('Control+Home'); await page.keyboard.insertText(extra); await page.keyboard.press('Enter');
    await page.getByText('Unsaved changes', {exact: true}).waitFor();
    await noOverflow(t); await t.shot(`editor-${t.vpName}.png`);
    const dialog = page.waitForEvent('dialog').then(async d => { await d.dismiss(); assert.match(d.message(), /Discard unsaved changes/); });
    await entry(t, 'README.md').click(); await dialog;
    await editor.press('Control+s');
    await page.getByText('Saved', {exact: true}).waitFor();
    const current = await post('edit');
    assert.equal(current.text, `${extra}\n${source.text}`);
    await post('save', {version: current.version, text: source.text});
    await editor.press('Control+End'); await page.keyboard.insertText('// local');
    await button(t, 'Save').click();
    await page.getByText(/file changed on disk/).waitFor();
    assert.match(await editor.innerText(), /local/);
    assert.equal((await post('edit')).text, source.text);
    page.once('dialog', d => d.accept());
    await button(t, 'Reload from disk').click();
    await editor.waitFor();
    assert.doesNotMatch(await editor.innerText(), /local/);
    await button(t, 'Close editor').click();
  }},
  {...both, writes: true, name: 'WRITE Terminal interactive input, paste, resize, close and reopen', fn: async t => {
    scratch(t);
    const page = t.page;
    await t.open({view: 'terminal'});
    const connected = () => page.getByText('Connected', {exact: true}).waitFor();
    await button(t, 'Open terminal').press('Enter'); await connected();
    await page.keyboard.type('printf "UI-%s\\n" 123'); await page.keyboard.press('Enter');
    await shellText(t, 'UI-123');
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    // The controller starts the account's shell, which can be fish rather than Bash.
    await page.evaluate(() => navigator.clipboard.writeText("pwd | sed 's|.*/|CWD-|'"));
    await button(t, 'Paste').click();
    await page.waitForFunction(() => document.activeElement?.classList.contains('xterm-helper-textarea'));
    await page.keyboard.press('Enter');
    await shellText(t, 'CWD-checkout');
    await noOverflow(t); await t.shot(`terminal-${t.vpName}.png`);
    const resize = page.waitForResponse(r => r.url().endsWith('/terminal/resize') && r.ok());
    await page.setViewportSize({width: t.vp.width + 100, height: t.vp.height - 90}); await resize;
    await page.keyboard.press('Shift+Tab');
    assert.ok(await button(t, 'Close terminal').evaluate(e => document.activeElement === e));
    await button(t, 'Clear').click();
    await page.waitForFunction(() => !document.querySelector('.xterm-rows').textContent.includes('UI-123'));
    await button(t, 'Close terminal').click();
    await page.getByText('Closed', {exact: true}).waitFor();
    await button(t, 'Open terminal').click(); await connected();
    await page.keyboard.type('exit'); await page.keyboard.press('Enter');
    await button(t, 'Reopen terminal').waitFor();
    await button(t, 'Reopen terminal').click(); await connected();
    const close = page.waitForResponse(r => r.url().endsWith('/terminal/close') && r.ok());
    page.once('dialog', d => { assert.match(d.message(), /open terminal/); return d.accept(); });
    await t.go('files'); await close;
  }}
]);
