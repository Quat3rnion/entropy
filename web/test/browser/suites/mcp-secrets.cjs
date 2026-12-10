// t_1b3d0413: the MCP credential binding surface on the MCP servers page (Installed tab).
// The controller is MOCKED with a small stateful fake registered through the shared fake controller,
// so every response is validated against the route catalogue (McpSecretStatus is a closed schema) and
// the read-only pass writes nothing. The fake enforces the controller's own refusal rules: set is
// refused while a binding is active or stale, rotate needs a matching active binding, remove needs an
// active one, and a tombstone is replaced only by an explicit new set.
const {suite, assert, BASE} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'mcp-secrets');
const {json} = require('./_shared.cjs');
// Direct calls to the (scratch) controller, outside the page: setup and the 200/400 checks.
const call = async (method, p, body) => { const r = await fetch(BASE + 'api' + p, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined}); const x = await r.text(); let j; try { j = JSON.parse(x); } catch { j = x; } return {status: r.status, body: j}; };

const at = '2026-01-01T00:00:00Z';
const ENDPOINT = 'https://mcp.acme.example/mcp';
const noOverflow = async t => { const w = await t.page.evaluate(() => document.documentElement.scrollWidth); assert.ok(w <= t.vp.width, 'page overflows horizontally: ' + w); };
const open = async (t, view) => { await t.open({view}); await t.page.waitForTimeout(350); };
const rec = (t, id) => t.page.locator(`[data-rec="${id}"]`);
// One trusted HTTP record and one trusted stdio record; the panel shows the binding surface for both.
const HTTP = {id: 'ext-mh', kind: 'mcp', name: 'Remote Server', source: 'mcp-registry:acme/remote', scope: 'user', status: 'enabled', trusted: true, installed_at: at, config: {url: ENDPOINT, env_names: ['ACME_TOKEN'], access: {}}, note: 'Reviewed by the owner'};
const STDIO = {id: 'ext-ms', kind: 'mcp', name: 'Process Server', source: 'mcp-registry:acme/srv-s', scope: 'user', status: 'enabled', trusted: true, installed_at: at, config: {command: 'npx', args: ['-y', 'acme-mcp@1.2.0'], transport: 'stdio', env_names: ['ACME_TOKEN'], access: {}}, note: 'Reviewed by the owner'};

function fakeCatalog(t, mcp) { fake(t.page).route(['GET /api/mcp'], r => json(r, mcp)); }

// A stateful binding fake: 'none' | 'active' | 'stale' | 'removed'. It records every call and
// refuses exactly where the controller refuses (mcp_secrets.rs set_binding/rotate_binding/remove_binding).
// st.reply(r, key, id, body, st) may answer a call first; it returns truthy when it fulfilled the
// route, and the fake controller's own op/params name the matched operation.
function fakeSecrets(t, {mode = 'none'} = {}) {
  const st = {calls: [], state: mode, header: 'Authorization', reply: null};
  const status = () => {
    if (st.state === 'none') return {present: false, state: null, header: null, endpoint: null, scope: null, stale: false, created_at: null, updated_at: null};
    return {present: st.state === 'active' || st.state === 'stale', state: st.state === 'removed' ? 'removed' : 'active', header: st.header, endpoint: ENDPOINT, scope: 'user', stale: st.state === 'stale', created_at: at, updated_at: at};
  };
  const refuse = (r, msg) => json(r, {error: msg}, 400);
  const handler = async (r, request) => {
    const key = r.op.key.includes('/rotate') ? 'rotate' : request.method();
    const id = r.params.id;
    const body = request.postData() ? JSON.parse(request.postData()) : null;
    st.calls.push({key, id, body});
    if (st.reply && (await st.reply(r, key, id, body, st))) return;
    if (key === 'GET') return json(r, status());
    if (key === 'PUT') {
      if (st.state === 'active' || st.state === 'stale') return refuse(r, 'this MCP server already has a credential binding; rotate it instead');
      if (!body || typeof body.header !== 'string' || !body.header || typeof body.value !== 'string' || !body.value) return refuse(r, 'bad header or value');
      st.state = 'active'; st.header = body.header;
      return json(r, status());
    }
    if (key === 'rotate') {
      if (st.state === 'none') return refuse(r, 'this MCP server has no credential binding; set one first');
      if (st.state === 'removed') return refuse(r, 'this MCP credential binding was removed; set a new binding instead');
      if (st.state === 'stale') return refuse(r, 'this MCP server no longer matches the stored binding; remove it and set a new binding under the new identity');
      if (!body || typeof body.value !== 'string' || !body.value) return refuse(r, 'bad value');
      return json(r, status());
    }
    // DELETE
    if (st.state !== 'active' && st.state !== 'stale') return refuse(r, st.state === 'removed' ? 'this MCP credential binding is already removed' : 'this MCP server has no credential binding');
    st.state = 'removed';
    return json(r, status());
  };
  fake(t.page).route(['GET /api/mcp/{id}/secret', 'PUT /api/mcp/{id}/secret', 'POST /api/mcp/{id}/secret/rotate', 'DELETE /api/mcp/{id}/secret'], handler);
  return st;
}

