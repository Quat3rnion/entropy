// Requests for root rights. An agent asks to run one exact script as root; the operator reads it and approves or declines. The interactions
// API is a stateful mock, so nothing reaches the controller and no command runs.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, light} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, composer, chatOpen, noOverflow} = H;

const STREAM = () => {
  const real = window.fetch.bind(window);
  window.__sse = {ctl: null, enc: new TextEncoder()};
  window.__sse.send = (name, data) => window.__sse.ctl.enqueue(window.__sse.enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.fetch = (url, opts = {}) => {
    if (!String(url).endsWith('/api/chat/stream')) return real(url, opts);
    const body = new ReadableStream({start(c) { window.__sse.ctl = c; }});
    return Promise.resolve(new Response(body, {status: 200, headers: {'Content-Type': 'text/event-stream'}}));
  };
};

const PASSWORD = 'panel-password-5b';
const SCRIPT = 'set -e\n# install the unit\ninstall -m 0644 "$ROOT_FILES/app.service" /etc/systemd/system/app.service\n# \u202Eevil\u200B **not bold**\nsystemctl daemon-reload\n';
const PAYLOAD = {
  title: 'root on server.example', machine: 'server.example', user: 'root', login: 'deploy', outside_sandbox: false,
  reason: 'The service needs a unit file that root owns.', undo: 'rm /etc/systemd/system/app.service', digest: 'a'.repeat(64),
  spec: {target: {ssh: true, user: 'deploy', host: 'server.example', port: 22, identity: null, host_keys: [], fingerprints: ['ssh-ed25519 SHA256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWG3hSuFU']},
    script: SCRIPT, files: [{path: '/home/deploy/app.service', name: 'app.service', sha256: 'b'.repeat(64), size: 24}], timeout_secs: 300}
};
const ID = 'intr-root1';

function fakeRoot(t, {held = null, payload = PAYLOAD, files, encrypted} = {}) {
  const st = {posts: [], held, files, encrypted, row: {id: ID, kind: 'root', project_id: t.data.projectId, card_id: null, session_id: null, agent: 'worker', payload, state: 'pending', answer: null, summary: null, created_at: new Date(Date.now() - 60000).toISOString(), answered_at: null}};
  const ops = ['GET /api/interactions', 'GET /api/interactions/{id}', 'POST /api/root-requests/{id}', 'POST /api/root-requests/{id}/view', 'POST /api/root-requests/{id}/decline', 'POST /api/root-requests/{id}/stop', 'POST /api/root-requests/{id}/forget'];
  controller(t.page, 'root-request').route(ops, r => {
    const req = r.request(), parts = new URL(req.url()).pathname.split('/').slice(2); // ['interactions'|'root-requests', id?, action?]
    if (req.method() === 'GET') return json(r, parts.length === 1 ? (st.row.state === 'pending' ? [st.row] : []) : st.row);
    const action = parts[2] ?? 'approve', body = JSON.parse(req.postData() || '{}');
    if (action === 'view') return json(r, {needs_password: true, held_until: st.held, running: st.row.answer?.run === 'running', card_title: null, in_card: false, encrypted: st.encrypted ?? true,
      files: st.files ??  [{path: '/home/deploy/app.service', content: '[Unit]\nDescription=App\n'}]});
    st.posts.push({action, body});
    if (action === 'forget') { st.held = null; return json(r, {forgotten: true}); }
    if (action === 'decline') Object.assign(st.row, {state: 'declined', answer: {note: body.note ?? null}});
    else if (action === 'stop') Object.assign(st.row, {state: 'answered', answer: {run: 'unknown', message: 'The run was stopped. A process on server.example can still run.', approved_by: 'boss', stdout: '', stderr: ''}});
    else st.row.answer = {run: 'running', approved_by: 'boss'};
    return json(r, st.row);
  }, {url: /\/api\/(interactions|root-requests)(\/[^?]*)?(\?.*)?$/});
  return st;
}

async function open(t, options) {
  await t.page.addInitScript(STREAM);
  const st = fakeRoot(t, options);
  H.fakeChat(t, {});
  await chatOpen(t);
  await t.page.evaluate(() => { window.__sse.ctl = null; });
  await composer(t).fill('install it'); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__sse.ctl);
  await t.page.evaluate(([id, payload]) => window.__sse.send('interaction', {id, kind: 'root', payload}), [ID, options?.payload ?? PAYLOAD]);
  const card = conv(t).locator(`[data-interaction="${ID}"]`);
  await card.locator('[data-root-run]').waitFor();
  return {st, card};
}

