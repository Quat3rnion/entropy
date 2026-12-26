const cardMoves = require('../../../../target/entropy-contracts/controller-card-moves.json');
// File explorer, path picker, kanban sections with drag and keyboard moves, and the dependency graph.
// Tests named WRITE create data through the API or the UI of a SCRATCH controller (ALLOW_WRITES=1). The rest only read,
// and mock refusals or delays in the browser with page.route, so no write reaches the controller.
const {suite, assert, Skip, BASE, getJson, coveredShare, blockWrites} = require('../lib.cjs');
const esc = s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'explorer');
const {explanation} = require('./_shared.cjs');

const api = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let json; try { json = JSON.parse(text); } catch { json = text; }
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return json;
};
const json = (route, body, status = 200) => route.fulfill({status, contentType: 'application/json', body: JSON.stringify(body)});
const tree = t => t.page.getByRole('tree', {name: 'Project files'});
const item = (t, path) => t.page.locator(`[data-path="${path}"]`);
const treeNames = async t => (await tree(t).locator('[role=treeitem]').evaluateAll(es => es.map(e => e.dataset.path)));
const col = (t, status) => t.page.locator(`.k-col[data-status="${status}"]`).first();
const card = (t, id) => t.page.locator(`[data-card="${id}"]`);
const reveal = (t, status) => col(t, status).scrollIntoViewIfNeeded();
async function checkLane(lane, expected) {
  await lane.scrollIntoViewIfNeeded();
  assert.equal(Number(await lane.locator('.count').innerText()), expected.length);
  if (!expected.length) return;
  const list = lane.locator('.k-cards');
  await list.locator('[data-card]').first().waitFor();
  const ids = await list.evaluate(async el => {
    const seen = new Set();
    const frame = () => new Promise(requestAnimationFrame);
    el.scrollTop = 0;
    for (;;) {
      await frame(); await frame();
      for (const node of el.querySelectorAll('[data-card]')) seen.add(node.dataset.card);
      const before = el.scrollTop;
      el.scrollTop += el.clientHeight;
      if (el.scrollTop === before) break;
    }
    return [...seen];
  });
  assert.deepEqual(ids.sort(), expected.map(c => c.id).sort());
}
const projectRoot = async t => getJson(`${BASE}api/fs/project?project=${encodeURIComponent(t.data.projectId)}&path=`);
const need = (entries, name) => { const e = entries.find(x => x.name === name); if (!e) throw new Skip(`fixture entry missing: ${name}`); return e; };
async function openFiles(t) { await t.open({view: 'files'}); await tree(t).waitFor(); await t.page.waitForTimeout(150); }
const uniq = p => `${p} ${Date.now().toString(36)}${Math.random().toString(36).slice(2, 5)}`;
const readyCard = t => { const c = t.data.cards.find(c => c.status === 'ready'); if (!c) throw new Skip('no ready card'); return c; };
const moveReq = t => { const reqs = []; t.page.on('request', r => { if (r.method() === 'POST' && /\/api\/cards\/[^/]+\/move$/.test(r.url())) reqs.push({u: r.url(), b: JSON.parse(r.postData() || '{}')}); }); return reqs; };
// Real mouse drag. Playwright's own dragTo scrolls the board while the button is down, which changes the element under the pointer,
// so the board is scrolled first and the pointer then moves in steps over elements that are already visible.
async function dragTo(t, id, status) {
  await t.page.evaluate(([cid, st]) => { const k = document.querySelector('.kanban'), a = document.querySelector(`[data-card="${cid}"]`).closest('.k-col'), b = document.querySelector(`.k-col[data-status="${st}"]`); const lo = Math.min(a.offsetLeft, b.offsetLeft), hi = Math.max(a.offsetLeft, b.offsetLeft) + b.offsetWidth; k.scrollLeft = Math.max(0, lo - 12); if (hi - lo > k.clientWidth) k.scrollLeft = a.offsetLeft - 12; }, [id, status]);
  await t.page.waitForTimeout(80); const s = await card(t, id).boundingBox(), d = await col(t, status).locator('.k-cards').boundingBox();
  assert.ok(s && d && d.x + 20 < t.vp.width && s.x >= 0, 'source and target are not both on screen');
  await t.page.mouse.move(s.x + s.width / 2, s.y + s.height / 2); await t.page.mouse.down(); await t.page.mouse.move(s.x + s.width / 2 + 12, s.y + s.height / 2 + 6, {steps: 3}); await t.page.mouse.move(d.x + d.width / 2, d.y + 20, {steps: 12}); await t.page.mouse.up();
}
const mockMove = (t, handler) => fake(t.page).route(['POST /api/cards/{card}/move'], handler);

