// Opt in on a fresh scratch.sh SERVE_ONLY=1 stack (never a live host):
// SCRATCH_FIXTURES=1 ALLOW_WRITES=1 BASE_URL=http://127.0.0.1:18471/ SUITES=readme SHOT_DIR=/arboretum/shots npm run test:browser
const http = require('node:http');
const {suite, assert, BASE, VIEWPORTS, getJson} = require('../lib.cjs');
const {call, send, conv, composer} = require('./orchestrator.cjs').helpers;

async function write(path, body, method = 'POST') {
  const r = await call(method, path, body);
  assert.ok(r.status >= 200 && r.status < 300, `${path}: ${JSON.stringify(r.body)}`);
  return r.body;
}

// Let the real controller run both board tools against the demo project.
async function fixture(server, project, blocked, cleanup) {
  const title = 'Limit upload bandwidth during business hours';
  const replies = [
    ['board_comment', {card_id: blocked, text: 'The security team will confirm the rotation window on Friday.'}],
    'I added the rotation window to the card.',
    ['board_create_card', {title, priority: 2, goal: 'Keep the office connection responsive during uploads.'}],
    `I added **${title}** as a draft with the \`proposal\` label.\n\nThe current upload schedule stays in place until you approve the change.`
  ];
  server.on('request', (req, res) => {
    req.resume();
    const reply = req.method === 'POST' ? replies.shift() : null;
    const message = Array.isArray(reply) ? {tool_calls: [{id: reply[0], type: 'function',
      function: {name: reply[0], arguments: JSON.stringify(reply[1])}}]} : {content: reply};
    res.setHeader('Content-Type', 'application/json');
    res.end(JSON.stringify({choices: [{message}]}));
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const model = 'local-planner';
  const provider = await write('/providers', {name: 'Local planner', kind: 'local', model, protocol: 'openai',
    endpoint: `http://127.0.0.1:${server.address().port}`, auth: {type: 'none'}});
  cleanup.push(`/providers/${provider.id}`);
  await write('/model-routes', {key: 'orchestrator', project_id: null, primary: {provider_id: provider.id, model}, fallbacks: []});
  cleanup.push('/model-routes/orchestrator');
  await write('/chat', {project_id: project, input: 'Note the rotation window on the blocked card.', record_session: true});
  return title;
}

module.exports = suite('readme', [{
  name: 'WRITE README screenshots on the scratch controller', writes: true, boardMode: 'kanban', reducedMotion: true,
  fn: async t => {
    assert.equal(process.env.SCRATCH_FIXTURES, '1');
    assert.ok(process.env.SHOT_DIR);
    assert.equal(new URL(BASE).hostname, '127.0.0.1');
    assert.ok(t.data.directory.startsWith('/arboretum/') && t.data.directory.endsWith('/fs/checkout'));
    assert.deepEqual(await getJson(BASE + 'api/providers'), []);
    assert.deepEqual(await getJson(BASE + 'api/model-routes'), []);
    const project = (await write('/projects', {name: 'Backup service'})).id;
    const settings = plan_mode => write(`/projects/${project}/settings`, {auto_dispatch: false, auto_triage: false, plan_mode}, 'PATCH');
    await settings(false);
    for (const [position, status] of ['triage', 'draft', 'ready', 'running', 'blocked', 'review', 'done'].entries()) {
      await write(`/projects/${project}/sections`, {name: status[0].toUpperCase() + status.slice(1), status, position});
    }
    const card = async (title, priority, body = '') => (await write(`/projects/${project}/cards`, {title, priority, body})).id;
    const ready = id => write(`/cards/${id}/ready`);
    await ready(await card('Alert when a nightly backup is late', 3));
    await write('/tick', {project_id: project, external_worker: true});
    for (const title of ['Compress database dumps before upload', 'Run a monthly restore test automatically']) {
      await write('/cards/triage', {project_id: project, title, priority: 1, body: ''});
    }
    await card('Send a weekly storage report', 1);
    await card('Keep the last 30 daily snapshots', 2);
    const checks = 'Verify snapshot checksums after upload';
    const verify = await card(checks, 3, 'Compare the remote checksum with the local snapshot before cleanup.');
    await ready(verify);
    await write(`/cards/${verify}/contract`, {checks: ['cargo test -p backup', 'cargo clippy']});
    await ready(await card('Create the backup bucket and lifecycle rules', 2));
    await ready(await card('Add a disk space check before each run', 1));
    const history = 'Rotate the backup encryption key';
    const blocked = await card(history, 2);
    await ready(blocked);
    await write(`/cards/${blocked}/block`, {kind: 'needs_input', reason: 'Confirm the key rotation window with the security team.'});
    const server = http.createServer();
    const cleanup = [];
    try {
      const title = await fixture(server, project, blocked, cleanup);
      const {page} = t;
      const capture = async name => {
        await page.mouse.move(0, 0);
        await page.waitForLoadState('networkidle');
        await page.evaluate(() => document.fonts.ready);
        await page.locator('.brand img').evaluate(img => img.decode());
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
        assert.equal(await page.locator('.brand img').isVisible(), name !== 'mobile-board');
        await t.shot(name + '.png');
      };
      const desktop = {width: 1640, height: 920};
      await page.setViewportSize(desktop);
      await t.open({project});
      await capture('board');
      await page.setViewportSize(VIEWPORTS.phone);
      await page.getByRole('button', {name: 'Open navigation'}).waitFor();
      await capture('mobile-board');
      await page.setViewportSize(desktop);
      for (const [name, tab] of [[checks, /^Checks/], [history, /^Activity/]]) {
        await page.locator('.k-card').filter({hasText: name}).click();
        await page.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: tab}).click();
        await page.locator('.k-card[aria-current=true]').evaluate(el => el.scrollIntoView({inline: 'center', block: 'nearest'}));
        if (name === checks) {
          await page.getByRole('list', {name: 'Required checks'}).locator('.not_run').nth(1).waitFor();
          await capture('card-checks');
        } else {
          await page.locator('.ev code').filter({hasText: 'comment'}).first().waitFor({timeout: 5000});
          await capture('card-history');
        }
        await page.keyboard.press('Escape');
      }
      await t.go('settings');
      await page.locator('.cc-nav').getByRole('button', {name: 'Agents', exact: true}).click();
      await page.getByRole('list', {name: 'Global agents'}).locator('[data-agent=planner]').waitFor();
      await page.locator('#mr-h').evaluate(el => el.scrollIntoView({block: 'start'}));
      await capture('agents');
      await settings(true);
      await page.setViewportSize(VIEWPORTS.desktop);
      await t.go('chat');
      await composer(t).waitFor();
      await send(t, 'Propose a limit on backup uploads during business hours. Large uploads slow down the office connection.');
      await conv(t).getByText(title, {exact: true}).first().waitFor({timeout: 8000});
      const cards = await getJson(`${BASE}api/projects/${project}/cards`);
      assert.ok(cards.some(c => c.title === title && c.status === 'draft' && c.labels.includes('proposal')));
      await capture('orchestrator-chat');
    } finally {
      server.close();
      for (const path of cleanup.reverse()) await write(path, null, 'DELETE');
    }
  }
}]);
