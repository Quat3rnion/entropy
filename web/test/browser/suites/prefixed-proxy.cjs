// 5.16 (t_0e8ef982): the panel under a path prefix. The stack is a scratch controller behind
// prefixed-proxy.cjs, which strips /entropy/ and 404s everything else, so any request that escapes the
// prefix fails loudly here. BASE_URL must be the prefixed page, e.g. http://127.0.0.1:18096/entropy/.
// Covered: bootstrap assets and the bundle load under the prefix, board reads through it, the streamed
// chat targets the prefixed stream URL (writes are intercepted), the
// transferred-file download stays under the prefix (a row without an id renders no link), and push
// registers its service worker inside the prefix scope.
const {suite, assert, BASE} = require('../lib.cjs');
const H = require('./orchestrator.cjs').helpers;
const {chatOpen, composer, conv} = H;

const PREFIX = new URL(BASE).pathname.replace(/\/+$/, ''); // e.g. '/entropy'; '' at the root
const under = path => path.startsWith(PREFIX + '/') || path === PREFIX;

module.exports = suite('prefixed-proxy', [
  {name: 'prefixed: the panel loads under the prefix, every request stays inside it, and the board reads the controller through it', needs: ['project', 'cards'], fn: async t => {
    const seen = [];
    t.page.on('request', r => seen.push(new URL(r.url()).pathname));
    await t.open();
    assert.ok(await t.page.locator('.topbar').isVisible(), 'the panel did not load under the prefix');
    assert.ok(await t.page.locator('table.data tbody tr').count() > 0, 'the board rendered no rows');
    const escaped = seen.filter(p => !under(p));
    assert.deepEqual(escaped, [], `requests escaped the ${PREFIX} prefix`);
    // The bootstrap assets must be served from the prefix, not from the site root.
    assert.ok(seen.includes(`${PREFIX}/favicon.svg`), 'the favicon was not requested under the prefix');
    assert.ok(seen.includes(`${PREFIX}/theme-init.js`), 'theme-init.js was not requested under the prefix');
    assert.ok(seen.some(p => p.startsWith(`${PREFIX}/assets/`) && p.endsWith('.js')), 'the bundle was not requested under the prefix');
  }},
  {name: 'prefixed: the streamed chat posts to the prefixed stream URL and the answer renders', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const {page} = t;
    const answer = 'Hello from the prefixed stream.';
    const sse = `event: delta\ndata: ${JSON.stringify(answer)}\n\nevent: done\ndata: ${JSON.stringify({text: answer, model: 'Fixture:fixture', thinking: null, tool_calls: [], actions: [], commands: [], skills: []})}\n\n`;
    const posts = [];
    await page.route(u => u.pathname.endsWith('/api/chat/stream'), async route => {
      const req = route.request();
      posts.push({url: req.url(), method: req.method()});
      await route.fulfill({status: 200, headers: {'Content-Type': 'text/event-stream'}, body: sse});
    });
    await chatOpen(t);
    await composer(t).fill('hello');
    await page.keyboard.press('Enter');
    const a = conv(t).locator('.msg[data-role=assistant]').last();
    await a.locator('[data-answer]').waitFor({timeout: 20000});
    assert.match(await a.locator('[data-answer]').innerText(), /Hello from the prefixed stream\./, 'the streamed answer did not render');
    assert.equal(posts.length, 1, 'the stream was requested more than once');
    assert.equal(new URL(posts[0].url).pathname, `${PREFIX}/api/chat/stream`, 'the stream URL left the prefix');
    assert.equal(posts[0].method, 'POST');
    assert.equal(new URL(posts[0].url).origin, new URL(BASE).origin);
  }},
  {name: 'prefixed: the transferred-file download stays under the prefix and a row without an id renders no link', viewports: ['desktop'], needs: ['sessions'], fn: async t => {
    const {page} = t;
    const bytes = 'fixture transfer content';
    await page.route(u => u.pathname.endsWith('/api/messages'), route => route.request().method() === 'GET'
      ? route.fulfill({status: 200, headers: {'Content-Type': 'application/json'}, body: JSON.stringify([{sender: 'orchestrator', files: [{transfer_id: 'tr-prefix-1', name: 'report.txt', size: bytes.length}, {name: 'no-id.txt', size: 4}]}])})
      : route.fallback());
    await page.route(u => /\/api\/transfers\/tr-prefix-1\/content$/.test(u.pathname), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/octet-stream'}, body: bytes}));
    await t.open({view: 'sessions'});
    const row = page.locator('[data-session-row]').first();
    await row.waitFor({timeout: 15000});
    await row.locator('.rowbtn').first().click();
    const files = page.locator('section[aria-label="Transferred files"]');
    await files.waitFor({timeout: 15000});
    const links = files.locator('a.file-name');
    try { await links.first().waitFor({timeout: 10000}); }
    catch { assert.fail(`the download link never appeared; the files section says: ${(await files.innerText().catch(() => '(unreadable)')).replace(/\s+/g, ' ').slice(0, 300)}`); }
    assert.equal(await links.count(), 1, 'a row without a transfer id must not render a link');
    assert.ok((await files.innerText()).includes('no-id.txt'), 'the id-less row lost its file name');
    const href = await links.first().getAttribute('href');
    assert.ok(href, 'the download link has no href');
    assert.equal(new URL(href, t.BASE).pathname, `${PREFIX}/api/transfers/tr-prefix-1/content`, 'the download link left the prefix');
    assert.ok(await links.first().getAttribute('download') !== null, 'the download link lost its download attribute');
    // The headless shell cancels a real download click, so the bytes are read through the same prefixed href.
    const content = await page.evaluate(async href => {
      const res = await fetch(href);
      return {status: res.status, text: await res.text()};
    }, href);
    assert.equal(content.status, 200, 'the download request did not succeed through the prefix');
    assert.equal(content.text, bytes, 'the downloaded bytes did not come from the controller path');
  }},
  {name: 'prefixed: push creates its registration through the prefix and registers the worker inside the prefix scope', viewports: ['desktop'], fn: async t => {
    const {page} = t;
    const registrations = [];
    await page.addInitScript(() => {
      // The headless shell reports notifications as denied and cannot prompt; the test owns that gate.
      Object.defineProperty(Notification, 'permission', {configurable: true, get: () => 'granted'});
      Notification.requestPermission = () => Promise.resolve('granted');
      window.__swReg = null;
      const fake = {installing: null, waiting: null, active: {state: 'activated'}, addEventListener() {}, removeEventListener() {},
        update: () => Promise.resolve(), unregister: () => Promise.resolve(true),
        pushManager: {subscribe: () => Promise.reject(new Error('no push manager in the stub'))}};
      navigator.serviceWorker.register = (script, opts) => {
        window.__swReg = {script: String(script), scope: String(opts?.scope ?? '')};
        return Promise.resolve(fake);
      };
    });
    await page.route(u => u.pathname.endsWith('/api/auth/state'), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({required: false, env_forced: false, has_users: false, principal: {id: 'u-prefix', name: 'Fixture Operator', role: 'admin'}, route_hints: null})}));
    await page.route(u => /\/api\/push\/registrations(\/.+)?$/.test(u.pathname), async route => {
      const m = route.request().method();
      if (m === 'DELETE') {
        // The failed enable cleans its registration up; confirm the revocation so the guard sees no write.
        return route.fulfill({status: 200, headers: {'Content-Type': 'application/json'}, body: JSON.stringify({revoked: true})});
      }
      if (m === 'POST') registrations.push(route.request().url());
      route.fulfill({status: 200, headers: {'Content-Type': 'application/json'},
        body: JSON.stringify({controller_id: 'c-prefix', registration_id: 'reg-prefix-1', relay_origin: 'https://relay.invalid', active: false})});
    });
    await t.open({view: 'settings'});
    await page.locator('.cc-nav').getByRole('button', {name: /^Notifications/}).click();
    const enable = page.getByRole('button', {name: 'Enable push', exact: true});
    try { await enable.waitFor({timeout: 15000}); }
    catch {
      const dump = await page.locator('section[aria-labelledby="push-title"]').innerText().catch(() => '(push section not found)');
      assert.fail(`Enable push never appeared; the push section says: ${dump.replace(/\s+/g, ' ').slice(0, 300)}`);
    }
    await enable.click();
    await page.waitForFunction(() => window.__swReg, null, {timeout: 20000});
    const rec = await page.evaluate(() => window.__swReg);
    assert.ok(under(new URL(rec.script).pathname), `the service worker script left the prefix: ${rec.script}`);
    assert.ok(rec.scope.startsWith(new URL(PREFIX + '/', t.BASE).href) && rec.scope.endsWith('/entropy-push/'),
      `the service worker scope left the prefix: ${rec.scope}`);
    assert.deepEqual(registrations, [new URL('api/push/registrations', BASE).href]);
  }},
  {name: 'prefixed: the usage and trace export links stay under the prefix', viewports: ['desktop'], fn: async t => {
    const {page} = t;
    const trace = {id: 'trc-prefix-1', status: 'completed', agent: 'worker', goal: 'Fixture trace', started_at: '2026-12-01T10:00:00Z',
      finished_at: '2026-12-01T10:05:00Z', events: [{session_id: t.data.sessions[0]?.id ?? '', kind: 'message', at: '2026-12-01T10:01:00Z'}]};
    await page.route(u => u.pathname.endsWith('/api/traces/summaries'), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/json'}, body: JSON.stringify({sessions: [{id: 'trc-prefix-1', status: 'completed', agent: 'worker', goal: 'Fixture trace', started_at: '2026-12-01T10:00:00Z', finished_at: '2026-12-01T10:05:00Z', event_count: 1}], total: 1, limit: 50, offset: 0})}));
    await page.route(u => u.pathname.endsWith('/api/traces/trc-prefix-1'), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/json'}, body: JSON.stringify(trace)}));
    await t.open({view: 'settings'});
    await page.locator('.cc-nav').getByRole('button', {name: 'Usage', exact: true}).click();
    const usageLink = page.getByRole('link', {name: 'Open raw usage export (JSON)'});
    await usageLink.waitFor({timeout: 10000});
    assert.equal(new URL(await usageLink.getAttribute('href'), t.BASE).pathname, `${PREFIX}/api/usage/export`, 'the usage export link left the prefix');
    await t.go('sessions');
    await page.getByRole('tab', {name: 'Traces', exact: true}).click();
    await page.locator('section:has(#tc-h) details summary').first().click();
    const md = page.getByRole('link', {name: 'Export Markdown', exact: true});
    await md.waitFor({timeout: 10000});
    assert.equal(new URL(await md.getAttribute('href'), t.BASE).pathname, `${PREFIX}/api/traces/trc-prefix-1/export/markdown`, 'the trace Markdown export link left the prefix');
    const jl = page.getByRole('link', {name: 'Export JSONL', exact: true});
    assert.equal(new URL(await jl.getAttribute('href'), t.BASE).pathname, `${PREFIX}/api/traces/trc-prefix-1/export/jsonl`, 'the trace JSONL export link left the prefix');
  }},
  {name: 'prefixed: message file downloads and controller images stay under the prefix', viewports: ['desktop'], needs: ['sessions'], fn: async t => {
    const {page} = t;
    const sid = t.data.sessions[0].id;
    const shot = 'shot-00000000-0000-0000-0000-000000000001';
    const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==', 'base64');
    const msg = {id: 7, direction: 'received', sender: 'agent-alpha', recipients: ['operator'],
      body: `Here is ![the shot](/api/screenshots/${shot})`,
      files: [{name: 'report.txt', size: 12, sha256: 'fixture', transfer_id: 'tr-msg-1'}], created_at: '2026-12-01T10:00:00Z', read_by: []};
    const shots = [];
    await page.route(u => /\/api\/sessions\/[^/]+\/transcript$/.test(u.pathname), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/json'},
      body: JSON.stringify([{role: 'message', at: '2026-12-01T10:00:00Z', text: JSON.stringify(msg)}])}));
    await page.route(u => /\/api\/transfers\/tr-msg-1\/content$/.test(u.pathname), route => route.fulfill({status: 200, headers: {'Content-Type': 'application/octet-stream'}, body: 'fixture message file bytes'}));
    await page.route(u => u.pathname === `/api/screenshots/${shot}` || u.pathname === `${PREFIX}/api/screenshots/${shot}`, async route => {
      shots.push(route.request().url());
      route.fulfill({status: 200, headers: {'Content-Type': 'image/png'}, body: png});
    });
    await t.open({view: 'sessions'});
    await page.locator(`[data-session-row="${sid}"] .rowbtn`).click();
    const row = page.locator('[data-msg-file="report.txt"]');
    await row.waitFor({timeout: 10000});
    const link = row.locator('a');
    const href = await link.getAttribute('href');
    assert.ok(href, 'the message file has no download link');
    assert.equal(new URL(href, t.BASE).pathname, `${PREFIX}/api/transfers/tr-msg-1/content`, 'the message file link left the prefix');
    const content = await page.evaluate(async u => { const r = await fetch(u); return {status: r.status, text: await r.text()}; }, href);
    assert.equal(content.status, 200, 'the message file download did not succeed through the prefix');
    assert.equal(content.text, 'fixture message file bytes', 'the downloaded bytes did not come from the controller path');
    const img = page.locator('[data-msg-body] img');
    // The thumbnail is lazy and may stay hidden off-screen; the contract is the canonical prefixed src, not the paint.
    await img.waitFor({state: 'attached', timeout: 10000});
    const src = await img.getAttribute('src');
    assert.ok(src, 'the controller image lost its src');
    assert.equal(new URL(src, t.BASE).pathname, `${PREFIX}/api/screenshots/${shot}`, 'the controller image URL left the prefix');
    assert.ok(shots.length <= 1, `the screenshot was requested ${shots.length} times`);
  }}
]);
