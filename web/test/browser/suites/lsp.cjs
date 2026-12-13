// M7.19: Control Center, Language servers (GET /api/lsp, PUT /api/lsp/:language). Success paths use a stateful MOCK of the two routes, so the
// read-only pass writes nothing. The live test reads whatever the real controller answers (the registry with rust-analyzer and clangd installed
// on the current host, or HTTP 404 from an older controller) and compares the page with it.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'lsp');
const {json} = require('./_shared.cjs');

const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const VP = ['desktop', 'tablet', 'mobile'];
const call = async p => { const r = await fetch(BASE + 'api' + p); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };
const panel = async t => { await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Language servers', exact: true}).click(); await t.page.locator('[data-lsp]').waitFor(); await t.page.waitForTimeout(250); };
const row = (t, lang) => t.page.locator(`[data-lsp-row="${lang}"]`);

// The registry as e26033e declares it; installed only where this host has the binary (rust-analyzer, clangd).
const REG = [
  ['rust', 'rust-analyzer', 'rustup component add rust-analyzer', 'a Rust toolchain for the project (cargo)'],
  ['typescript', 'typescript-language-server', 'npm install -g typescript-language-server typescript', 'Node.js and a TypeScript version resolvable from the project'],
  ['javascript', 'typescript-language-server', 'npm install -g typescript-language-server typescript', 'Node.js and a TypeScript version resolvable from the project'],
  ['python', 'pyright-langserver', 'npm install -g pyright', 'the Python environment the project uses'],
  ['go', 'gopls', 'go install golang.org/x/tools/gopls@latest', "the Go toolchain and the project's modules"],
  ['c', 'clangd', "apt install clangd (or your platform's LLVM package)", 'compile_commands.json in the project for accurate results'],
  ['cpp', 'clangd', "apt install clangd (or your platform's LLVM package)", 'compile_commands.json in the project for accurate results'],
  ['shell', 'bash-language-server', 'npm install -g bash-language-server', 'ShellCheck on PATH for lint diagnostics'],
  ['lua', 'lua-language-server', "download a release from the LuaLS project, or use your package manager", ''],
  ['html', 'vscode-html-language-server', 'npm install -g vscode-langservers-extracted', 'Node.js'],
  ['css', 'vscode-css-language-server', 'npm install -g vscode-langservers-extracted', 'Node.js'],
  ['json', 'vscode-json-language-server', 'npm install -g vscode-langservers-extracted', 'Node.js'],
  ['yaml', 'yaml-language-server', 'npm install -g yaml-language-server', 'Node.js']
];
const HOST = {'rust-analyzer': '/home/op/.cargo/bin/rust-analyzer', clangd: '/usr/bin/clangd', '/opt/llvm/bin/clangd': '/opt/llvm/bin/clangd'};
// Behaves like the controller: an override decides the command; a disabled language does not resolve; an empty-string command never resolves.
function fakeLsp(t, {overrides = [], failPut = '', status = 200} = {}) {
  const st = {overrides: overrides.map(o => ({...o})), puts: [], failPut};
  const view = () => ({servers: REG.map(([language, command, hint, prerequisite]) => { const o = st.overrides.find(x => x.language === language); const cmd = o?.command ?? command; const path = o && !o.enabled ? null : HOST[cmd];
    return {language, command, installed: !!path, resolved_path: path ?? '', install_hint: path ? null : hint, prerequisite}; }), overrides: st.overrides});
  fake(t.page).route(['GET /api/lsp', 'PUT /api/lsp/{language}'], r => {
    const req = r.request(), lang = new URL(req.url()).pathname.split('/')[3];
    if (status !== 200) return json(r, {error: 'not found'}, status);
    if (req.method() === 'GET') return json(r, view());
    const body = JSON.parse(req.postData()); st.puts.push({lang, body});
    if (st.failPut) return json(r, {error: st.failPut}, 400); if (!REG.some(x => x[0] === lang)) return json(r, {error: `unknown language '${lang}'`}, 400);
    const rec = {language: lang, command: typeof body.command === 'string' ? body.command : null, enabled: body.enabled !== false}; st.overrides = [...st.overrides.filter(o => o.language !== lang), rec]; return json(r, rec);
  });
  return st;
}

module.exports = suite('lsp', [
  {name: '5.13: copy a language server install hint without running it', viewports: ['desktop', 'mobile'], noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/lsp'], r => json(r, {servers: [
      {language: 'python', command: 'pyright-langserver', installed: false, install_hint: 'npm install -g pyright'},
      {language: 'test', command: 'test-server', installed: false, install_hint: 'API_TOKEN=fixture-secret-value install'}
    ], overrides: []}));
    await panel(t);
    assert.doesNotMatch(await row(t, 'test').innerText(), /fixture-secret-value/);
    assert.equal(await row(t, 'test').getByRole('button', {name: /Copy/}).count(), 0);
    const py = row(t, 'python'), hint = py.locator('[data-lsp-hint]');
    await hint.scrollIntoViewIfNeeded(); await t.shot(`install-hint-${t.vpName}.png`);
    const copy = py.getByRole('button', {name: 'Copy python install hint'});
    assert.ok(await copy.isVisible(), 'no Copy action for the install hint');
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await copy.focus(); await t.page.keyboard.press('Enter');
    await py.getByRole('status').filter({hasText: 'Copied'}).waitFor();
    assert.equal(await t.page.evaluate(() => navigator.clipboard.readText()), 'npm install -g pyright');
    await t.page.evaluate(() => { navigator.clipboard.writeText = async () => { throw new Error('denied'); }; });
    await copy.click(); await py.getByRole('status').filter({hasText: 'Select the hint'}).waitFor();
    await noOverflow(t);
  }},
  {name: 'lsp: Check installed servers requests a fresh read, reports progress and shows the new results', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    let reads = 0, release;
    const pending = new Promise(resolve => { release = resolve; });
    await fake(t.page).route(['GET /api/lsp'], async r => {
      if (++reads > 1) await pending;
      return json(r, {servers: [
        {language: 'typescript', command: 'typescript-language-server', installed: reads > 1,
          ...(reads > 1 ? {resolved_path: '/usr/bin/typescript-language-server'} : {lookup_issue: 'permission_denied'})},
        {language: 'shell', command: 'bash-language-server', installed: false, lookup_issue: 'not_executable'}
      ], overrides: []});
    });
    await panel(t);
    const check = t.page.getByRole('button', {name: 'Check installed servers', exact: true});
    assert.equal(await check.count(), 1, 'manual check is not labelled');
    const ts = row(t, 'typescript'), sh = row(t, 'shell');
    assert.equal(await ts.locator('[data-lsp-state]').innerText(), 'Not accessible');
    assert.match(await ts.innerText(), /permission/i); assert.match(await sh.innerText(), /not executable/i);
    assert.equal(await t.page.locator('[data-lsp-hint]').count(), 0);
    await check.focus(); await t.page.keyboard.press('Enter');
    try {
      await t.page.getByRole('status').filter({hasText: /Checking installed servers/}).waitFor();
      assert.ok(await check.isDisabled());
    } finally { release(); }
    await ts.locator('[data-lsp-path]').waitFor();
    assert.equal(await ts.locator('[data-lsp-path]').innerText(), '/usr/bin/typescript-language-server');
    assert.match(await t.page.locator('[data-lsp-summary]').innerText(), /1 installed, 1 unavailable, 0 disabled/);
    assert.ok(await check.isEnabled()); assert.equal(reads, 2);
    await t.page.locator('[data-lsp]').evaluate(el => el.scrollIntoView({block: 'start'}));
    await t.shot(`lsp-check-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'lsp: Language servers is a Control Center panel; every registry language is a row with its server, state, resolved path or install command, and prerequisites as warnings', viewports: VP, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeLsp(t); await panel(t); const rows = t.page.locator('[data-lsp-row]'); await rows.first().waitFor();
    assert.deepEqual(await rows.evaluateAll(es => es.map(e => e.dataset.lspRow)), REG.map(r => r[0])); assert.equal(await t.page.locator('[data-lsp-count]').innerText(), '13'); assert.match(await t.page.locator('[data-lsp-summary]').innerText(), /3 installed, 10 unavailable, 0 disabled/);
    const rust = row(t, 'rust'); assert.equal(await rust.locator('[data-lsp-state]').innerText(), 'Installed'); assert.equal(await rust.locator('[data-lsp-path]').innerText(), '/home/op/.cargo/bin/rust-analyzer'); assert.equal(await rust.locator('a').count(), 0, 'the path is a link');
    const py = row(t, 'python'); assert.equal(await py.locator('[data-lsp-state]').innerText(), 'Unavailable'); assert.equal(await py.locator('[data-lsp-state]').getAttribute('data-tone'), 'unknown', 'a missing server is shown as an error');
    assert.equal(await py.locator('[data-lsp-hint]').innerText(), 'npm install -g pyright'); assert.equal(await py.locator('[data-lsp-hint]').evaluate(e => e.tagName), 'CODE'); assert.equal(await py.locator('.note.bad').count(), 0);
    const prereq = row(t, 'shell').locator('[data-lsp-prereq]'); assert.match(await prereq.innerText(), /Needs ShellCheck on PATH/); assert.ok(await prereq.evaluate(e => e.classList.contains('warn') && !e.classList.contains('bad')), 'the prerequisite is not warning-toned');
    assert.equal(await row(t, 'lua').locator('[data-lsp-prereq]').count(), 0); assert.match(await row(t, 'cpp').locator('[data-lsp-prereq]').innerText(), /compile_commands\.json/);
    assert.ok(await row(t, 'cpp').locator('[data-lsp-prereq]').evaluate(e => !e.classList.contains('warn') && !e.classList.contains('note')), 'an installed server shows its prerequisite as neutral text (CD-18)');
    assert.match(await t.page.locator('[data-lsp-what]').innerText(), /diagnostics[\s\S]*honest status[\s\S]*unavailable for that language[\s\S]*cargo check/); assert.match(await t.page.locator('[data-lsp-host]').innerText(), /controller account[\s\S]*PATH[\s\S]*does not install or start/);
    assert.equal(await t.page.locator('table.lsp-table td:not([data-label])').count(), 0, 'a cell has no data-label'); await t.shot(`lsp-panel-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'lsp: Disable and Enable send PUT {command, enabled} for the row\'s language, keep a saved command, and the state chip follows the controller', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeLsp(t, {overrides: [{language: 'c', command: '/opt/llvm/bin/clangd', enabled: true}]}); await panel(t); const c = row(t, 'c'); await c.waitFor();
    assert.equal(await c.locator('[data-lsp-command]').innerText(), '/opt/llvm/bin/clangd'); assert.match(await c.innerText(), /override; default clangd/);
    await c.locator('[data-lsp-toggle]').click(); await t.page.waitForFunction(() => document.querySelector('[data-lsp-row="c"]')?.dataset.state === 'disabled');
    assert.deepEqual(st.puts.at(-1), {lang: 'c', body: {command: '/opt/llvm/bin/clangd', enabled: false}}); assert.equal(await c.locator('[data-lsp-state]').innerText(), 'Disabled'); assert.match(await c.locator('[data-lsp-disabled-note]').innerText(), /no LSP diagnostics for c/);
    assert.equal(await c.locator('[data-lsp-toggle]').innerText(), 'Enable'); await t.shot(`lsp-disabled-${t.vpName}.png`);
    await c.locator('[data-lsp-toggle]').click(); await t.page.waitForFunction(() => document.querySelector('[data-lsp-row="c"]')?.dataset.state === 'installed'); assert.deepEqual(st.puts.at(-1).body, {command: '/opt/llvm/bin/clangd', enabled: true});
    const go = row(t, 'go'); await go.locator('[data-lsp-toggle]').click(); await t.page.waitForFunction(() => document.querySelector('[data-lsp-row="go"]')?.dataset.state === 'disabled'); assert.deepEqual(st.puts.at(-1), {lang: 'go', body: {command: null, enabled: false}}); await noOverflow(t);
  }},
  {name: 'lsp: the command override saves, checks the input before any request, and an emptied field clears it with null (not an empty string)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeLsp(t); await panel(t); const c = row(t, 'cpp'), inp = c.locator('[data-lsp-input]'), save = c.locator('[data-lsp-save]'); await c.waitFor();
    assert.ok(await save.isDisabled(), 'save is on with nothing changed'); await inp.fill('clangd --background-index'); assert.match(await c.locator('[data-problem]').innerText(), /without arguments/); assert.ok(await save.isDisabled());
    await inp.fill('clangd;rm'); assert.match(await c.locator('[data-problem]').innerText(), /shell/); assert.equal(st.puts.length, 0);
    await inp.fill('/opt/llvm/bin/clangd'); await save.click(); await c.locator('[data-lsp-saved]').waitFor(); assert.deepEqual(st.puts.at(-1), {lang: 'cpp', body: {command: '/opt/llvm/bin/clangd', enabled: true}});
    assert.equal(await c.locator('[data-lsp-command]').innerText(), '/opt/llvm/bin/clangd'); assert.equal(await c.locator('[data-lsp-path]').innerText(), '/opt/llvm/bin/clangd'); await t.shot(`lsp-override-${t.vpName}.png`);
    await inp.fill(''); assert.equal(await save.innerText(), 'Clear'); await save.click(); await t.page.waitForFunction(() => /override cleared/.test(document.querySelector('[data-lsp-row="cpp"] [data-lsp-saved]')?.textContent ?? ''));
    assert.deepEqual(st.puts.at(-1).body, {command: null, enabled: true}); assert.equal(await c.locator('[data-lsp-command]').innerText(), 'clangd'); assert.equal(await c.locator('[data-lsp-path]').innerText(), '/usr/bin/clangd');
  }},
  {name: 'lsp: a refused PUT shows the controller error in its row and changes nothing; HTTP 404 from an older controller is a status note, a failed read an alert', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeLsp(t, {failPut: "unknown language 'rust'"}); await panel(t); const r = row(t, 'rust'); await r.locator('[data-lsp-toggle]').click(); await r.locator('[data-lsp-row-error]').waitFor();
    assert.match(await r.locator('[data-lsp-row-error]').innerText(), /unknown language 'rust'/); assert.equal(await r.getAttribute('data-state'), 'installed'); assert.equal(st.puts.length, 1);
    await fake(t.page).unroute(['GET /api/lsp', 'PUT /api/lsp/{language}']); fakeLsp(t, {status: 404}); await t.page.getByRole('button', {name: 'Check installed servers'}).click(); await t.page.locator('[data-lsp-error]').waitFor();
    assert.equal(await t.page.locator('[data-lsp-error]').getAttribute('role'), 'status'); assert.match(await t.page.locator('[data-lsp-error]').innerText(), /no language server endpoint \(HTTP 404\)/);
    await fake(t.page).unroute(['GET /api/lsp', 'PUT /api/lsp/{language}']); fakeLsp(t, {status: 500}); await t.page.getByRole('button', {name: 'Check installed servers'}).click(); await t.page.waitForFunction(() => document.querySelector('[data-lsp-error]')?.getAttribute('role') === 'alert');
    assert.equal(await t.page.locator('[data-lsp-summary]').innerText(), '', 'failed check still shows a successful summary');
  }},
  {name: 'lsp: the panel is operable by keyboard alone: Tab reaches a row toggle and the command field, Enter saves', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = fakeLsp(t); await panel(t); await row(t, 'go').locator('[data-lsp-toggle]').focus(); await t.page.keyboard.press('Enter'); await t.page.waitForFunction(() => document.querySelector('[data-lsp-row="go"]')?.dataset.state === 'disabled');
    await row(t, 'go').locator('[data-lsp-input]').focus(); await t.page.keyboard.type('/usr/local/bin/gopls'); await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(300);
    assert.deepEqual(st.puts.at(-1), {lang: 'go', body: {command: '/usr/local/bin/gopls', enabled: false}});
  }},
  {name: 'live read-only: the Language servers panel shows what the real controller reports (the registry with each server\'s state, or the 404 note) and writes nothing', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const real = await call('/lsp'); await panel(t);
    await Promise.all([
      t.page.waitForResponse(r => new URL(r.url()).pathname === '/api/lsp' && r.request().method() === 'GET'),
      t.page.getByRole('button', {name: 'Check installed servers'}).click()
    ]);
    if (real.status !== 200) { await t.page.locator('[data-lsp-error]').waitFor(); assert.match(await t.page.locator('[data-lsp-error]').innerText(), new RegExp(`\\(${real.status}\\)`)); }
    else {
      await t.page.locator('[data-lsp-row]').first().waitFor(); assert.deepEqual(await t.page.locator('[data-lsp-row]').evaluateAll(es => es.map(e => e.dataset.lspRow)), real.body.servers.map(s => s.language));
      for (const s of real.body.servers) { const o = real.body.overrides.find(x => x.language === s.language); const want = o && !o.enabled ? 'Disabled' : s.installed ? 'Installed' : ['permission_denied', 'not_executable'].includes(s.lookup_issue) ? 'Not accessible' : 'Unavailable'; assert.equal(await row(t, s.language).locator('[data-lsp-state]').innerText(), want, s.language);
        if (want === 'Installed') assert.equal(await row(t, s.language).locator('[data-lsp-path]').innerText(), s.resolved_path); if (want === 'Unavailable' && s.install_hint) assert.equal(await row(t, s.language).locator('[data-lsp-hint]').innerText(), s.install_hint); }
    }
    await t.shot(`lsp-live-${t.vpName}.png`); await noOverflow(t);
  }}
]);
