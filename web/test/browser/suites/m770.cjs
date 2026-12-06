// M770: the Workstations view (Ops) and the managed_shell terminal footer in tool rows. GET /api/workstations and the reset and snapshot
// writes are mocked with page.route, so the read-only pass writes nothing to the controller. The chat test uses a recorded session from the
// fakeChat helper (suites/orchestrator.cjs).
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm770');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {conv, chatOpen, noOverflow} = H;

const GiB = 1024 ** 3, MiB = 1024 ** 2;
const WS = P => ({workstations: [
  {project: P, agent: 'builder', home_bytes: 2 * GiB, overlay_bytes: 1 * GiB, quota_bytes: 10 * GiB, overlay_available: true, terminals: [
    {session: 'ses-m770a', name: 'default', cwd: 'crates/harness', env_count: 2, venv: '.venv', last_command: 'cargo test -p harness', exit_code: 0,
      recent_commands: ['cd crates/harness', 'export RUST_LOG=debug', 'cargo test -p harness']},
    {session: 'ses-m770a', name: 'web', cwd: 'web', env_count: 0, venv: '', last_command: 'npm run build', exit_code: 1, recent_commands: []}
  ]},
  {project: P, agent: 'reviewer', home_bytes: 6 * GiB, overlay_bytes: 2.5 * GiB, quota_bytes: 10 * GiB, overlay_available: true, terminals: []},
  {project: P, agent: 'tester', home_bytes: 9 * GiB, overlay_bytes: 700 * MiB, quota_bytes: 10 * GiB, overlay_available: false, terminals: [
    {session: '', name: 'default', cwd: '/home/agent/a-very-long-folder-name-that-must-wrap-on-a-phone-screen/and/more/levels/below/it', env_count: null, venv: '', last_command: '', exit_code: null, recent_commands: []}
  ]}
]});
const VIEWER = {required: true, env_forced: false, has_users: true, principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}};
const card = (t, agent) => t.page.locator(`[data-workstation="${agent}"]`);

async function mockList(t, answer) {
  const gets = [];
  await fake(t.page).route(['GET /api/workstations'], r => { gets.push(r.request().url()); return typeof answer === 'function' ? answer(r) : json(r, answer); }, {url: /\/api\/workstations\?project=/});
  return gets;
}
async function openView(t) { await t.open({view: 'workstations'}); await t.page.getByRole('heading', {name: 'Agent workstations'}).waitFor(); }