module.exports = suite('root-request', [
  {name: 'root request: the machine, the user and the exact script show; the password leaves the page; Run as root sends the digest one time', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {st, card} = await open(t);
    assert.match(await card.locator('[data-root-target]').innerText(), /server\.example\s+as root/);
    const script = card.locator('[data-root-script]');
    assert.equal(await script.textContent(), SCRIPT.replace('\u202E', '\\u{202E}').replace('\u200B', '\\u{200B}'));
    assert.deepEqual(await script.locator('[data-hidden-char]').allInnerTexts(), ['\\u{202E}', '\\u{200B}']);
    assert.equal(await script.locator('strong').count(), 0, 'the script was read as Markdown');
    assert.match(await card.locator('[data-root-file]').innerText(), new RegExp('b'.repeat(64)));
    assert.match(await card.locator('[data-root-size]').innerText(), /5 lines, \d+ bytes/);
    assert.ok(await card.locator('[data-root-content]').isVisible(), 'a short file is open');
    assert.match(await card.locator('[data-root-limit]').innerText(), /With the sandbox off/);
    assert.match(await card.locator('[data-root-trust]').locator('xpath=preceding-sibling::p[1]').innerText(), /this chat and machine/);
    assert.equal(await card.locator('[data-root-note]').count(), 0, 'the note field takes room before Decline');
    assert.match(await card.locator('[data-root-content]').innerText(), /Description=App/);
    assert.match(await card.locator('[data-root-trust]').innerText(), /login account/);
    const run = card.locator('[data-root-run]'); assert.ok(await run.isDisabled(), 'Run without a password');
    await noOverflow(t); await card.scrollIntoViewIfNeeded(); await t.shot(`root-request-dark-${t.vpName}.png`);
    await run.scrollIntoViewIfNeeded(); await t.shot(`root-request-actions-dark-${t.vpName}.png`);
    await light(t); await noOverflow(t); await card.scrollIntoViewIfNeeded(); await t.shot(`root-request-light-${t.vpName}.png`);
    await run.scrollIntoViewIfNeeded(); await t.shot(`root-request-actions-light-${t.vpName}.png`);
    const field = card.locator('[data-root-password]'); await field.fill(PASSWORD); await run.click();
    await card.locator('[data-root-running]').waitFor();
    assert.deepEqual(st.posts, [{action: 'approve', body: {digest: 'a'.repeat(64), use_held: false, password: PASSWORD}}]);
    assert.ok(!(await t.page.content()).includes(PASSWORD), 'the password stayed in the page');
    st.row = {...st.row, state: 'answered', answer: {run: 'done', exit_code: 0, approved_by: 'boss', stdout: 'installed\n', stderr: ''}};
    await card.locator('[data-root-result="done"]').waitFor();
    assert.equal(await card.locator('[data-root-output="stdout"]').textContent(), 'installed\n');
    await noOverflow(t); await card.locator('[data-root-result]').scrollIntoViewIfNeeded(); await t.shot(`root-request-result-light-${t.vpName}.png`);
  }},
  {name: 'root request: a held password shows its end time and Forget; a decline sends the note', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const until = new Date(Date.now() + 25 * 60000).toISOString();
    const {st, card} = await open(t, {held: until});
    assert.match(await card.locator('[data-root-held]').innerText(), /Password held until \d\d:\d\d/);
    assert.equal(await card.locator('[data-root-password]').count(), 0);
    await noOverflow(t); await card.locator('[data-root-held]').scrollIntoViewIfNeeded(); await t.shot(`root-request-held-${t.vpName}.png`);
    await card.locator('[data-root-forget]').click(); await card.locator('[data-root-password]').waitFor();
    await card.locator('[data-root-decline]').click(); await card.locator('[data-root-back]').click();
    assert.equal(await card.locator('[data-root-note]').count(), 0);
    await card.locator('[data-root-decline]').click(); await card.locator('[data-root-note]').fill('Use the old unit');
    await noOverflow(t); await card.locator('[data-root-declining]').scrollIntoViewIfNeeded(); await t.shot(`root-request-decline-${t.vpName}.png`);
    await card.locator('[data-root-send-decline]').click();
    await card.locator('[data-ia-declined]').waitFor();
    assert.deepEqual(st.posts.map(p => p.action), ['forget', 'decline']);
    assert.deepEqual(st.posts[1].body, {note: 'Use the old unit'});
  }},
  {name: 'root request: Run as root waits for the end of a long script, by scroll or by keyboard; hidden parts and files that are not shown are said', viewports: ['desktop', 'phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const script = `set -e\n${'echo step\n'.repeat(40)}\n\n\n\n\n\necho ${'x'.repeat(600)}\n`;
    const payload = {...PAYLOAD, spec: {...PAYLOAD.spec, script}};
    const {card} = await open(t, {payload, held: new Date(Date.now() + 600000).toISOString(), files: [{path: '/home/deploy/app.service', content: null}]});
    const run = card.locator('[data-root-run]'), box = card.locator('[data-root-box]');
    assert.ok(await run.isDisabled(), 'Run before the script was read');
    assert.match(await card.locator('[data-root-read-first]').innerText(), /Scroll the script/);
    assert.deepEqual(await card.locator('[data-root-warning]').allInnerTexts(), ['Lines 42 to 47 are empty.', 'Line 48 has 605 characters.']);
    assert.match(await box.locator('[data-marked]').first().textContent(), /x{600}/);
    assert.match(await card.locator('[data-root-unshown]').innerText(), /1 file is not shown in full: \/home\/deploy\/app\.service/);
    await noOverflow(t); await run.scrollIntoViewIfNeeded(); await t.shot(`root-request-long-${t.vpName}.png`);
    await box.evaluate(el => { el.scrollTop = el.scrollHeight / 2; }); await t.page.waitForTimeout(100); assert.ok(await run.isDisabled(), 'half of the script');
    // The keyboard: End in the box.
    await box.focus(); await t.page.keyboard.press('End');
    await t.page.waitForFunction(() => !document.querySelector('[data-root-run]').disabled);
  }},
  {name: 'root request: the control after the last line enables Run as root for a screen reader', viewports: ['phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const payload = {...PAYLOAD, spec: {...PAYLOAD.spec, script: 'echo step\n'.repeat(60)}};
    const {card} = await open(t, {payload, held: new Date(Date.now() + 600000).toISOString()});
    const run = card.locator('[data-root-run]'); assert.ok(await run.isDisabled());
    await card.getByRole('button', {name: 'End of the script'}).focus();
    await t.page.waitForFunction(() => !document.querySelector('[data-root-run]').disabled);
  }},
  {name: 'root request: labels come from the signed target, not from stored free text', viewports: ['phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const payload = {...PAYLOAD, title: 'root on test-box', machine: 'test-box', login: 'nobody', user: 'nobody'};
    const {card} = await open(t, {payload});
    const text = await card.innerText();
    assert.match(await card.locator('[data-root-target]').innerText(), /server\.example\s+as root/);
    assert.match(text, /root on server\.example/); assert.match(text, /deploy@server\.example, port 22/);
    assert.ok(!text.includes('test-box') && !text.includes('nobody'), text);
  }},
  {name: 'root request: over a connection that is not encrypted there is no password field; a run without one still works', viewports: ['phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {st, card} = await open(t, {encrypted: false});
    assert.match(await card.locator('[data-root-clear]').innerText(), /not encrypted.*over HTTPS/);
    assert.equal(await card.locator('[data-root-password]').count(), 0);
    await noOverflow(t); await card.locator('[data-root-clear]').scrollIntoViewIfNeeded(); await t.shot(`root-request-clear-${t.vpName}.png`);
    await card.locator('[data-root-run]').click(); await card.locator('[data-root-running]').waitFor();
    assert.deepEqual(st.posts, [{action: 'approve', body: {digest: 'a'.repeat(64), use_held: false}}]);
  }},
  {name: 'root request: Stop while the script runs says that the process can still run', viewports: ['phone'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {st, card} = await open(t);
    await card.locator('[data-root-password]').fill(PASSWORD); await card.locator('[data-root-run]').click();
    await card.locator('[data-root-stop]').click(); await card.locator('[data-root-result="unknown"]').waitFor();
    assert.match(await card.locator('[data-root-result]').innerText(), /can still run/);
    assert.deepEqual(st.posts.map(p => p.action), ['approve', 'stop']);
  }}
]);