module.exports = suite('explorer', [
  {name: '5.15 Files restores a verified selection only in its checkout', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const filename = 'settings-' + 'long-name-'.repeat(8) + '.conf';
    const f = (path, kind = 'file') => ({name: path.split('/').pop(), path, kind, size: 12});
    let directory = '/fixture/checkout', readsAfterMove = 0;
    const file = 'src/' + filename;
    await fake(t.page).route(['GET /api/projects'], r => json(r, t.data.projects.map(p => ({...p, directory}))));
    await fake(t.page).route(['GET /api/fs/project'], r => json(r, new URL(r.request().url()).searchParams.get('path') ? [f(file)] : [f('docs', 'directory'), f('src', 'directory')]));
    await fake(t.page).route(['GET /api/fs/read'], r => {
      if (directory === '/fixture/moved') readsAfterMove++;
      return json(r, {path: file, text: 'password=hunter2hunter2\nREGION=eu', truncated: false});
    });
    await openFiles(t);
    await t.shot(`515-tree-${t.vpName}.png`);
    await item(t, 'docs').press('s');
    assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), 'src');
    await item(t, 'src').press('Enter'); await item(t, file).waitFor();
    if (t.vpName === 'mobile') {
      const cdp = await t.ctx.newCDPSession(t.page);
      await cdp.send('Emulation.setTouchEmulationEnabled', {enabled: true});
      await item(t, file).scrollIntoViewIfNeeded();
      const b = await item(t, file).boundingBox(); assert.ok(b.height >= 44);
      await cdp.send('Input.dispatchTouchEvent', {type: 'touchStart', touchPoints: [{x: b.x + 30, y: b.y + b.height / 2}]});
      await cdp.send('Input.dispatchTouchEvent', {type: 'touchEnd', touchPoints: []});
    } else await item(t, file).press('Enter');
    const preview = t.page.getByLabel('Contents of ' + file);
    await preview.waitFor(); assert.doesNotMatch(await preview.innerText(), /hunter2hunter2/);
    assert.match(await preview.innerText(), /REGION=eu/); assert.equal(await preview.evaluate(e => e.isContentEditable), false);
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    await t.page.getByRole('button', {name: 'Copy file path'}).click();
    assert.equal(await t.page.evaluate(() => navigator.clipboard.readText()), file);
    await t.shot(`515-preview-${t.vpName}.png`);
    await t.go('board'); await t.go('files'); await preview.waitFor();
    assert.equal(await item(t, file).getAttribute('aria-selected'), 'true');
    await t.go('board'); directory = '/fixture/moved'; await t.go('files');
    await t.page.getByRole('region', {name: 'Files', exact: true}).getByText(directory, {exact: true}).waitFor({timeout: 12000});
    assert.equal(await tree(t).locator('[aria-selected=true]').count(), 0);
    assert.equal(await preview.count(), 0);
    assert.equal(readsAfterMove, 0, 'navigation restored a path before checking the current checkout');
  }},
  {name: '5.15 picker announces the directory and selects a typed match only on activation', viewports: ['desktop', 'mobile'], fn: async t => {
    const root = '/fixture/root';
    await fake(t.page).json('GET /api/fs/project-roots', [{path: root, can_create: true, can_import: false, problem: ''}]);
    await fake(t.page).route(['GET /api/fs/browse'], r => json(r, new URL(r.request().url()).searchParams.get('path') === root
      ? ['source', 'specs'].map(name => ({name, path: `${root}/${name}`, kind: 'directory', size: 0})) : []));
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click();
    await t.createForm().getByRole('button', {name: 'Browse...'}).click();
    const dlg = t.page.getByRole('dialog'); await dlg.getByRole('button', {name: root}).press('Enter');
    const source = dlg.getByRole('button', {name: 'source'}); await source.waitFor();
    if (t.vpName === 'mobile') assert.ok((await source.boundingBox()).height >= 44);
    await t.shot(`515-picker-${t.vpName}.png`);
    await source.focus(); await t.page.keyboard.type('sp');
    assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'specs');
    await t.page.keyboard.press('Enter');
    await dlg.getByRole('status').filter({hasText: `Directory: ${root}/specs`}).waitFor();
    await dlg.getByRole('button', {name: 'Choose this directory'}).press('Enter');
    await dlg.waitFor({state: 'detached'});
    assert.equal(await t.createForm().locator('output.pf-out').innerText(), `${root}/specs`);
  }},
  // ================= Files view =================
  {name: 'Files state: relocation clears cached files and rejects a late directory listing', viewports: ['desktop', 'mobile'], needs: ['directory'], fn: async t => {
    let moved = false;
    const gate = Promise.withResolvers();
    const file = path => ({name: path, path, kind: 'file', size: 12});
    await fake(t.page).route(['GET /api/projects'], r => json(r, t.data.projects.map(p => moved && p.id === t.data.projectId ? {...p, directory: '/new-checkout'} : p)));
    await fake(t.page).route(['GET /api/fs/project'], async r => {
      if (new URL(r.request().url()).searchParams.get('path')) {
        const late = !moved;
        if (late) await gate.promise;
        return json(r, [file(late ? 'src/stale' : 'src/current')]);
      }
      return json(r, [{...file('src'), kind: 'directory'}, file(moved ? 'new.txt' : 'old.txt')]);
    });
    await fake(t.page).route(['GET /api/fs/read'], r => json(r, {path: 'old.txt', text: 'old contents', truncated: false}));
    await openFiles(t);
    const delayed = t.page.waitForRequest(/fs\/project\?.*path=src/);
    await item(t, 'src').click(); await delayed;
    await item(t, 'old.txt').click(); await t.page.locator('pre.file').waitFor();
    moved = true;
    await t.page.locator('main').getByText('/new-checkout', {exact: true}).waitFor({timeout: 12000});
    await t.shot(`files-location-${t.vpName}.png`);
    let lateResponse;
    try {
      assert.equal(await t.page.locator('pre.file').count(), 0);
      await item(t, 'new.txt').waitFor();
      assert.deepEqual(await treeNames(t), ['src', 'new.txt']);
      await item(t, 'src').click(); await item(t, 'src/current').waitFor();
      lateResponse = t.page.waitForResponse(/fs\/project\?.*path=src/);
    } finally { gate.resolve(); }
    await (await lateResponse).finished();
    await t.page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.deepEqual(await treeNames(t), ['src', 'src/current', 'new.txt']);
  }},
  {name: 'Files state: refresh removes the focused row and retains one keyboard tab stop', viewports: ['desktop', 'mobile'], needs: ['directory'], fn: async t => {
    let names = ['first', 'second'];
    await fake(t.page).route(['GET /api/fs/project'], r => json(r, names.map(path => ({name: path, path, kind: 'file', size: 12}))));
    await openFiles(t); await item(t, 'first').press('End');
    assert.ok(await item(t, 'second').evaluate(e => e === document.activeElement));
    names = ['first'];
    await t.page.getByRole('region', {name: 'Files'}).getByRole('button', {name: 'Refresh'}).click();
    await item(t, 'second').waitFor({state: 'detached'}); await item(t, 'first').waitFor();
    await t.page.getByRole('navigation', {name: 'Path'}).getByRole('button').focus();
    await t.page.keyboard.press('Tab');
    await t.shot(`files-tab-${t.vpName}.png`);
    assert.equal(await tree(t).locator('[tabindex="0"]').count(), 1);
    assert.ok(await item(t, 'first').evaluate(e => e === document.activeElement));
  }},
  {name: 'Files view: the tree lists the project directory from the API, directories first, with no typed path field', viewports: ['desktop', 'mobile'], needs: ['fs', 'directory'], fn: async t => {
    await openFiles(t); const entries = await projectRoot(t); assert.deepEqual(await treeNames(t), entries.map(e => e.path));
    const kinds = await tree(t).locator('[role=treeitem]').evaluateAll(es => es.map(e => e.dataset.kind)); const firstFile = kinds.indexOf('file'); assert.ok(firstFile < 0 || !kinds.slice(firstFile).includes('directory'), 'a directory comes after a file: ' + kinds);
    assert.equal(await t.page.locator('main input:not([type=checkbox]):not([role=combobox]), main textarea').count(), 0, 'a typed field exists in Files');
    assert.ok((await t.page.locator('main').innerText()).includes(t.data.directory)); await t.shot(`ex-files-${t.vpName}.png`);
  }},
  {name: 'Files view: expand with the mouse, then with the keyboard (Right, Down, Left, Home, End, Enter)', needs: ['fs', 'directory'], fn: async t => {
    await openFiles(t); const entries = await projectRoot(t), src = need(entries, 'src'); const di = item(t, src.path);
    await di.click(); await t.page.locator('[data-path="src/main.rs"]').waitFor(); assert.equal(await di.getAttribute('aria-expanded'), 'true'); assert.equal(await item(t, 'src/main.rs').getAttribute('aria-level'), '2');
    await di.click(); assert.equal(await di.getAttribute('aria-expanded'), 'false'); assert.equal(await item(t, 'src/main.rs').count(), 0);
    await di.focus(); await t.page.keyboard.press('ArrowRight'); await item(t, 'src/main.rs').waitFor(); await t.page.keyboard.press('ArrowRight'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), 'src/lib', 'Right on an open folder moves to its first child');
    await t.page.keyboard.press('ArrowLeft'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), 'src', 'Left on a child moves to its parent');
    await t.page.keyboard.press('ArrowLeft'); assert.equal(await di.getAttribute('aria-expanded'), 'false');
    await t.page.keyboard.press('End'); const last = (await treeNames(t)).at(-1); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), last); await t.page.keyboard.press('Home'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), (await treeNames(t))[0]);
    const roving = await tree(t).locator('[role=treeitem][tabindex="0"]').count(); assert.equal(roving, 1, 'exactly one tab stop in the tree');
  }},
  {name: 'Files view: a file preview shows the text from /api/fs/read with line numbers and a complete mark', needs: ['fs', 'directory'], fn: async t => {
    const e = need(await projectRoot(t), 'README.md'); await openFiles(t); await item(t, e.path).click();
    const pre = t.page.getByLabel('Contents of README.md'); await pre.waitFor(); const want = (await getJson(`${BASE}api/fs/read?project=${encodeURIComponent(t.data.projectId)}&path=README.md`)).text;
    assert.equal((await pre.innerText()).replace(/\s+/g, ' ').replace(/\d+ ?/g, '').trim().slice(0, 12), want.replace(/\s+/g, ' ').trim().slice(0, 12)); assert.ok(await pre.locator('.ln').count() >= 2);
    assert.match(await t.page.getByLabel('Preview status').innerText(), /complete/); assert.equal(await t.page.getByLabel('Preview status').getByText(/Truncated/).count(), 0); await t.shot('ex-preview.png');
  }},
  {name: 'Files view: a large file shows the truncation indicator from the controller', needs: ['fs', 'directory'], fn: async t => {
    const e = need(await projectRoot(t), 'big.log'); const r = await getJson(`${BASE}api/fs/read?project=${encodeURIComponent(t.data.projectId)}&path=big.log`); assert.equal(r.truncated, true);
    await openFiles(t); await item(t, e.path).click(); await t.page.getByLabel('Contents of big.log').waitFor(); const s = await t.page.getByLabel('Preview status').innerText(); assert.match(s, /Truncated: the controller sent only the start of this file/); assert.match(s, /KiB/); await t.shot('ex-truncated.png');
  }},
  {name: 'Files view: secrets are redacted in the preview and the page says how many values were masked', needs: ['fs', 'directory'], fn: async t => {
    const e = need(await projectRoot(t), 'settings.conf'); await openFiles(t); await item(t, e.path).click(); const pre = t.page.getByLabel('Contents of settings.conf'); await pre.waitFor(); const text = await pre.innerText();
    assert.doesNotMatch(text, /hunter2hunter2/); assert.doesNotMatch(text, /sk-test-abcdef/); assert.match(text, /REGION=eu/); assert.match(await t.page.getByLabel('Preview status').innerText(), /\d+ values? redacted/); await explanation(t.page, 'About redaction in files', /Redaction cannot be switched off here/); await t.shot('ex-redacted.png');
  }},
  {name: 'Files view: empty file, binary file and empty directory each say what they are', needs: ['fs', 'directory'], fn: async t => {
    const root = await projectRoot(t); const empty = need(root, 'empty.txt'), bin = need(root, 'data.bin'), dir = need(root, 'empty'); await openFiles(t);
    await item(t, empty.path).click(); await t.page.getByText('The file is empty.').waitFor(); await item(t, bin.path).click(); await t.page.getByLabel('Preview status').getByText(/Looks binary/).waitFor();
    await item(t, dir.path).click(); await t.page.getByText('Empty directory').waitFor(); assert.match(await t.page.locator('main').innerText(), /0 entries/);
  }},
  {name: 'Files view: breadcrumbs navigate and a directory lists its entries as links', needs: ['fs', 'directory'], fn: async t => {
    const root = await projectRoot(t); need(root, 'src'); await openFiles(t); await item(t, 'src').click(); await item(t, 'src/lib').click(); await item(t, 'src/lib/util.rs').waitFor(); await item(t, 'src/lib/util.rs').click(); await t.page.getByLabel('Contents of src/lib/util.rs').waitFor();
    const crumbs = t.page.getByRole('navigation', {name: 'Path'}); assert.deepEqual((await crumbs.getByRole('button').allInnerTexts()).slice(1), ['src', 'lib', 'util.rs']);
    await crumbs.getByRole('button', {name: 'lib'}).click(); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.path), 'src/lib'); assert.match(await t.page.locator('#pv-h').innerText(), /Directory/);
    await t.page.getByRole('button', {name: 'util.rs'}).first().click(); await t.page.getByLabel('Contents of src/lib/util.rs').waitFor();
  }},
  {name: 'Files view: a name with a space opens when the controller decodes the path; otherwise the controller error and the special-name hint show, not a blank preview', needs: ['fs', 'directory'], allowResourceErrors: true, fn: async t => {
    const e = need(await projectRoot(t), 'my file.txt'); await openFiles(t); assert.equal(await item(t, e.path).locator('.badge', {hasText: 'special name'}).count(), 0, 'no badge before an error');
    await item(t, e.path).click(); await t.page.locator('main [aria-label="Contents of my file.txt"], main .note.bad[role=alert]').first().waitFor();
    const alert = t.page.locator('main .note.bad[role=alert]');
    if (await alert.count()) { assert.match(await alert.innerText(), /Could not read my file\.txt/); assert.equal(await t.page.locator('main [data-special-name]').count(), 1); }
    else assert.match(await t.page.getByLabel('Contents of my file.txt').innerText(), /name with a space/);
    await item(t, need(await projectRoot(t), 'my dir').path).click(); await t.page.waitForTimeout(400);
    if (await t.page.locator('main .note.bad[role=alert]', {hasText: 'Could not list my dir'}).count()) assert.equal(await t.page.locator('main [data-special-name]').count(), 1, 'the directory error has the special-name hint (CD-12)');
  }},
  {name: 'Files view: the loading state shows while the listing is pending (delayed response)', needs: ['directory'], allowResourceErrors: true, fn: async t => {
    let release, armed = false; const gate = new Promise(r => { release = r; }); await fake(t.page).route(['GET /api/fs/project'], async r => { if (armed) await gate; return r.continue(); }, {url: /\/api\/fs\/project\?/});
    await t.open(); armed = true; await t.page.locator('#view-files').click(); await t.page.getByText('Loading files...').waitFor(); // a direct click: t.go waits for the network to settle, which the gate holds release(); await tree(t).waitFor();
  }},
  {name: 'Files view: a failed root listing and a failed sub-directory listing show the controller error (mocked)', needs: ['fs', 'directory'], allowResourceErrors: true, fn: async t => {
    const root = await projectRoot(t), d = root.find(x => x.kind === 'directory'); if (!d) throw new Skip('no directory in the project');
    await fake(t.page).route(['GET /api/fs/project'], r => json(r, {error: 'filesystem error: permission denied'}, 400), {url: /\/api\/fs\/project\?.*path=.+/}); await openFiles(t); await item(t, d.path).click();
    await t.page.locator('.t-ph .bad-t').waitFor(); assert.match(await t.page.locator('.t-ph').innerText(), /Could not list: .*filesystem error: permission denied/); assert.equal(await item(t, d.path).getAttribute('aria-expanded'), 'true');
    await fake(t.page).unroute(['GET /api/fs/project']); await fake(t.page).route(['GET /api/fs/project'], r => json(r, {error: 'project has no enrolled directory'}, 400), {url: /\/api\/fs\/project\?/}); await t.page.getByRole('button', {name: 'Refresh'}).click();
    await t.page.locator('main .note.bad[role=alert]').first().waitFor(); assert.match(await t.page.locator('main .note.bad').first().innerText(), /project has no enrolled directory/); await t.shot('ex-files-error.png');
  }},
  {name: 'Files view: a failed preview shows the controller error and keeps the tree (mocked)', needs: ['fs', 'directory'], allowResourceErrors: true, fn: async t => {
    const f = (await projectRoot(t)).find(x => x.kind === 'file'); if (!f) throw new Skip('no file'); await fake(t.page).route(['GET /api/fs/read'], r => json(r, {error: 'path not found: x'}, 400), {url: /\/api\/fs\/read\?/}); await openFiles(t); await item(t, f.path).click();
    await t.page.locator('main .note.bad[role=alert]').waitFor(); assert.match(await t.page.locator('main .note.bad').innerText(), /Could not read .*path not found: x/); assert.ok(await item(t, f.path).count() === 1);
  }},
  {name: 'Files view: a project without a directory says so and links to Project location (mocked)', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/projects'], r => r.request().method() === 'GET' ? json(r, t.data.projects.map(p => ({...p, directory: null, git_url: null, default_branch: null}))) : r.continue());
    await t.open({view: 'files'}); await t.page.getByRole('heading', {name: 'No project directory'}).waitFor(); assert.equal(await t.page.getByRole('tree').count(), 0);
    await t.page.getByRole('button', {name: 'Open Project location'}).click(); await t.page.getByRole('heading', {name: 'Project location'}).first().waitFor();
  }},
  {name: 'Files view at 360px: no horizontal overflow with a deep tree and a long preview', viewports: ['mobile'], needs: ['fs', 'directory'], fn: async t => {
    await openFiles(t); await item(t, 'src').click().catch(() => {}); await item(t, 'src/lib').click().catch(() => {}); const e = (await projectRoot(t)).find(x => x.name === 'big.log'); if (e) await item(t, e.path).click(); await t.page.waitForTimeout(400);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= 360); const cov = await t.page.evaluate(coveredShare, '.foot'); assert.ok(cov.ok >= cov.total - 1);
  }},
  // ================= Path picker =================
  {name: 'path picker: roots, folders, breadcrumbs, Up and Choose; the chosen path is shown and nothing is typed', viewports: ['desktop', 'mobile'], needs: ['fs'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click(); const out = t.createForm().locator('output.pf-out');
    await t.createForm().getByRole('button', {name: 'Browse...'}).click(); const dlg = t.page.getByRole('dialog'); await dlg.waitFor(); assert.equal(await t.page.evaluate(() => document.activeElement.closest('[role=dialog]') !== null), true, 'focus did not move into the dialog');
    assert.equal(await dlg.locator('input, textarea').count(), 0, 'a typed field exists in the picker'); await dlg.getByRole('list', {name: 'Allowed roots'}).getByRole('button').first().waitFor(); const roots = await dlg.getByRole('list', {name: 'Allowed roots'}).getByRole('button').allInnerTexts(); assert.deepEqual(roots.map(x => x.trim()), t.data.fsRoots);
    assert.ok(await dlg.getByRole('button', {name: 'Choose this directory'}).isDisabled(), 'Choose is enabled at the roots level'); await t.shot(`ex-picker-roots-${t.vpName}.png`);
    await dlg.getByRole('list', {name: 'Allowed roots'}).getByRole('button').first().click(); const sub = dlg.getByRole('list', {name: /^Directories in/}); await sub.waitFor();
    const listed = await getJson(`${BASE}api/fs/browse?path=${t.data.fsRoots[0]}`); assert.deepEqual((await sub.getByRole('button').allInnerTexts()).map(x => x.replace(/\s*special name\s*/, '').trim()), listed.filter(e => e.kind === 'directory').map(e => e.name));
    const first = listed.find(e => e.kind === 'directory'); await sub.getByRole('button', {name: first.name, exact: true}).click(); await dlg.getByRole('navigation', {name: 'Location'}).waitFor(); const crumbs = await dlg.getByRole('navigation', {name: 'Location'}).getByRole('button').allInnerTexts(); assert.deepEqual(crumbs.slice(0, 3).map(x => x.trim()), ['Roots', t.data.fsRoots[0].split('/').pop(), first.name]);
    await dlg.getByRole('button', {name: 'Up', exact: true}).click(); assert.equal((await dlg.getByRole('navigation', {name: 'Location'}).getByRole('button').allInnerTexts()).length, 2);
    await dlg.getByRole('list', {name: /^Directories in/}).getByRole('button', {name: first.name, exact: true}).click(); await dlg.getByRole('button', {name: 'Choose this directory'}).click(); await dlg.waitFor({state: 'detached'});
    assert.equal(await out.innerText(), first.path); assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'Browse...', 'focus did not return to Browse'); await t.createForm().getByRole('button', {name: 'Clear the chosen directory'}).click(); assert.equal(await out.innerText(), 'No directory chosen');
  }},
  {name: 'path picker: Escape closes only the dialog, the scrim closes it, Tab stays inside, and it sits above every layer', viewports: ['desktop', 'mobile'], needs: ['fs'], fn: async t => {
    await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click(); const dlg = t.page.getByRole('dialog');
    await t.createForm().getByRole('button', {name: 'Browse...'}).click(); await dlg.waitFor(); const cov = await t.page.evaluate(coveredShare, '[role=dialog]'); assert.equal(cov.ok, cov.total, 'dialog covered by ' + cov.bad.join(', '));
    for (let i = 0; i < 12; i++) { await t.page.keyboard.press('Tab'); assert.ok(await t.page.evaluate(() => !!document.activeElement.closest('[role=dialog]')), 'focus left the dialog on Tab ' + i); }
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= t.vp.width); await t.page.keyboard.press('Escape'); await dlg.waitFor({state: 'detached'});
    assert.ok(await t.createForm().isVisible(), 'Escape closed the Projects page form too'); await t.createForm().getByRole('button', {name: 'Browse...'}).click(); await dlg.waitFor(); await t.page.mouse.click(4, 4); await dlg.waitFor({state: 'detached'});
  }},
  {name: 'path picker: errors and empty roots are visible and offer no manual field (mocked)', viewports: ['desktop'], allowResourceErrors: true, needs: ['project'], fn: async t => {
    await fake(t.page).route(['GET /api/fs/project-roots'], r => json(r, [])); await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click(); await t.createForm().getByRole('button', {name: 'Browse...'}).click();
    const dlg = t.page.getByRole('dialog'); await dlg.getByText('The controller allows no browse roots.').waitFor(); assert.match(await dlg.innerText(), /ENTROPY_FS_ROOTS/); assert.equal(await dlg.locator('input, textarea').count(), 0); await t.page.keyboard.press('Escape');
    await fake(t.page).unroute(['GET /api/fs/project-roots']); await fake(t.page).route(['GET /api/fs/project-roots'], r => json(r, [{path: '/srv/root', can_create: true, can_import: false, problem: ''}])); await fake(t.page).route(['GET /api/fs/browse'], r => json(r, {error: 'path escapes the allowed root: /srv/root'}, 400), {url: /\/api\/fs\/browse/});
    await t.createForm().getByRole('button', {name: 'Browse...'}).click(); await dlg.getByRole('button', {name: '/srv/root'}).click(); await dlg.getByRole('alert').waitFor(); assert.match(await dlg.getByRole('alert').innerText(), /path escapes the allowed root/); assert.ok(await dlg.getByRole('button', {name: 'Choose this directory'}).isDisabled());
    await t.shot('ex-picker-error.png'); await t.page.keyboard.press('Escape'); await fake(t.page).unroute(['GET /api/fs/project-roots']); await fake(t.page).route(['GET /api/fs/project-roots'], r => json(r, {error: 'down'}, 500)); await t.createForm().getByRole('button', {name: 'Browse...'}).click(); await dlg.getByRole('alert').waitFor(); assert.match(await dlg.getByRole('alert').innerText(), /roots could not be loaded/);
  }},
  {name: 'Control Center location uses the same picker and Enroll stays disabled until a directory is chosen', viewports: ['desktop'], needs: ['fs'], fn: async t => {
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click(); assert.ok(await t.page.locator('form.narrow .btn.primary').isDisabled());
    await t.page.locator('form.narrow').getByRole('button', {name: 'Browse...'}).click(); const dlg = t.page.getByRole('dialog'); await dlg.getByRole('list', {name: 'Allowed roots'}).waitFor(); await dlg.getByRole('list', {name: 'Allowed roots'}).getByRole('button').first().click();
    await dlg.getByRole('list', {name: /^Directories in/}).getByRole('button').first().click(); await dlg.getByRole('button', {name: 'Choose this directory'}).click(); assert.ok(!(await t.page.locator('form.narrow .btn.primary').isDisabled()));
  }},
  {name: 'WRITE enroll through the picker: cancel, enroll a checkout, then confirm a plain folder for another project', writes: true, allowResourceErrors: true, needs: ['fs'], fn: async t => {
    const second = t.data.fsRoots.map(r => r + '/second-checkout')[0], plain = t.data.fsRoots[0] + '/plain-folder'; await api('GET', '/fs/browse?path=' + second).catch(() => { throw new Skip('fixture second-checkout missing'); });
    const enrollmentPosts = [];
    t.page.on('request', request => {
      const path = new URL(request.url()).pathname;
      if (request.method() === 'POST' && /^\/api\/projects(?:\/[^/]+\/location)?$/.test(path)) enrollmentPosts.push(path);
    });
    const name = uniq('Picker project'); await t.open(); await t.openCreateForm(); await t.createForm().getByRole('button', {name: 'Import'}).click(); await t.createForm().getByRole('button', {name: 'New project'}).click(); await t.createForm().getByRole('textbox', {name: 'Project name'}).fill(name);
    const choose = async (path, form = t.createForm()) => { await form.getByRole('button', {name: 'Browse...'}).click(); const dlg = t.page.getByRole('dialog'); await dlg.getByRole('button', {name: 'Roots', exact: true}).click(); await dlg.getByRole('list', {name: 'Allowed roots'}).getByRole('button').first().click(); await dlg.getByRole('list', {name: /^Directories in/}).getByRole('button', {name: path.split('/').pop(), exact: true}).click(); await dlg.getByRole('button', {name: 'Choose this directory'}).click(); };
    await choose(plain); await t.createForm().getByRole('button', {name: 'Import directory'}).click();
    await t.createForm().getByRole('button', {name: 'Cancel', exact: true}).click();
    assert.equal((await api('GET', '/projects')).filter(p => p.name === name).length, 0);
    assert.equal((await api('GET', '/fs/enrollment?path=' + encodeURIComponent(plain))).kind, 'plain');
    await choose(second); await t.createForm().getByRole('button', {name: 'Import directory'}).click();
    const checkout = t.createForm().getByRole('group', {name: 'Confirm checkout import'});
    await checkout.getByRole('checkbox', {name: 'Create AGENTS.md if missing'}).uncheck();
    assert.deepEqual(enrollmentPosts, [], 'enrollment sent a POST before confirmation');
    await checkout.getByRole('button', {name: 'Import directory'}).click();
    await t.page.locator('.note.ok', {hasText: name}).waitFor();
    const same = (await api('GET', '/projects')).filter(p => p.name === name); assert.equal(same.length, 1); assert.equal(same[0].directory, second); await t.shot('ex-enrolled-via-picker.png');
    assert.equal((await api('GET', '/fs/enrollment?path=' + encodeURIComponent(second))).agents_md, 'missing');
    const dest = await api('POST', '/projects', {name: uniq('Plain folder project')});
    await t.open({view: 'settings', project: dest.id});
    await t.page.locator('.cc-nav').getByRole('button', {name: 'Project location'}).click();
    const form = t.page.locator('form.narrow'); await choose(plain, form);
    await form.getByRole('button', {name: 'Import directory'}).click();
    const folder = form.getByRole('group', {name: 'Confirm folder import'});
    await folder.getByRole('button', {name: 'Import directory'}).click();
    await t.page.locator('.note.ok', {hasText: plain}).waitFor();
    const saved = (await api('GET', '/projects')).find(p => p.id === dest.id);
    assert.equal(saved.directory, plain); assert.equal(saved.default_branch, null); assert.equal(saved.git_url, null);
    assert.equal((await api('GET', '/fs/enrollment?path=' + encodeURIComponent(plain))).kind, 'plain');
    assert.equal((await api('GET', `/fs/read?project=${dest.id}&path=notes.txt`)).text, 'Keep these notes.\n');
  }},
  // ================= Kanban =================
  {name: 'kanban: default columns follow the statuses, cards sit in the column of their status, and the board says the columns are defaults', boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    if (t.data.sections.length) throw new Skip('project has saved sections'); await t.open(); const now = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/cards`).then(l => l.filter(c => c.status !== 'archived'));
    const heads = await t.page.locator('.k-col:not(.k-unmapped)').evaluateAll(es => es.map(e => e.dataset.status)); const order = ['triage', 'todo', 'draft', 'ready', 'running', 'plan_ready', 'paused', 'blocked', 'review', 'done', 'canceled']; assert.deepEqual(heads, order);
    for (const s of order) await checkLane(col(t, s), now.filter(c => c.status === s));
    await reveal(t, 'triage');
    assert.match(await t.page.locator('.k-hint').innerText(), /Default columns \(one per status, not saved\)/); assert.equal(await t.page.locator('.k-card[data-status="archived"]').count(), 0); await t.shot(`ex-kanban-default-${t.vpName}.png`);
  }},
  {name: 'kanban at 360px: columns scroll inside the board, the page does not, and a card is reachable by keyboard', boardMode: 'kanban', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= 360); const m = await t.page.evaluate(() => { const k = document.querySelector('.kanban'); return {sw: k.scrollWidth, cw: k.clientWidth}; }); assert.ok(m.sw > m.cw, 'columns should scroll inside the board');
    await t.page.locator('.k-card').first().focus(); assert.ok(await t.page.evaluate(() => document.activeElement.classList.contains('k-card'))); await t.shot('ex-kanban-mobile.png');
  }},
  {name: 'kanban: saved sections become the columns in position order; shared statuses and unmapped statuses are explained (mocked)', boardMode: 'kanban', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId; const secs = [{id: 'sec-b', project_id: P, name: 'Doing', position: 2, status: 'running'}, {id: 'sec-a', project_id: P, name: 'Backlog', position: 1, status: 'ready'}, {id: 'sec-c', project_id: P, name: 'Also ready', position: 3, status: 'ready'}];
    await fake(t.page).route(['GET /api/projects/{project}/sections'], r => r.request().method() === 'GET' ? json(r, secs) : r.continue()); await t.open(); await t.page.locator('.k-col').first().waitFor();
    assert.deepEqual(await t.page.locator('.k-col:not(.k-unmapped) .k-head .badge').evaluateAll(es => es.map(e => e.textContent.trim())), ['Backlog', 'Doing', 'Also ready']); assert.match(await t.page.locator('.k-col[data-section="sec-c"]').innerText(), /cards show in Backlog/);
    const now = (await getJson(`${BASE}api/projects/${encodeURIComponent(P)}/cards`)).filter(c => c.status !== 'archived'); const mapped = new Set(['ready', 'running']); const un = now.filter(c => !mapped.has(c.status));
    if (un.length) { await checkLane(t.page.locator('.k-unmapped'), un); assert.match(await t.page.locator('.k-unmapped').innerText(), /not a drop target/); }
    for (const s of mapped) await checkLane(col(t, s), now.filter(c => c.status === s));
    await checkLane(t.page.locator('.k-col[data-section="sec-c"]'), []);
    assert.match(await t.page.locator('.k-hint').innerText(), /Columns are the project's sections/); await t.shot('ex-kanban-sections.png');
  }},
  {name: 'kanban drag: dropping on another column moves the card optimistically and sends POST /move with the section status (mocked success)', boardMode: 'kanban', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = readyCard(t), reqs = moveReq(t); let release; const gate = new Promise(r => { release = r; });
    await mockMove(t, async r => { await gate; await json(r, {...c, ...cardMoves.paused}); }); await t.open(); await reveal(t, c.status); await card(t, c.id).waitFor();
    await dragTo(t, c.id, 'paused'); await t.page.waitForFunction(id => !!document.querySelector(`.k-col[data-status="paused"] [data-card="${id}"]`), c.id, {timeout: 3000}); assert.equal(await col(t, 'ready').locator(`[data-card="${c.id}"]`).count(), 0, 'card is still in the old column');
    assert.match(await card(t, c.id).getAttribute('aria-label'), /moving/); assert.deepEqual(reqs.map(r => r.b), [{status: 'paused'}]); assert.ok(reqs[0].u.includes(c.id)); await t.shot('ex-kanban-optimistic.png'); release(); await t.page.locator('.note.ok', {hasText: `Moved "${c.title}" to paused.`}).waitFor();
  }},
  {name: 'kanban drag: Running requests a real run and keeps the controller refusal and receipt (mocked 400)', boardMode: 'kanban', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = readyCard(t), reqs = moveReq(t), runs = [];
    await fake(t.page).route(['POST /api/cards/{card}/auto-run'], r => {
      runs.push([r.params.card, r.request().postDataJSON()]);
      return json(r, {error: 'No free checkout'}, 400);
    });
    await mockMove(t, r => json(r, {error: 'Unexpected move'}, 400));
    await t.open(); await reveal(t, c.status); await card(t, c.id).waitFor(); await dragTo(t, c.id, 'running');
    const bad = t.page.locator('.note.bad[role=alert]'); await bad.waitFor();
    assert.deepEqual(reqs, []); assert.deepEqual(runs, [[c.id, {max_attempts: 3}]]);
    const txt = await bad.innerText(); assert.match(txt, /No free checkout/); assert.ok(!/\/cards\/|\(400\)/.test(txt), 'BD-4: path or status in the message'); await bad.locator('summary').click(); assert.match(await bad.locator('code').innerText(), /\/auto-run answered HTTP 400/); assert.equal(await t.page.locator('.note.ok').count(), 0);
    await t.page.waitForFunction(id => !!document.querySelector(`.k-col[data-status="ready"] [data-card="${id}"]`), c.id, {timeout: 4000}); assert.equal(await col(t, 'running').locator(`[data-card="${c.id}"]`).count(), 0);
    await t.shot('ex-kanban-rollback.png'); await t.go('settings'); await t.page.locator('.cc-nav').getByRole('button', {name: /action log/}).click(); assert.match(await t.page.locator('#cc-panel').innerText(), /rejected[\s\S]*No free checkout/);
  }},
  {name: 'kanban: a pending run guards just its card while polling and other moves continue', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    const c = readyCard(t), other = t.data.cards.find(row => row.status === 'triage'), runs = [], moves = moveReq(t);
    if (!other) throw new Skip('no triage card');
    let release;
    const gate = new Promise(resolve => { release = resolve; });
    await fake(t.page).route(['POST /api/cards/{card}/auto-run'], async r => {
      runs.push(r.params.card);
      await gate;
      return json(r, {card_id: c.id, status: 'review', card_state: 'review', steps: 1, checks: {}, error: null, steps_summary: []});
    });
    await mockMove(t, r => json(r, {...other, ...cardMoves.todo}));
    const dropRight = async id => {
      await reveal(t, id === c.id ? 'ready' : 'triage');
      await card(t, id).press('Space');
      await t.page.keyboard.press('ArrowRight');
      await t.page.keyboard.press('Enter');
    };
    await t.open();
    try {
      await dropRight(c.id);
      await card(t, c.id).getByText('moving...').waitFor();
      await dropRight(c.id);
      await dropRight(other.id);
      await t.page.locator('.note.ok', {hasText: 'to todo.'}).waitFor({timeout: 2500});
      assert.deepEqual(moves.map(r => r.b), [{status: 'todo'}]);
      await reveal(t, 'ready');
      await card(t, c.id).click();
      assert.ok(await t.page.locator('[data-autorun-go]').isDisabled());
      await t.page.waitForRequest(r => new URL(r.url()).pathname === '/api/board', {timeout: 7500});
      assert.deepEqual(runs, [c.id]);
      assert.equal(await card(t, c.id).getAttribute('data-status'), 'ready');
    } finally { release(); }
    await t.page.locator('.note.ok', {hasText: 'Run landed on review'}).waitFor();
    await card(t, c.id).getByText('moving...').waitFor({state: 'hidden'});
    assert.ok(await t.page.locator('[data-autorun-go]').isEnabled());
  }},
  {name: 'kanban drag: dropping on the same status sends nothing', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    const c = readyCard(t), reqs = moveReq(t); await t.open(); await reveal(t, c.status); await card(t, c.id).waitFor(); await dragTo(t, c.id, 'ready'); await t.page.waitForTimeout(400); assert.equal(reqs.length, 0); assert.match(await t.page.locator('.note.ok, .note.info').first().innerText().catch(() => ''), /already in ready|^$/);
  }},
  {name: 'kanban drag: Triage to Todo uses the operator move without a specification', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    const c = t.data.cards.find(c => c.status === 'triage'), reqs = moveReq(t);
    if (!c) throw new Skip('no triage card');
    await mockMove(t, r => json(r, {...c, ...cardMoves.todo}));
    await t.open(); await reveal(t, c.status); await card(t, c.id).waitFor(); await dragTo(t, c.id, 'todo');
    await t.page.locator('.note.ok', {hasText: 'to todo.'}).waitFor();
    assert.deepEqual(reqs.map(r => r.b), [{status: 'todo'}]);
  }},
  {name: 'kanban keyboard: Review requests the current run, cancel needs confirmation, Plan ready needs a plan', boardMode: 'kanban', needs: ['running'], fn: async t => {
    const c = t.data.cards.find(c => c.status === 'running'), reqs = moveReq(t), reviews = [];
    await fake(t.page).route(['POST /api/cards/{card}/review'], r => {
      reviews.push(r.params.card);
      return json(r, {...c, ...cardMoves.review});
    });
    await t.open();
    async function drop(steps) {
      await reveal(t, 'running');
      await card(t, c.id).press('Space');
      for (let i = 0; i < steps; i++) await t.page.keyboard.press('ArrowRight');
      await t.page.keyboard.press('Enter');
    }
    await drop(1);
    await t.page.getByRole('alert').filter({hasText: 'requires a proposed plan'}).waitFor();
    let message;
    t.page.once('dialog', d => { message = d.message(); return d.dismiss(); });
    await drop(6); assert.match(message, /to canceled/);
    await drop(4);
    await t.page.locator('.note.ok', {hasText: 'Requested review'}).waitFor();
    assert.deepEqual(reviews, [c.id]); assert.deepEqual(reqs, []);
  }},
  {name: 'kanban keyboard: Space picks a card up, Right and Left choose the column, Space drops; Escape cancels without a request', boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = readyCard(t), reqs = moveReq(t); await mockMove(t, r => json(r, {...c, ...cardMoves.paused})); await t.open(); await reveal(t, c.status); const k = card(t, c.id); await k.focus();
    await t.page.keyboard.press('Space'); assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /Picked up/); assert.ok(await k.evaluate(e => e.classList.contains('grabbed'))); await t.page.keyboard.press('ArrowRight'); const say = await t.page.locator('.k-wrap [role=status]').innerText(); assert.match(say, /Target column Running, status running/);
    await t.page.keyboard.press('Escape'); assert.equal(reqs.length, 0); assert.ok(!(await k.evaluate(e => e.classList.contains('grabbed')))); assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /cancelled/);
    await k.focus(); await t.page.keyboard.press('Space'); await t.page.keyboard.press('ArrowRight'); await t.page.keyboard.press('ArrowRight'); assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /Target column Plan ready, status plan_ready/); await t.page.keyboard.press('ArrowRight'); assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /status paused/); await t.page.keyboard.press('Space');
    await t.page.waitForFunction(() => true); await t.page.locator('.note.ok, .note.bad').first().waitFor(); assert.deepEqual(reqs.map(r => r.b), [{status: 'paused'}]); await t.shot(`ex-kanban-keyboard-${t.vpName}.png`);
  }},
  ...['running', 'ready'].map(status => ({name: `kanban keyboard: Done opens the completion handoff from ${status} without writing a status`, boardMode: 'kanban', viewports: ['desktop', 'mobile'], needs: ['running'], fn: async t => {
    const c = status === 'ready' ? readyCard(t) : t.data.cards.find(c => c.status === status), reqs = moveReq(t);
    await t.open(); await reveal(t, status); await card(t, c.id).press('Space');
    for (let i = 0; i < (status === 'ready' ? 6 : 5); i++) await t.page.keyboard.press('ArrowRight');
    assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /handoff/);
    await t.page.keyboard.press('Enter');
    await t.page.locator('[aria-label="Complete"] textarea:focus').waitFor({timeout: 3000});
    assert.ok(await t.page.getByRole('button', {name: 'Complete card', exact: true}).isDisabled());
    assert.deepEqual(reqs, []);
    await t.shot(`ex-kanban-complete-${status}-${t.vpName}.png`);
  }})),
  {name: 'kanban keyboard: idle targets show no lifecycle warning and a controller refusal rolls back', boardMode: 'kanban', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = readyCard(t); await mockMove(t, r => json(r, {error: 'invalid transition Ready -> Triage'}, 400)); await t.open(); await reveal(t, c.status); const k = card(t, c.id); await k.focus(); await t.page.keyboard.press('Space');
    for (let i = 0; i < 4; i++) await t.page.keyboard.press('ArrowLeft'); assert.doesNotMatch(await t.page.locator('.k-wrap [role=status]').innerText(), /may refuse/); await t.page.keyboard.press('Enter'); const refused = t.page.locator('.note.bad[role=alert]', {hasText: 'invalid transition'}); await refused.waitFor(); assert.match(await refused.innerText(), /invalid transition/);
    await t.page.waitForFunction(id => !!document.querySelector(`.k-col[data-status="ready"] [data-card="${id}"]`), c.id, {timeout: 4000});
  }},
  {name: 'kanban keyboard: Enter opens the inspector and arrow keys move between cards in a column', boardMode: 'kanban', needs: ['cards'], fn: async t => {
    await t.open(); const multi = await t.page.locator('.k-cards').evaluateAll(es => es.findIndex(e => e.querySelectorAll('[data-card]').length >= 2)); if (multi < 0) throw new Skip('no column with two cards');
    const cards = t.page.locator('.k-cards').nth(multi).locator('[data-card]'); await cards.first().focus(); await t.page.keyboard.press('ArrowDown'); assert.equal(await t.page.evaluate(() => document.activeElement.dataset.card), await cards.nth(1).getAttribute('data-card'));
    await t.page.keyboard.press('Enter'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: 'inspector: "Move to a section" describes target actions without predicting refusal (mocked)', boardMode: 'kanban', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const c = readyCard(t), reqs = moveReq(t); await mockMove(t, r => json(r, {...c, ...cardMoves.paused})); await t.open(); await reveal(t, c.status); await card(t, c.id).click(); await t.inspect(/^Workflow/);
    const sec = t.page.locator('#insp-panel [aria-label="Move"]'); const go = sec.getByRole('button', {name: 'Move card'}); assert.ok(await go.isDisabled()); const cb = sec.getByRole('combobox', {name: 'Section'}); await cb.click(); await cb.fill('done'); await t.page.keyboard.press('Enter');
    assert.match(await sec.innerText(), /handoff/); await cb.click(); await cb.fill('paused'); await t.page.keyboard.press('Enter'); assert.match(await sec.innerText(), /Move to paused/); await go.click(); await t.page.locator('.note.ok').first().waitFor(); assert.deepEqual(reqs.map(r => r.b), [{status: 'paused'}]);
  }},
  {name: 'section manager: explains the status mapping, offers to save the defaults, and has no id field', boardMode: 'kanban', needs: ['project'], fn: async t => {
    await t.open(); const sm = t.page.getByLabel('Sections', {exact: true}); await sm.locator('summary').click();
    await explanation(sm, 'About sections', /maps to one card status[\s\S]*controller refuses moves the workflow does not allow/);
    const failed = await t.page.getByText(/Sections could not be loaded/).count(); if (failed) assert.match(await t.page.locator('.note.bad[role=alert]', {hasText: 'Sections could not be loaded'}).innerText(), /404|not found/i); else if (!t.data.sections.length) assert.equal(await sm.getByRole('button', {name: 'Save the default sections'}).count(), 1);
    const add = sm.getByRole('form', {name: 'Add a section'}); assert.ok(await add.getByRole('button', {name: 'Add section'}).isDisabled()); assert.equal(await sm.locator('input:not([role=combobox])').count() >= 1, true);
    const statuses = await add.locator('select option').allInnerTexts(); assert.deepEqual(statuses, ['triage', 'todo', 'draft', 'ready', 'running', 'plan_ready', 'paused', 'blocked', 'review', 'done', 'canceled', 'archived']); await t.shot('ex-sections-manager.png');
  }},
  {name: 'WRITE sections: create, duplicate refusal, rename (delete and create) and delete use the endpoints; cards keep their status', boardMode: 'kanban', writes: true, allowResourceErrors: true, needs: ['project'], fn: async t => {
    const P = t.data.projectId, reqs = []; t.page.on('request', r => { if (['POST', 'DELETE'].includes(r.method()) && /sections/.test(r.url())) reqs.push({m: r.method(), u: r.url().replace(BASE + 'api', ''), b: r.postData()}); });
    for (const s of await api('GET', `/projects/${P}/sections`)) await api('DELETE', `/sections/${s.id}`); const before = (await api('GET', `/projects/${P}/cards`)).map(c => c.id + c.status).sort().join();
    await t.open(); const sm = () => t.page.getByLabel('Sections', {exact: true}); await sm().locator('summary').click(); const form = sm().getByRole('form', {name: 'Add a section'}); const nm = uniq('Waiting');
    await form.getByRole('textbox', {name: 'New section name'}).fill(nm); await form.locator('select').selectOption('paused'); await form.getByRole('button', {name: 'Add section'}).click(); await t.page.locator('.note.ok', {hasText: `Section "${nm}" created, mapped to paused.`}).waitFor();
    assert.deepEqual(JSON.parse(reqs[0].b), {name: nm, status: 'paused', position: 0}); await t.page.locator('.k-col .badge', {hasText: nm}).waitFor(); assert.equal(await t.page.locator('.k-hint').innerText().then(x => /Columns are the project's sections/.test(x)), true);
    await form.getByRole('textbox', {name: 'New section name'}).fill(nm); assert.match(await sm().innerText(), /already exists/); assert.ok(await form.getByRole('button', {name: 'Add section'}).isDisabled());
    const second = uniq('Active'); await form.getByRole('textbox', {name: 'New section name'}).fill(second); await form.locator('select').selectOption('running'); await form.getByRole('button', {name: 'Add section'}).click(); await t.page.locator('.note.ok', {hasText: `Section "${second}"`}).waitFor(); assert.equal(JSON.parse(reqs.at(-1).b).position, 1);
    const rn = uniq('Parked'); await sm().getByRole('button', {name: `Rename section ${nm}`}).click(); await sm().getByRole('textbox', {name: `New name for ${nm}`}).fill(rn); assert.match(await sm().innerText(), /deletes the section and creates it again/); await sm().getByRole('button', {name: 'Rename', exact: true}).click(); await t.page.locator('.note.ok', {hasText: `renamed to "${rn}"`}).waitFor();
    assert.deepEqual(reqs.slice(-2).map(r => r.m), ['DELETE', 'POST']); assert.deepEqual(JSON.parse(reqs.at(-1).b), {name: rn, status: 'paused', position: 0}); await t.page.locator('.k-col .badge', {hasText: rn}).waitFor(); await t.shot('ex-sections-custom.png');
    const listed = await api('GET', `/projects/${P}/sections`); assert.deepEqual(listed.map(s => [s.name, s.status]), [[rn, 'paused'], [second, 'running']]);
    for (const s of listed) { await sm().locator('li', {hasText: s.name}).getByRole('button', {name: 'Delete'}).click(); await sm().locator('li', {hasText: s.name}).getByRole('button', {name: 'Confirm delete'}).click(); await t.page.locator('.note.ok', {hasText: `Section "${s.name}" deleted`}).waitFor(); }
    assert.deepEqual(await api('GET', `/projects/${P}/sections`), []); assert.equal((await api('GET', `/projects/${P}/cards`)).map(c => c.id + c.status).sort().join(), before, 'deleting sections changed cards');
  }},
  {name: 'WRITE drag and keyboard moves reach the controller: an allowed move persists, a refused move rolls back', writes: true, allowResourceErrors: true, needs: ['project'], boardMode: 'kanban', fn: async t => {
    const P = t.data.projectId; for (const s of await api('GET', `/projects/${P}/sections`)) await api('DELETE', `/sections/${s.id}`);
    const mk = async title => { const id = (await api('POST', `/projects/${P}/cards`, {title, body: '', priority: 0, dependencies: []})).id; await api('POST', `/cards/${id}/ready`); return id; };
    const a = await mk(uniq('Drag me')), b = await mk(uniq('Key me')), reqs = moveReq(t); await t.open(); await reveal(t, 'ready'); await card(t, a).waitFor();
    await dragTo(t, a, 'paused'); await t.page.locator('.note.ok', {hasText: 'to paused.'}).waitFor(); assert.equal((await api('GET', `/cards/${a}`)).status, 'paused'); assert.equal(await col(t, 'paused').locator(`[data-card="${a}"]`).count(), 1);
    await t.page.getByRole('button', {name: 'Dismiss'}).first().click(); await dragTo(t, a, 'review'); await t.page.locator('.note.bad[role=alert]').waitFor(); assert.match(await t.page.locator('.note.bad').innerText(), /Review requires a running attempt/); assert.equal((await api('GET', `/cards/${a}`)).status, 'paused');
    await t.page.waitForFunction(id => !!document.querySelector(`.k-col[data-status="paused"] [data-card="${id}"]`), a, {timeout: 5000}); await t.page.getByRole('button', {name: 'Dismiss'}).first().click();
    await reveal(t, 'ready');
    const kb = card(t, b); await kb.focus(); await t.page.keyboard.press('Space');
    const statuses = await t.page.locator('.k-col').evaluateAll(cols => cols.map(col => col.dataset.status));
    const steps = statuses.indexOf('paused') - statuses.indexOf('ready');
    assert.ok(steps > 0, 'Paused follows Ready');
    for (let i = 0; i < steps; i++) await t.page.keyboard.press('ArrowRight');
    assert.match(await t.page.locator('.k-wrap [role=status]').innerText(), /status paused/);
    await t.page.keyboard.press('Space'); await t.page.locator('.note.ok', {hasText: 'to paused.'}).waitFor();
    assert.equal((await api('GET', `/cards/${b}`)).status, 'paused'); assert.deepEqual(reqs.map(r => r.b.status), ['paused', 'paused']); await t.shot('ex-kanban-moved.png');
  }},
  // ================= Graph =================
  {name: 'graph: the Board / List / Graph switch is a saved preference and the graph draws one node per visible card', boardMode: 'graph', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); assert.equal(await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'Graph'}).getAttribute('aria-pressed'), 'true'); const now = (await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/cards`)).filter(c => c.status !== 'archived');
    assert.equal(await t.page.locator('.graph [data-node]').count(), now.length); for (const c of now) assert.equal(await t.page.locator(`.graph [data-node="${c.id}"]`).count(), 1, c.title);
    const saved = await t.page.evaluate(() => JSON.parse(localStorage.getItem('entropy.operator.v2')).boardMode); assert.equal(saved, 'graph'); await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'List'}).click(); await t.page.locator('table.data').waitFor();
    await t.page.getByRole('group', {name: 'Board layout'}).getByRole('button', {name: 'Graph'}).click(); await t.page.locator('.graph [data-node]').first().waitFor(); await t.shot(`ex-graph-${t.vpName}.png`);
  }},
  {name: 'graph: every dependency among the visible cards has a connector that starts at the parent and ends at the child', boardMode: 'graph', needs: ['cards'], fn: async t => {
    await t.open(); const now = (await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/cards`)).filter(c => c.status !== 'archived'), ids = new Set(now.map(c => c.id));
    const want = now.flatMap(c => c.dependencies.filter(d => ids.has(d)).map(d => `${d}>${c.id}`)).sort(); if (!want.length) throw new Skip('no dependencies among the cards');
    const got = await t.page.locator('.graph path.edge').evaluateAll(es => es.map(e => e.dataset.edge).sort()); assert.deepEqual(got, want);
    const geo = await t.page.evaluate(() => { const pos = {}; for (const n of document.querySelectorAll('.graph [data-node]')) { const m = n.getAttribute('transform').match(/translate\(([-\d.]+) ([-\d.]+)\)/); const r = n.querySelector('rect.nbox'); pos[n.dataset.node] = {x: +m[1], y: +m[2], w: +r.getAttribute('width'), h: +r.getAttribute('height')}; }
      return [...document.querySelectorAll('.graph path.edge')].map(e => { const d = e.getAttribute('d').match(/M([-\d.]+),([-\d.]+) C.* ([-\d.]+),([-\d.]+)$/); const a = pos[e.dataset.from], b = pos[e.dataset.to]; return {edge: e.dataset.edge, okStart: a && Math.abs(+d[1] - (a.x + a.w)) < 0.5 && Math.abs(+d[2] - (a.y + a.h / 2)) < 0.5, okEnd: b && Math.abs(+d[3] - b.x) < 0.5 && Math.abs(+d[4] - (b.y + b.h / 2)) < 0.5, hasMarker: !!e.getAttribute('marker-end')}; }); });
    assert.deepEqual(geo.filter(g => !g.okStart || !g.okEnd || !g.hasMarker), [], 'connector endpoints do not meet their nodes'); const rx = await t.page.evaluate(() => { const x = id => +document.querySelector(`.graph [data-node="${id}"]`).getAttribute('transform').match(/translate\(([-\d.]+)/)[1]; return [...document.querySelectorAll('.graph path.edge:not(.cycle)')].every(e => x(e.dataset.from) < x(e.dataset.to)); }); assert.ok(rx, 'a parent is not left of its child');
    const big = await t.page.evaluate(() => [...document.querySelectorAll('.graph .mark > *')].filter(e => { const r = e.getBoundingClientRect(); return r.width > 24 || r.height > 24; }).length); assert.equal(big, 0, 'a status mark is drawn larger than 24px (a global CSS class leaks into the SVG)');
    await t.shot('ex-graph-connectors.png');
  }},
  {name: 'graph: a node opens the inspector by click and by Enter, the selected card highlights its connectors, nodes show status, title and priority', boardMode: 'graph', needs: ['cards'], fn: async t => {
    await t.open(); const dep = t.data.cards.find(c => c.status !== 'archived' && c.dependencies.length); if (!dep) throw new Skip('no card with a dependency'); const n = t.page.locator(`.graph [data-node="${dep.id}"]`), hit = n.locator('rect.nbox');
    const label = await n.getAttribute('aria-label'); assert.match(label, new RegExp(`status ${dep.status}, priority ${dep.priority}`)); assert.equal(await n.getAttribute('data-status'), dep.status); assert.match(await n.locator('.t-sub').textContent(), new RegExp(`${dep.status} \\| P`)); assert.ok((await n.locator('.t-title').textContent()).length > 0);
    await hit.click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).getByRole('heading', {name: dep.title}).waitFor(); assert.ok(await t.page.locator('.graph path.edge.hot').count() >= dep.dependencies.length, 'connectors of the selected card are not highlighted');
    await t.page.keyboard.press('Escape'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor({state: 'detached'}); await n.focus(); await t.page.keyboard.press('Enter'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: 'graph keyboard: arrow keys move focus between nodes along the layout', boardMode: 'graph', needs: ['cards'], fn: async t => {
    await t.open(); const dep = t.data.cards.find(c => c.status !== 'archived' && c.dependencies.length && t.data.cards.some(p => p.id === c.dependencies[0] && p.status !== 'archived')); if (!dep) throw new Skip('no visible edge'); await t.page.locator(`.graph [data-node="${dep.id}"]`).focus();
    await t.page.keyboard.press('ArrowLeft'); const at = await t.page.evaluate(() => document.activeElement.dataset.node); assert.notEqual(at, dep.id); assert.ok(dep.dependencies.includes(at) || t.data.cards.some(c => c.id === at), 'focus moved to ' + at);
  }},
  {name: 'graph: pan, zoom buttons, Ctrl+wheel, keyboard zoom and Fit change the view transform', boardMode: 'graph', needs: ['cards'], fn: async t => {
    await t.open(); const tf = () => t.page.evaluate(() => { const m = document.querySelector('.graph > g').getAttribute('transform').match(/translate\(([-\d.]+) ([-\d.]+)\) scale\(([-\d.]+)\)/); return {x: +m[1], y: +m[2], k: +m[3]}; });
    await t.page.getByRole('button', {name: 'Fit'}).click(); const fit = await tf(); await t.page.getByRole('button', {name: 'Zoom in'}).click(); const z = await tf(); assert.ok(z.k > fit.k); await t.page.getByRole('button', {name: 'Zoom out'}).click(); await t.page.getByRole('button', {name: 'Zoom out'}).click(); assert.ok((await tf()).k < z.k);
    await t.page.getByRole('button', {name: 'Fit'}).click(); const f2 = await tf(); assert.ok(Math.abs(f2.k - fit.k) < 0.01); await t.page.locator('.graph-box').evaluate(e => e.scrollIntoView({block: 'start'})); await t.page.evaluate(() => scrollBy(0, -10)); await t.page.waitForTimeout(100); const box = await t.page.locator('.graph-box').boundingBox(); const py = box.y + 12; await t.page.mouse.move(box.x + 5, py); await t.page.mouse.down(); await t.page.mouse.move(box.x + 65, py + 30, {steps: 4}); await t.page.mouse.up();
    const p = await tf(); assert.ok(Math.abs(p.x - f2.x) > 20, 'pan did not move the view'); await t.page.locator('.graph-box').focus(); await t.page.keyboard.press('0'); assert.ok(Math.abs((await tf()).x - f2.x) < 1); await t.page.keyboard.press('+'); assert.ok((await tf()).k > f2.k); await t.page.keyboard.press('ArrowLeft'); await t.page.getByRole('button', {name: '100%'}).click(); assert.equal((await tf()).k, 1);
    await t.page.mouse.move(box.x + box.width / 2, box.y + 60); await t.page.keyboard.down('Control'); await t.page.mouse.wheel(0, -200); await t.page.keyboard.up('Control'); assert.ok((await tf()).k > 1, 'Ctrl+wheel did not zoom');
  }},
  {name: 'graph: a cycle and a missing parent are drawn and explained (mocked board)', boardMode: 'graph', needs: ['cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/board'], async r => { const resp = await r.fetch(); const b = await resp.json(); const [x, y] = b.cards; b.cards = [{...x, ...cardMoves.ready, dependencies: [y.id]}, {...y, ...cardMoves.ready, dependencies: [x.id, 'card-ghost-0000']}]; b.decisions = []; await json(r, b); }, {url: /\/api\/board\?/});
    await t.open(); await t.page.locator('.graph [data-node]').first().waitFor(); assert.match(await t.page.locator('[data-graph-note=cycle]').innerText(), /Dependency cycle/); assert.equal(await t.page.locator('.graph path.edge.cycle').count(), 1); assert.match(await t.page.locator('[data-graph-note=missing]').innerText(), /1 dependency target is not among the loaded cards/);
    assert.equal(await t.page.locator('.graph [data-node].missing').count(), 1); assert.equal(await t.page.locator('.graph [data-node]').count(), 3); const miss = t.page.locator('.graph [data-node].missing'); assert.equal(await miss.getAttribute('role'), 'img', 'a placeholder is not a selectable card'); assert.equal(await miss.getAttribute('tabindex'), null); assert.match(await miss.getAttribute('aria-label'), /^Missing card .*not among the loaded cards/);
    assert.ok(await t.page.locator('.graph-list').isVisible(), 'the dependency list is collapsed'); assert.match(await t.page.locator('.graph-list').innerText(), /cycle/); assert.match(await t.page.locator('.graph-list').innerText(), /not loaded/); await t.shot('ex-graph-cycle.png');
  }},
  {name: 'graph: filters hide nodes and the page counts the connectors it could not draw; archived cards stay out until shown', boardMode: 'graph', needs: ['cards'], fn: async t => {
    await t.open(); const total = await t.page.locator('.graph [data-node]').count(); const dep = t.data.cards.find(c => c.status !== 'archived' && c.dependencies.length); if (!dep) throw new Skip('no dependency');
    const parent = t.data.cards.find(c => c.id === dep.dependencies[0]); await t.expandFilters(); await t.page.getByRole('group', {name: 'Status filter'}).getByRole('button', {name: new RegExp('^' + dep.status)}).click(); const n = await t.page.locator('.graph [data-node]').count(); assert.ok(n < total);
    if (parent && parent.status !== dep.status && parent.status !== 'archived') assert.match(await t.page.locator('[data-graph-note=hidden]').innerText(), /hidden because a card is filtered out/);
    await t.page.getByRole('button', {name: /Clear 1 filter/}).click(); const arch = t.data.cards.filter(c => c.status === 'archived').length; assert.equal(await t.page.locator('.graph [data-node]').count(), total); if (arch) { await t.page.getByRole('checkbox', {name: /Show archived/}).check(); assert.equal(await t.page.locator('.graph [data-node]').count(), total + arch); }
  }},
  {name: 'graph at 360px: the page does not overflow, the graph box stays inside the viewport and Fit scales the layout down on request', boardMode: 'graph', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth) <= 360); const b = await t.page.locator('.graph-box').boundingBox(); assert.ok(b.x >= 0 && b.x + b.width <= 360.5, JSON.stringify(b)); const k = await t.page.evaluate(() => +document.querySelector('.graph > g').getAttribute('transform').match(/scale\(([-\d.]+)\)/)[1]); assert.ok(k <= 1, 'graph is larger than 100%: ' + k); await t.page.getByRole('button', {name: 'Fit'}).click(); const w = await t.page.evaluate(() => { const g = document.querySelector('.graph > g').getBoundingClientRect(), b = document.querySelector('.graph-box').getBoundingClientRect(); return {g: g.width, b: b.width}; }); assert.ok(w.g <= w.b + 1, 'Fit left the layout wider than the box: ' + JSON.stringify(w));
    await t.page.locator('.graph-box').evaluate(e => e.scrollIntoView({block: 'start'})); const cov = await t.page.evaluate(coveredShare, '.graph-box'); assert.ok(cov.ok >= cov.total - 1, 'graph covered by ' + cov.bad.join(', '));
  }},
  // 2.05: the graph is a group of selectable cards, opens at a readable size on a phone, and lists every dependency as controls.
  {name: 'graph a11y: the accessibility tree exposes each card as a button that names its dependencies, and the visible dependency list selects cards', boardMode: 'graph', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await t.open(); const child = t.data.cards.find(c => c.status !== 'archived' && c.dependencies.length >= 2) ?? t.data.cards.find(c => c.status !== 'archived' && c.dependencies.length); if (!child) throw new Skip('no dependency');
    const parent = t.data.cards.find(c => c.id === child.dependencies[0]); if (!parent || parent.status === 'archived') throw new Skip('the parent is not drawn');
    const graph = t.page.getByRole('group', {name: /^Dependency graph with \d+ cards/}); await graph.waitFor();
    const btn = graph.getByRole('button', {name: new RegExp('^' + esc(child.title) + ', status ')}); assert.equal(await btn.count(), 1, 'the card is not a button in the accessibility tree');
    assert.match(await btn.getAttribute('aria-label'), new RegExp('Depends on [^.]*' + esc(parent.title)), 'the card does not name what it waits for');
    assert.match(await graph.getByRole('button', {name: new RegExp('^' + esc(parent.title) + ', status ')}).getAttribute('aria-label'), new RegExp('Blocks [^.]*' + esc(child.title)));
    assert.equal(await t.page.locator('.graph [data-node][tabindex="0"]').count(), 1, 'one roving tab stop for the cards');
    const list = t.page.getByRole('list', {name: 'Dependencies'}); assert.ok(await list.isVisible(), 'the dependency list is collapsed or missing');
    const row = list.getByRole('listitem').filter({hasText: parent.title}).filter({hasText: child.title}).first(); assert.match(await row.innerText(), /waits for|blocks/);
    await row.getByRole('button', {name: child.title, exact: true}).click(); await t.page.getByRole('complementary', {name: 'Card inspector'}).getByRole('heading', {name: child.title}).waitFor();
    await t.shot(`ex-graph-a11y-${t.vpName}.png`);
  }},
  {name: 'graph on a phone: the first view is readable and says it shows part of the graph; arrow keys walk to the last layer and keep the focused card in view', boardMode: 'graph', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    await t.open(); await t.page.locator('.graph-box').evaluate(e => e.scrollIntoView({block: 'start'}));
    const k = await t.page.evaluate(() => +document.querySelector('.graph > g').getAttribute('transform').match(/scale\(([-\d.]+)\)/)[1]); assert.ok(k >= 0.9, 'the graph opens at ' + Math.round(k * 100) + '%, too small to read');
    const sub = await t.page.locator('.graph .node .t-sub').first().evaluate(e => parseFloat(getComputedStyle(e).fontSize) * +document.querySelector('.graph > g').getAttribute('transform').match(/scale\(([-\d.]+)\)/)[1]); assert.ok(sub >= 10, 'node text renders at ' + sub.toFixed(1) + 'px');
    const nodes = await t.page.evaluate(() => [...document.querySelectorAll('.graph [data-node][role=button]')].map(n => ({id: n.dataset.node, x: +n.getAttribute('transform').match(/translate\(([-\d.]+)/)[1]})));
    const maxX = Math.max(...nodes.map(n => n.x)), left = nodes.reduce((a, b) => (b.x < a.x ? b : a)); if (maxX === left.x) throw new Skip('one layer only');
    assert.match(await t.page.locator('[data-graph-note=partial]').innerText(), /part of the graph/);
    const inView = () => t.page.evaluate(() => { const r = document.activeElement.querySelector('.nbox').getBoundingClientRect(), b = document.querySelector('.graph-box').getBoundingClientRect(); return r.left >= b.left - 1 && r.right <= b.right + 1 && r.top >= b.top - 1 && r.bottom <= b.bottom + 1; });
    await t.page.locator(`.graph [data-node="${left.id}"]`).focus(); let x = left.x;
    for (let i = 0; i < nodes.length && x < maxX; i++) { await t.page.keyboard.press('ArrowRight'); await t.page.waitForTimeout(30); x = await t.page.evaluate(() => +document.activeElement.getAttribute('transform').match(/translate\(([-\d.]+)/)[1]); assert.ok(await inView(), 'the focused card is outside the graph box'); }
    assert.equal(x, maxX, 'arrow keys did not reach the last layer'); assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('tabindex')), '0', 'the roving tab stop did not follow focus');
    await t.shot('ex-graph-mobile-walk.png'); await t.page.keyboard.press('Enter'); await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
  }},
  {name: 'graph touch: at 360px a tap on a dependency in the list opens that card, and the list text and targets stay readable', boardMode: 'graph', viewports: ['mobile'], needs: ['cards'], fn: async t => {
    const child = t.data.cards.find(c => c.status !== 'archived' && c.dependencies.some(d => t.data.cards.some(p => p.id === d && p.status !== 'archived'))); if (!child) throw new Skip('no drawn dependency');
    const ctx = await t.browser.newContext({viewport: t.vp, hasTouch: true, isMobile: true}); await blockWrites(ctx, t.writes);
    await ctx.addInitScript(() => { try { localStorage.setItem('entropy.operator.v2', JSON.stringify({boardMode: 'graph', celebrate: false, fireworkSounds: false})); } catch {} });
    const page = await ctx.newPage();
    try {
      await page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}`); await page.locator('.graph .node').first().waitFor({timeout: 15000});
      const list = page.getByRole('list', {name: 'Dependencies'}); const b = list.getByRole('button', {name: child.title, exact: true}).first(); await b.scrollIntoViewIfNeeded();
      const m = await b.evaluate(e => ({h: e.getBoundingClientRect().height, f: parseFloat(getComputedStyle(e).fontSize)})); assert.ok(m.h >= 24 && m.f >= 12, 'list target too small: ' + JSON.stringify(m));
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth) <= t.vp.width, 'the list overflows the page');
      await b.tap(); await page.getByRole('complementary', {name: 'Card inspector'}).getByRole('heading', {name: child.title}).waitFor();
      if (process.env.SHOT_DIR) await page.screenshot({path: require('path').join(process.env.SHOT_DIR, 'ex-graph-touch-mobile.png')});
    } finally { await ctx.close(); }
  }}
]);