module.exports = suite('m770', [
  {name: 'm770 list: cards, quota tones, sizes, fallback badge, terminals and recent commands', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const gets = await mockList(t, WS(t.data.projectId));
    await openView(t);
    await card(t, 'tester').waitFor();
    assert.ok(gets[0].endsWith(`/api/workstations?project=${encodeURIComponent(t.data.projectId)}`), gets[0]);
    assert.deepEqual(await t.page.locator('[data-workstation]').evaluateAll(es => es.map(e => e.dataset.workstation)), ['builder', 'reviewer', 'tester']);
    assert.equal(await t.page.locator('#ws-h .count').innerText(), '3');
    // Quota: home + overlay against the quota; ok below 80, warn at 80 or more, bad at 95 or more.
    const tones = await t.page.locator('[data-quota-tone]').evaluateAll(es => es.map(e => e.dataset.quotaTone));
    assert.deepEqual(tones, ['ok', 'warn', 'bad']);
    assert.match(await card(t, 'builder').locator('.ws-quota').innerText(), /3\.00 GiB of 10\.0 GiB · 30%/);
    assert.equal(await card(t, 'builder').locator('[data-ws-home]').innerText(), '2.00 GiB');
    assert.equal(await card(t, 'builder').locator('[data-ws-overlay]').innerText(), '1.00 GiB');
    assert.equal(await card(t, 'reviewer').locator('[data-quota-pct]').innerText(), '85%');
    assert.equal(await card(t, 'tester').locator('[data-quota-pct]').innerText(), '97%');
    assert.equal(await card(t, 'tester').getByRole('meter').getAttribute('aria-valuetext'), '9.68 GiB of 10.0 GiB, 97%');
    assert.equal(await card(t, 'builder').locator('[data-quota-warning]').count(), 0);
    assert.match(await card(t, 'tester').locator('[data-quota-warning]').innerText(), /almost full/);
    // The fallback badge and its popup note only where overlay_available is false.
    assert.equal(await t.page.locator('[data-ws-fallback]').count(), 1);
    assert.equal(await card(t, 'tester').locator('[data-ws-fallback]').innerText(), 'Overlay unavailable: sandbox fallback');
    await card(t, 'tester').getByRole('button', {name: 'About the sandbox fallback'}).waitFor();
    // Terminals.
    const b = card(t, 'builder');
    assert.deepEqual(await b.locator('[data-terminal]').evaluateAll(es => es.map(e => e.dataset.terminal)), ['default', 'web']);
    const def = b.locator('[data-terminal=default]');
    assert.match(await def.innerText(), /crates\/harness/); assert.equal(await def.locator('[data-ws-env]').innerText(), '2 changes');
    assert.match(await def.innerText(), /\.venv/); assert.equal(await def.locator('[data-ws-last]').innerText(), 'cargo test -p harness');
    assert.equal(await def.locator('[data-exit]').getAttribute('data-tone'), 'ok');
    assert.equal(await b.locator('[data-terminal=web] [data-exit]').getAttribute('data-tone'), 'bad');
    assert.equal(await b.locator('[data-terminal=web] [data-ws-env]').innerText(), 'no changes');
    assert.equal(await b.locator('[data-terminal=web] .ws-recent').count(), 0, 'no disclosure without recent commands');
    const recent = def.locator('details.ws-recent');
    assert.equal(await recent.getAttribute('open'), null);
    await recent.locator('summary').click();
    assert.deepEqual(await recent.locator('ol li').allInnerTexts(), ['cd crates/harness', 'export RUST_LOG=debug', 'cargo test -p harness']);
    // Unknown stays unknown.
    const tt = card(t, 'tester').locator('[data-terminal=default]');
    assert.equal(await tt.locator('[data-ws-env]').innerText(), 'unknown'); assert.match(await tt.innerText(), /no exit status/); assert.match(await tt.innerText(), /no session/);
    await noOverflow(t); await t.shot(`m770-list-${t.vpName}.png`);
    // The session link opens the Sessions view on that session.
    await def.locator('[data-ws-session]').click();
    await t.page.waitForFunction(() => new URLSearchParams(location.search).get('view') === 'sessions');
  }},
  {name: 'm770 reset: part select, explanation, two-step confirm by keyboard, POST body; snapshot shows the id; a refused reset shows the error', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId, posts = [];
    await mockList(t, WS(P));
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/reset', 'POST /api/workstations/{project}/{agent}/snapshot'], r => {
      const u = new URL(r.request().url()), body = r.request().postData();
      posts.push({method: r.request().method(), path: u.pathname, body: body ? JSON.parse(body) : null});
      if (u.pathname.endsWith('/snapshot')) return json(r, {id: 'snap-m770-0001'});
      if (posts.filter(p => p.path.endsWith('/reset')).length > 1) return json(r, {error: 'workstation is in use by a running command'}, 409);
      return json(r, {});
    }, {url: /\/api\/workstations\/[^/?]+\/[^/?]+\/(reset|snapshot)$/});
    await openView(t);
    const b = card(t, 'builder'), sel = b.getByLabel('Part to reset');
    assert.deepEqual(await sel.locator('option').allInnerTexts(), ['Overlay', 'Home', 'Everything']);
    assert.match(await b.locator('[data-ws-lost]').innerText(), /\/usr\/local and \/opt[\s\S]*cannot be undone/);
    await sel.focus(); await sel.selectOption('home');
    assert.match(await b.locator('[data-ws-lost]').innerText(), /agent home/);
    const reset = b.getByRole('button', {name: 'Reset home'});
    await reset.focus(); await t.page.keyboard.press('Enter');
    await b.getByRole('button', {name: 'Confirm reset home'}).waitFor();
    assert.equal(posts.length, 0, 'the first press must only arm the reset');
    await t.page.keyboard.press('Enter');
    await b.locator('[data-ws-done]').waitFor();
    assert.deepEqual(posts[0], {method: 'POST', path: `/api/workstations/${P}/builder/reset`, body: {part: 'home'}});
    assert.match(await b.locator('[data-ws-done]').innerText(), /Home of builder reset/);
    // Everything, refused by the controller: the text shows in the row.
    await sel.selectOption('all');
    await b.getByRole('button', {name: 'Reset everything'}).click(); await b.getByRole('button', {name: 'Confirm reset everything'}).click();
    await b.locator('[data-row-error]').waitFor();
    assert.deepEqual(posts[1].body, {part: 'all'});
    assert.match(await b.locator('[data-row-error]').innerText(), /Reset failed: .*in use by a running command/);
    // Snapshot.
    await b.getByRole('button', {name: 'Take snapshot'}).click();
    await b.locator('[data-ws-snapshot]').waitFor();
    assert.equal(posts[2].path, `/api/workstations/${P}/builder/snapshot`); assert.equal(posts[2].method, 'POST');
    assert.match(await b.locator('[data-ws-snapshot]').innerText(), /Snapshot taken: snap-m770-0001/);
    assert.equal(await b.locator('[data-row-error]').count(), 0, 'a new action clears the old error');
    await noOverflow(t); await t.shot(`m770-actions-${t.vpName}.png`);
  }},
  {name: 'm770 fallback and prune (OP-15, OP-16, OP-6): without the overlay only Home resets; Prune caches confirms and posts', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const P = t.data.projectId, posts = [];
    await mockList(t, WS(P));
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/prune', 'POST /api/workstations/{project}/{agent}/snapshot'], r => {
      const u = new URL(r.request().url()); posts.push(u.pathname);
      return u.pathname.endsWith('/snapshot') ? json(r, {id: 'ws-m770-snap'}) : json(r, {});
    }, {url: /\/api\/workstations\/[^/?]+\/[^/?]+\/(prune|snapshot)$/});
    await openView(t);
    const tc = card(t, 'tester'), sel = tc.getByLabel('Part to reset');
    assert.equal(await sel.inputValue(), 'home', 'the fallback workstation defaults to Home');
    assert.deepEqual(await sel.locator('option').evaluateAll(es => es.map(e => [e.value, e.disabled])), [['overlay', true], ['home', false], ['all', true]]);
    await tc.getByRole('button', {name: 'Reset home'}).waitFor();
    assert.equal(await card(t, 'builder').getByLabel('Part to reset').inputValue(), 'overlay');
    assert.match(await tc.locator('[data-quota-warning]').innerText(), /Prune caches/);
    const lost = await tc.locator('[data-ws-lost]').innerText();
    assert.match(lost, /cannot be undone/);
    // Prune: two steps.
    await tc.getByRole('button', {name: 'Prune caches'}).click();
    assert.equal(posts.length, 0, 'the first press must only arm the prune');
    await tc.getByRole('button', {name: 'Confirm prune caches'}).click();
    await tc.locator('[data-ws-done]').waitFor();
    assert.deepEqual(posts, [`/api/workstations/${P}/tester/prune`]);
    assert.match(await tc.locator('[data-ws-done]').innerText(), /Caches of tester removed/);
    await tc.getByRole('button', {name: 'Take snapshot'}).click(); await tc.locator('[data-ws-snapshot]').waitFor();
    assert.match(await tc.locator('[data-ws-snapshot]').innerText(), /Snapshot taken: ws-m770-snap/);
    await noOverflow(t); await t.shot(`m770-prune-${t.vpName}.png`);
  }},
  {name: 'm770 snapshot restore lists metadata, confirms what it replaces, and shows a busy refusal', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const project = t.data.projectId, posts = [], id = 'ws-d44f0c1f-65f5-45e9-9e41-dfd44b9553d8';
    await mockList(t, WS(project));
    await fake(t.page).route(['GET /api/workstations/{project}/{agent}/snapshots'], r => json(r, {
      snapshots: r.params.agent === 'builder' ? [{id, created_at: '2026-12-01T08:00:00Z', size_bytes: 10240, scope: 'home_and_overlay'}] : []
    }));
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/snapshots/restore'], r => {
      posts.push({agent: r.params.agent, body: r.request().postDataJSON()});
      return posts.length === 1 ? json(r, {error: 'The workstation is in use.'}, 409) : json(r, {id});
    });
    await openView(t);
    await card(t, 'reviewer').getByRole('button', {name: 'View snapshots'}).click();
    await card(t, 'reviewer').getByText('No snapshots for this workstation.').waitFor();
    const b = card(t, 'builder');
    await b.getByRole('button', {name: 'View snapshots'}).click();
    const row = b.locator('[data-ws-snapshot-row]');
    await row.waitFor();
    assert.match(await row.innerText(), /10\.0 KiB[\s\S]*Home and overlay/);
    assert.equal(await row.locator('time').getAttribute('datetime'), '2026-12-01T08:00:00Z');
    await row.getByRole('button', {name: 'Restore snapshot'}).click();
    const confirm = row.getByRole('button', {name: 'Confirm: replace home and overlay'});
    await confirm.waitFor();
    assert.deepEqual(posts, []);
    await confirm.click();
    await b.locator('[data-row-error]').waitFor();
    assert.match(await b.locator('[data-row-error]').innerText(), /workstation is in use/);
    assert.equal(posts[0].agent, 'builder');
    assert.equal(posts[0].body.id, id);
    assert.match(posts[0].body.request_id, /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/);
    await row.getByRole('button', {name: 'Restore snapshot'}).click();
    await confirm.click();
    await b.getByText(`Snapshot restored: ${id}`).waitFor();
    assert.notEqual(posts[0].body.request_id, posts[1].body.request_id);
    await noOverflow(t);
  }},
  {name: 'm770 viewer: reset and snapshot are disabled with the role reason, the list still reads', needs: ['project'], noWaitRows: true, fn: async t => {
    const {roles} = require('../../fixtures/controller-route-hints.json');
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {...VIEWER, route_hints: roles.viewer.hints}));
    await mockList(t, WS(t.data.projectId));
    await fake(t.page).route(['POST /api/workstations/{project}/{agent}/reset', 'POST /api/workstations/{project}/{agent}/snapshot'], () => { throw new Error('a viewer sent a workstation write'); });
    await openView(t);
    const b = card(t, 'builder');
    assert.ok(await b.getByRole('button', {name: 'Reset overlay'}).isDisabled());
    assert.ok(await b.getByRole('button', {name: 'Take snapshot'}).isDisabled());
    assert.ok(await b.getByLabel('Part to reset').isDisabled());
    assert.deepEqual(await b.locator('[data-role-need]').evaluateAll(es => es.map(e => e.dataset.roleNeed)), ['admin', 'admin', 'admin', 'admin']);
    assert.ok(await b.getByRole('button', {name: 'Prune caches'}).isDisabled());
    assert.ok(await b.getByRole('button', {name: 'View snapshots', exact: true}).isDisabled());
    await b.getByRole('button', {name: 'About why reset is disabled'}).waitFor();
    assert.match(await b.locator('[data-role-need]').first().textContent(), /Needs the admin role/);
    assert.equal(await t.page.locator('[data-workstation]').count(), 3);
  }},
  {name: 'm770 states: empty, 404 and a failed read with Retry', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    let mode = 'empty';
    await mockList(t, r => mode === 'empty' ? json(r, {workstations: []}) : mode === '404' ? json(r, {error: 'not found'}, 404) : mode === '500' ? json(r, {error: 'state store is locked'}, 500) : json(r, WS(t.data.projectId)));
    await openView(t);
    await t.page.locator('[data-ws-empty]').waitFor();
    assert.match(await t.page.locator('[data-ws-empty]').innerText(), /No agent has used a workstation in this project yet\./);
    mode = '404'; await t.page.getByRole('button', {name: 'Refresh'}).click();
    const absent = t.page.locator('[data-ws-absent]'); await absent.waitFor();
    assert.equal(await absent.innerText(), 'This controller has no workstations endpoint (404).'); assert.equal(await absent.getAttribute('role'), 'status');
    await t.shot(`m770-404-${t.vpName}.png`);
    mode = '500'; await t.page.getByRole('button', {name: 'Refresh'}).click();
    const err = t.page.locator('[data-ws-error]'); await err.waitFor();
    assert.equal(await err.getAttribute('role'), 'alert'); assert.match(await err.innerText(), /state store is locked/);
    mode = 'ok'; await err.getByRole('button', {name: 'Retry'}).click();
    await card(t, 'builder').waitFor(); await noOverflow(t);
  }},
  {name: 'm770 chat: a managed_shell row shows the footer as chips, removes it from the output and keeps Raw exact; a malformed footer stays', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const at = new Date(Date.now() - 60000).toISOString();
    const foot = '[terminal default \u00b7 cwd crates/harness \u00b7 env +2 \u00b7 venv .venv \u00b7 exit 0]';
    const out = `exit 0 applied [] denied []\ntest result: ok. 12 passed\n${foot}`;
    const bad = 'exit 0 applied [] denied []\nhello\n[terminal default \u00b7 colour red]';
    const entries = [{at, role: 'user', text: 'run the tests'},
      {at, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'cargo test -p harness'}, output: out})},
      {at, role: 'tool', text: JSON.stringify({name: 'managed_shell', arguments: {command: 'echo hello'}, output: bad})},
      {at, role: 'assistant', text: 'All green.'}];
    H.fakeChat(t, {sessions: [H.SESS('ses-m770', 'Shell chat')], transcript: {'ses-m770': entries}});
    await chatOpen(t); await H.pick(t, 'Record in session', /Shell chat/);
    const rows = conv(t).locator('[data-tool-call=managed_shell]'); await rows.nth(1).waitFor();
    const r0 = rows.nth(0), chips = r0.locator('summary [data-shell-footer] [data-foot]');
    assert.deepEqual(await chips.allInnerTexts(), ['default', 'crates/harness', 'env +2', 'venv .venv', 'exit 0']);
    assert.equal(await r0.locator('[data-foot=exit]').getAttribute('data-tone'), 'ok');
    assert.match(await r0.locator('summary').getAttribute('aria-label'), /Terminal default, Working folder crates\/harness, 2 environment changes/);
    await r0.scrollIntoViewIfNeeded(); await t.shot(`m770-chip-${t.vpName}.png`);
    await r0.locator('summary').focus(); await t.page.keyboard.press('Enter');
    const term = r0.locator('pre.tc-term'); await term.waitFor();
    assert.equal(await term.innerText(), 'test result: ok. 12 passed'); assert.doesNotMatch(await r0.locator('.tc-b').innerText(), /\[terminal default/);
    await r0.locator('[data-raw-toggle]').click();
    assert.equal(await r0.locator('[data-raw-output]').innerText(), out, 'Raw keeps the footer');
    // A malformed footer is not parsed: no chips, the line stays in the output.
    const r1 = rows.nth(1);
    assert.equal(await r1.locator('[data-shell-footer]').count(), 0);
    await r1.locator('summary').click(); assert.match(await r1.locator('pre.tc-term').innerText(), /\[terminal default · colour red\]$/);
    await noOverflow(t); await t.page.evaluate(() => document.querySelector('.chat')?.scrollIntoView({block: 'start'})); await t.shot(`m770-chat-${t.vpName}.png`);
  }},
  {name: 'm770 keyboard and navigation: the rail by arrows, the palette entry and ?view=workstations; 360px has no sideways overflow', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    await mockList(t, WS(t.data.projectId));
    // Address.
    await t.open({query: '&view=workstations'}); await t.page.getByRole('heading', {name: 'Agent workstations'}).waitFor();
    assert.equal(await t.page.locator('#view-workstations').getAttribute('aria-current'), 'page');
    // Palette.
    await t.open({view: 'board'}); await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
    await t.page.keyboard.type('Workstations'); await t.page.keyboard.press('Enter');
    await t.page.getByRole('heading', {name: 'Agent workstations'}).waitFor();
    // Rail: from Sessions, one Down arrow reaches Workstations (Ops order: Sessions, Workstations, Stats, Control Center).
    await t.go('sessions'); await t.openRail();
    await t.page.locator('#view-sessions').focus(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('ArrowDown');
    assert.equal(await t.page.evaluate(() => document.activeElement.id), 'view-workstations');
    await t.page.keyboard.press('Enter'); await t.page.getByRole('heading', {name: 'Agent workstations'}).waitFor();
    assert.equal(new URL(t.page.url()).searchParams.get('view'), 'workstations');
    // Tab through the first card: Refresh, the terminal session link, the recent commands, the part select, Reset, Snapshot, all with a visible focus.
    await card(t, 'builder').waitFor(); await t.page.getByRole('button', {name: 'Refresh'}).focus();
    assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'Refresh');
    const seen = [];
    for (let i = 0; i < 8; i++) {
      await t.page.keyboard.press('Tab');
      const f = await t.page.evaluate(() => { const e = document.activeElement; return {tag: e.tagName, text: (e.getAttribute('aria-label') || e.textContent || '').trim().slice(0, 40), outline: getComputedStyle(e).outlineStyle}; });
      seen.push(f.text);
      assert.notEqual(f.outline, 'none', `no visible focus on ${f.tag} ${f.text} after ${seen.slice(0, -1).join(' | ')}`);
    }
    for (const want of [/Open session ses-m770a/, /Recent commands/, /^Overlay|Home|Everything/, /^Reset overlay$/, /^Take snapshot$/]) assert.ok(seen.some(s => want.test(s)), `Tab did not reach ${want}: ${seen.join(' | ')}`);
    await noOverflow(t);
  }}
]);