const cred = (t, id) => rec(t, id).locator('[data-cred]');
const openDisclosure = async (t, id) => { await cred(t, id).locator('summary').click(); await cred(t, id).locator('[data-cred-body]').waitFor(); };
// The set form, filled and submitted entirely by keyboard: focus check, header, typed value, Enter.
const setByKeyBoard = async (t, d, headerName, value) => {
  await d.getByRole('button', {name: 'Set credential binding'}).click();
  const form = d.getByRole('form', {name: /Set credential binding for/});
  await form.waitFor();
  await t.page.waitForFunction(() => { const a = document.activeElement; return !!a && a.tagName === 'INPUT' && a.type === 'text' && !!a.closest('[data-cred-set-form]'); }, undefined, {timeout: 3000});
  await form.getByLabel('Header name').fill(headerName);
  const valueBox = form.locator('input[type=password]');
  await valueBox.pressSequentially(value);
  await valueBox.press('Enter');
  return form;
};

module.exports = suite('mcp-secrets', [
  {name: 'mcp credentials: a stdio server is told bindings are HTTP-only and nothing about a binding is fetched', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCatalog(t, [STDIO]); const st = fakeSecrets(t); await open(t, 'mcp');
    const d = cred(t, 'ext-ms'); await openDisclosure(t, 'ext-ms');
    assert.match(await d.locator('[data-cred-stdio]').innerText(), /Credential bindings are HTTP-only[\s\S]*runs as a process on the controller host \(stdio\)[\s\S]*come from the controller's own environment/);
    assert.equal(await d.locator('[data-cred-state]').count(), 0, 'a stdio record shows no binding state');
    assert.equal(st.calls.length, 0, 'no binding status is fetched for a stdio server');
    await t.shot(`mcp-cred-stdio-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'mcp credentials: no binding is said plainly (host-env legacy); the set form enters by keyboard only, sends header+value once, wipes the box and shows active presence without the value', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCatalog(t, [HTTP]); const st = fakeSecrets(t, {mode: 'none'}); await open(t, 'mcp');
    const d = cred(t, 'ext-mh'); await openDisclosure(t, 'ext-mh');
    await d.locator('[data-cred-state="none"]').waitFor();
    assert.match(await d.locator('[data-cred-state="none"]').innerText(), /No binding stored[\s\S]*legacy behaviour[\s\S]*controller host's own environment/);
    await t.shot(`mcp-cred-none-${t.vpName}.png`);
    await setByKeyBoard(t, d, 'X-Acme-Key', 's3cret-token');
    await d.locator('[data-cred-state="active"]').waitFor();
    assert.deepEqual(st.calls.filter(c => c.key === 'PUT'), [{key: 'PUT', id: 'ext-mh', body: {header: 'X-Acme-Key', value: 's3cret-token'}}]);
    const active = d.locator('[data-cred-state="active"]');
    assert.equal(await active.locator('[data-cred-header]').innerText(), 'X-Acme-Key');
    assert.equal(await active.locator('[data-cred-endpoint]').innerText(), ENDPOINT);
    assert.ok(!(await d.innerText()).includes('s3cret-token'), 'the value is read back somewhere');
    assert.equal(await d.locator('input[type=password]').count(), 0, 'the form is still open after saving');
    const stored = await t.page.evaluate(() => Object.entries({...localStorage, ...sessionStorage}).map(([k, v]) => k + '=' + v).join('\n'));
    assert.ok(!stored.includes('s3cret-token'), 'the value is in browser storage');
    await t.shot(`mcp-cred-active-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'mcp credentials: rotate replaces only the value; removal is two steps and ends in the tombstone note (delivery stopped, no host-env fallback)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCatalog(t, [HTTP]); const st = fakeSecrets(t, {mode: 'active'}); await open(t, 'mcp');
    const d = cred(t, 'ext-mh'); await openDisclosure(t, 'ext-mh');
    await d.locator('[data-cred-state="active"]').waitFor();
    assert.match(await d.locator('[data-cred-active]').innerText(), /Binding active[\s\S]*Authorization[\s\S]*never returned/);
    await d.getByRole('button', {name: 'Rotate value'}).click();
    const form = d.getByRole('form', {name: /Rotate credential value for/});
    await form.waitFor();
    await form.locator('input[type=password]').pressSequentially('rotated-value');
    await form.locator('input[type=password]').press('Enter');
    await d.locator('[data-cred-state="active"]').waitFor();
    assert.deepEqual(st.calls.filter(c => c.key === 'rotate'), [{key: 'rotate', id: 'ext-mh', body: {value: 'rotated-value'}}]);
    assert.equal(await d.locator('[data-cred-header]').innerText(), 'Authorization', 'rotation changed the header');
    await d.getByRole('button', {name: 'Remove binding'}).click();
    assert.equal(st.calls.filter(c => c.key === 'DELETE').length, 0, 'the first press only arms the confirmation');
    await d.getByRole('button', {name: 'Confirm remove binding'}).click();
    await d.locator('[data-cred-state="removed"]').waitFor();
    assert.match(await d.locator('[data-cred-removed]').innerText(), /Removed[\s\S]*does not fall back to host environment values[\s\S]*fails until a new binding is set/);
    assert.deepEqual(st.calls.filter(c => c.key === 'DELETE'), [{key: 'DELETE', id: 'ext-mh', body: null}]);
    await t.shot(`mcp-cred-removed-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'mcp credentials: a stale binding explains fail-closed and offers removal only; removing it allows a fresh explicit set', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCatalog(t, [HTTP]); const st = fakeSecrets(t, {mode: 'stale'}); await open(t, 'mcp');
    const d = cred(t, 'ext-mh'); await openDisclosure(t, 'ext-mh');
    await d.locator('[data-cred-state="stale"]').waitFor();
    assert.match(await d.locator('[data-cred-stale]').innerText(), /no longer matches the server record[\s\S]*fails closed/);
    assert.match(await d.innerText(), /Remove the binding, then set a new one under the new identity/);
    assert.equal(await d.getByRole('button', {name: 'Rotate value'}).count(), 0, 'rotate is offered for a stale binding');
    assert.equal(await d.getByRole('button', {name: /Set credential binding|Set a new binding/}).count(), 0, 'set is offered for a stale binding');
    await d.getByRole('button', {name: 'Remove binding'}).click();
    await d.getByRole('button', {name: 'Confirm remove binding'}).click();
    await d.locator('[data-cred-state="removed"]').waitFor();
    await d.getByRole('button', {name: 'Set a new binding'}).click();
    const form = d.getByRole('form', {name: /Set credential binding for/});
    await form.waitFor();
    await form.getByLabel('Header name').fill('X-Acme-Key');
    await form.locator('input[type=password]').pressSequentially('fresh-token');
    await form.locator('input[type=password]').press('Enter');
    await d.locator('[data-cred-state="active"]').waitFor();
    assert.deepEqual(st.calls.filter(c => c.key === 'PUT'), [{key: 'PUT', id: 'ext-mh', body: {header: 'X-Acme-Key', value: 'fresh-token'}}], 'the tombstone is replaced only by the explicit set');
    await t.shot('mcp-cred-stale-rebound.png');
  }},
  {name: 'mcp credentials: a refusal shows the controller reason and offers a refresh; an absent endpoint says the controller does not support bindings', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    fakeCatalog(t, [HTTP]); const st = fakeSecrets(t, {mode: 'none'});
    st.reply = async (r, key) => { if (key !== 'PUT') return false; await json(r, {error: 'this MCP server already has a credential binding; rotate it instead'}, 400); return true; };
    await open(t, 'mcp');
    const d = cred(t, 'ext-mh'); await openDisclosure(t, 'ext-mh');
    await setByKeyBoard(t, d, 'X-Acme-Key', 's3cret-token');
    await d.locator('[data-cred-error]').waitFor();
    assert.match(await d.locator('[data-cred-error]').innerText(), /already has a credential binding; rotate it instead/);
    assert.equal(await d.locator('[data-cred-state="none"]').count(), 1, 'a refused set invents no state: still none');
    await t.shot('mcp-cred-refused.png');
    await d.getByRole('button', {name: 'Refresh binding status'}).click();
    await d.locator('[data-cred-state="none"]').waitFor();
    // The honest absent-endpoint note: reopen the disclosure so a fresh read meets a controller without the route.
    st.reply = async (r, key) => { if (key !== 'GET') return false; await json(r, {error: 'not found'}, 404); return true; };
    await d.locator('summary').click();
    await d.locator('summary').click();
    await d.locator('[data-cred-unsupported]').waitFor();
    assert.match(await d.locator('[data-cred-unsupported]').innerText(), /does not support credential bindings[\s\S]*404/);
    await t.shot('mcp-cred-unsupported.png');
  }},
  {name: 'WRITE MCP credential binding on the real controller: an approved HTTP server starts with no binding; set, rotate and remove each answer 200 through the real form and the UI, the status stays presence-only, and the tombstone blocks', writes: true, needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const nm = 'MCP binding probe ' + Date.now().toString(36);
    const made = (await call('POST', '/extensions', {kind: 'mcp', name: nm, source: 'path:/srv/mcp/probe', scope: 'user', config: {url: 'https://mcp.acme.example/mcp', env_names: ['ACME_TOKEN']}})).body;
    assert.ok(made.id, JSON.stringify(made));
    assert.equal(made.trusted, false);
    const approved = await call('POST', `/extensions/${made.id}/install`, {trusted: true, note: 'Reviewed for the binding check.'});
    assert.ok(approved.status >= 200 && approved.status < 300, JSON.stringify(approved));
    try {
      await open(t, 'mcp');
      const r = rec(t, made.id); await r.waitFor();
      assert.equal(await r.locator('[data-trust]').innerText(), 'trusted');
      const d = cred(t, made.id);
      await openDisclosure(t, made.id);
      // The real GET: an approved server with no binding says so (HTTP 200, presence only).
      await d.locator('[data-cred-state="none"]').waitFor();
      const none = await call('GET', `/mcp/${made.id}/secret`);
      assert.equal(none.status, 200, JSON.stringify(none.body));
      assert.equal(none.body.state, null); assert.equal(none.body.present, false);
      // The real set, entered by keyboard through the form.
      await d.getByRole('button', {name: 'Set credential binding'}).click();
      const form = d.getByRole('form', {name: /Set credential binding for/});
      await form.waitFor();
      await form.getByLabel('Header name').fill('X-Probe-Key');
      await form.locator('input[type=password]').pressSequentially('probe-secret-value');
      await form.locator('input[type=password]').press('Enter');
      await d.locator('[data-cred-state="active"]').waitFor();
      assert.equal(await d.locator('[data-cred-header]').innerText(), 'X-Probe-Key');
      const active = await call('GET', `/mcp/${made.id}/secret`);
      assert.equal(active.status, 200, JSON.stringify(active.body));
      assert.equal(active.body.state, 'active'); assert.equal(active.body.present, true);
      assert.equal(active.body.header, 'X-Probe-Key'); assert.equal(active.body.endpoint, 'https://mcp.acme.example/mcp');
      assert.ok(!('value' in active.body), 'the status carries the secret value');
      assert.ok(!(await r.innerText()).includes('probe-secret-value'), 'the value is read back into the page');
      await t.shot('mcp-cred-real-active.png');
      // The real rotate: only the value changes.
      await d.getByRole('button', {name: 'Rotate value'}).click();
      const rotate = d.getByRole('form', {name: /Rotate credential value for/});
      await rotate.waitFor();
      await rotate.locator('input[type=password]').pressSequentially('rotated-probe-value');
      await rotate.locator('input[type=password]').press('Enter');
      await d.locator('[data-cred-state="active"]').waitFor();
      const rotated = await call('GET', `/mcp/${made.id}/secret`);
      assert.equal(rotated.status, 200, JSON.stringify(rotated.body));
      assert.equal(rotated.body.state, 'active'); assert.equal(rotated.body.header, 'X-Probe-Key');
      // The real remove: two steps, then the tombstone.
      await d.getByRole('button', {name: 'Remove binding'}).click();
      await d.getByRole('button', {name: 'Confirm remove binding'}).click();
      await d.locator('[data-cred-state="removed"]').waitFor();
      const removed = await call('GET', `/mcp/${made.id}/secret`);
      assert.equal(removed.status, 200, JSON.stringify(removed.body));
      assert.equal(removed.body.state, 'removed'); assert.equal(removed.body.present, false);
      // The controller's own rules, seen from the API: a second set replaces the tombstone; while active, set is refused.
      const again = await call('PUT', `/mcp/${made.id}/secret`, {header: 'X-Probe-Key', value: 're-approved-value'});
      assert.equal(again.status, 200, JSON.stringify(again.body));
      assert.equal(again.body.state, 'active');
      const refused = await call('PUT', `/mcp/${made.id}/secret`, {header: 'X-Probe-Key', value: 'no'});
      assert.equal(refused.status, 400, JSON.stringify(refused.body));
      const staleRotate = await call('POST', `/mcp/${made.id}/secret/rotate`, {value: 'too-easy'});
      assert.equal(staleRotate.status, 200, JSON.stringify(staleRotate.body));
    } finally { await call('DELETE', '/extensions/' + made.id); }
  }},
]);