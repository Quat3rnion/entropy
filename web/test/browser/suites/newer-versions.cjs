// A save never overwrites a version that the user did not see (agents, memory), a skill is approved from its exact text, a new password has a
// minimum length, a slowed sign-in keeps the form, and the text next to tool calls is assistant text. The answers are mocked, so the read-only
// pass writes nothing. The WRITE test uses a scratch controller; it creates the first owner when there is none.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow, cc, panel, conv, chatOpen} = H;
const fake = t => controller(t.page, 'newer-versions');

const at = '2026-12-01T10:00:00Z', later = '2026-12-02T10:00:00.123456789Z', TYPED = 'typed-sentinel';
const spec = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
const OLD_MODEL = {route: 'old'}, NEW_MODEL = {route: 'new'};
const signedIn = role => ({required: true, env_forced: false, has_users: true, principal: role && {id: role, name: role, role}});
const auth = (t, role) => fake(t).route(['GET /api/auth/state'], r => json(r, signedIn(role)));
const accept = t => t.page.once('dialog', d => d.accept());
const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
const conflict = scope => scope.locator('[data-edit-conflict]');

// ---- agents: the revision changes with each stored write, as in the controller; the answer to a PATCH has none.
async function agents(t, scope) {
  const P = t.data.projectId, st = {writes: [], n: 1, row: {name: 'auditor', soul_md: 'Old soul.', system_prompt: 'Old prompt.', model: '', tool_allow: ['read'], planner_model: OLD_MODEL, scope: scope === 'global' ? 'global' : {project: P}}};
  const rows = () => (st.row ? [{...st.row, revision: `rev-${st.n}`}] : []);
  await auth(t, 'admin');
  H.fakeAgents(t);
  await fake(t).route(['GET /api/agents/definitions/global'], r => json(r, scope === 'global' ? rows() : []));
  await fake(t).route(['GET /api/projects/{project}/agents'], r => json(r, scope === 'global' ? [] : rows()));
  await fake(t).route(['PATCH /api/agents/definitions', 'PATCH /api/projects/{project}/agents'], r => {
    const {before_revision, ...body} = r.request().postDataJSON(); st.writes.push({before_revision, ...body});
    if (!st.row) return json(r, {error: 'No named agent is stored in this exact scope.'}, 404);
    if (before_revision !== undefined && before_revision !== `rev-${st.n}`) return json(r, {error: 'The agent changed after it was read. Read it again before you save.'}, 409);
    st.row = body; st.n++; return json(r, body);
  });
  st.other = change => { Object.assign(st.row, change); st.n++; };
  await cc(t, 'Agents');
  await panel(t).getByRole('button', {name: `Edit ${scope} agent auditor`}).click();
  st.dialog = t.page.getByRole('dialog', {name: `Edit ${scope} agent auditor`});
  st.save = () => st.dialog.getByRole('button', {name: 'Save changes to definition'}).click();
  return st;
}

// ---- memory
const MEM = {id: 'mem-1', title: 'Deploys on Tuesday', body: 'Old body.', kind: 'fact', scope: {type: 'global'}, tags: ['deploy'], source: '', evidence: [], salience: 0.5, confidence: 0.6, status: 'active', superseded_by: null, pinned: false, access_count: 2, created_at: at, updated_at: at, last_accessed: null};
async function memory(t, over = {}) {
  const st = {entry: {...MEM, ...over}, writes: []}, F = fake(t), gone = r => json(r, {error: 'no memory mem-1'}, 404);
  await F.route(['GET /api/memory/graph'], r => json(r, {nodes: st.entry ? [st.entry] : [], edges: []}));
  await F.json('GET /api/memory/stats', {total: 1, active: 1, retracted: 0, superseded: 0, links: 0, by_kind: {}, by_scope: {}});
  await F.route(['GET /api/memory/explain/{id}'], r => st.entry ? json(r, {entry: st.entry, incoming: [], outgoing: [], supersession: []}) : gone(r));
  await F.route(['GET /api/memory/entries/{id}'], r => st.entry ? json(r, st.entry) : gone(r));
  await F.route(['POST /api/memory/entries/{id}/retract'], r => { st.writes.push({retract: true}); st.entry = {...st.entry, status: 'retracted'}; return json(r, {id: 'mem-1', retracted: true}); });
  await F.route(['PUT /api/memory/entries/{id}'], r => {
    const {expected_updated_at, ...body} = r.request().postDataJSON(); st.writes.push({expected_updated_at, ...body});
    if (expected_updated_at !== undefined) {
      if (!st.entry) return gone(r);
      if (expected_updated_at !== st.entry.updated_at) return json(r, {error: 'memory mem-1 changed after it was read'}, 409);
    }
    st.entry = {...body, updated_at: '2026-12-03T10:00:00Z'}; return json(r, st.entry);
  });
  await t.open({view: 'memory'});
  if (st.entry.status !== 'active') {
    const more = t.page.locator('[data-memory-more]'); if (await more.count()) await more.click();
    await t.page.getByRole('group', {name: 'Status'}).getByRole('button', {name: 'All', exact: true}).click();
  }
  await t.page.getByRole('group', {name: 'Display'}).getByRole('button', {name: 'List'}).click();
  await t.page.locator('[data-entry="mem-1"]').click();
  st.detail = t.page.locator('[data-detail]'); await st.detail.locator('[data-body]').waitFor();
  st.edit = async () => { await st.detail.getByRole('button', {name: 'Edit', exact: true}).click(); st.form = t.page.getByRole('form', {name: 'Edit memory entry'}); await st.form.waitFor(); };
  st.save = () => st.form.getByRole('button', {name: 'Save changes'}).click();
  return st;
}

const PROGRESS = 'First I read the file.', TOOL = JSON.stringify({name: 'read', arguments: {path: 'data.txt'}, output: 'x'});
const ROWS = [{at, role: 'user', text: 'Check the data'}, {at, role: 'assistant_progress', text: PROGRESS}, {at, role: 'tool', text: TOOL}, {at, role: 'assistant', text: 'All correct.'}];
const once = (text, part) => text.split(part).length - 1;
// Document order of the progress text, the first tool row and the answer.
const inOrder = (text, ...parts) => parts.reduce((from, p) => { const i = text.indexOf(p, from); assert.ok(i >= 0, `"${p}" is missing or out of order in: ${text.slice(0, 400)}`); return i + p.length; }, 0);

const SKILL = '---\nname: x\ntoken: "front-marker text"\n---\n# Title\n\n[//]: # (hidden-marker)\n\n<!-- comment-marker -->\n\ntoken: "quoted-marker\ntext"\n\nsafe\u202Eflipped\u200Bend\n' + 'long line '.repeat(60);
const EXT = {id: 'ext-1', kind: 'skill', name: 'Outside skill', source: 'skills.sh:o/r/x', scope: 'user', status: 'available', trusted: false, config: {instructions: SKILL}, note: '', installed_at: null};
const MARKERS = ['front-marker text', 'hidden-marker', 'comment-marker', 'quoted-marker', 'U+202E', 'U+200B'];

const STREAM = () => {
  const real = window.fetch.bind(window), enc = new TextEncoder();
  window.__send = (name, data) => window.__ctl.enqueue(enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
  window.__cut = () => window.__ctl.error(new TypeError('network error'));
  window.fetch = (url, opts = {}) => String(url).endsWith('/api/chat/stream')
    ? Promise.resolve(new Response(new ReadableStream({start(c) { window.__ctl = c; }}), {status: 200, headers: {'Content-Type': 'text/event-stream'}})) : real(url, opts);
};
async function ask(t) {
  await H.composer(t).fill('Check the data'); await t.page.keyboard.press('Enter');
  await t.page.waitForFunction(() => window.__ctl);
  for (const [n, d] of [['session_started', {session_id: 'ses-live'}], ['delta', PROGRESS], ['tool_call', {id: 'c1', name: 'read', arguments: {path: 'data.txt'}}]]) await send(t, n, d);
  await conv(t).getByText(PROGRESS).waitFor();
}
const send = (t, name, data) => t.page.evaluate(([n, d]) => window.__send(n, d), [name, data]);

module.exports = suite('newer-versions', [
  ...['global', 'project'].map(scope => ({...spec, name: `agents (${scope}): a save names the revision it read; a newer version keeps the typed text and is shown before it is replaced`, fn: async t => {
    const st = await agents(t, scope), soul = st.dialog.getByLabel('SOUL.md', {exact: true}), prompt = st.dialog.getByLabel(/^System prompt/);
    await soul.fill(TYPED); st.other({system_prompt: 'Approved prompt.', soul_md: 'Approved soul.', planner_model: NEW_MODEL});
    await st.save(); const note = conflict(st.dialog); await note.waitFor();
    assert.equal(st.writes[0].before_revision, 'rev-1'); assert.equal(st.row.soul_md, 'Approved soul.', 'the save replaced a version that nobody saw');
    assert.equal(await soul.inputValue(), TYPED); assert.equal(await prompt.inputValue(), 'Approved prompt.', 'an untouched field did not follow the newer version');
    assert.ok(await note.evaluate(e => e === document.activeElement), 'the focus did not move to the note');
    assert.equal(await note.locator('[data-newer-field="SOUL.md"] pre').innerText(), 'Approved soul.'); assert.equal(await note.locator('[data-newer-field="SOUL.md"]').getAttribute('data-kept'), 'true');
    assert.equal(await note.locator('[data-newer-field="System prompt"]').getAttribute('data-kept'), 'false');
    await noOverflow(t); assert.ok(await st.dialog.evaluate(d => d.scrollWidth <= d.clientWidth)); await t.shot(`agent-conflict-${scope}-${t.vpName}.png`);
    // The next save names the version that is on the screen, and it keeps the newer values of the other fields.
    await st.save(); await st.dialog.waitFor({state: 'detached'});
    assert.equal(st.writes[1].before_revision, 'rev-2'); assert.deepEqual([st.row.soul_md, st.row.system_prompt, st.row.planner_model], [TYPED, 'Approved prompt.', NEW_MODEL]);
    // A second edit from the list that was read after the save has no conflict.
    await panel(t).getByRole('button', {name: `Edit ${scope} agent auditor`}).click(); await soul.fill('Third.'); await st.save(); await st.dialog.waitFor({state: 'detached'}); assert.equal(st.writes[2].before_revision, 'rev-3');
  }})),
  {...spec, name: 'agents: "Use the newer version" asks before the typed text goes; a deleted agent is not made again', fn: async t => {
    const st = await agents(t, 'global'), soul = st.dialog.getByLabel('SOUL.md', {exact: true});
    await soul.fill(TYPED); st.other({soul_md: 'Approved soul.'}); await st.save();
    const use = conflict(st.dialog).getByRole('button', {name: 'Use the newer version'});
    t.page.once('dialog', d => d.dismiss()); await use.click(); assert.equal(await soul.inputValue(), TYPED);
    accept(t); await use.press('Enter'); await conflict(st.dialog).waitFor({state: 'detached'}); assert.equal(await soul.inputValue(), 'Approved soul.');
    await soul.fill(TYPED); st.row = null; await st.save(); await st.dialog.getByRole('alert').filter({hasText: 'not confirmed'}).waitFor();
    assert.equal(await soul.inputValue(), TYPED); assert.equal(st.row, null);
  }},
  {...spec, name: 'memory: a save names the version it read; a newer version keeps the typed text, is shown, and is replaced only by a second save', fn: async t => {
    const st = await memory(t); await st.edit(); const body = st.form.getByLabel(/^Memory/), title = st.form.getByLabel(/^Title/);
    await body.fill(TYPED); st.entry = {...st.entry, body: 'Dream body.', title: 'Deploys on Monday', status: 'retracted', updated_at: later};
    await st.save(); const note = conflict(st.form); await note.waitFor();
    assert.equal(st.writes[0].expected_updated_at, at); assert.equal(st.entry.body, 'Dream body.', 'the save replaced a version that nobody saw');
    assert.equal(await body.inputValue(), TYPED); assert.equal(await title.inputValue(), 'Deploys on Monday');
    assert.equal(await note.locator('[data-newer-field="Memory"] pre').innerText(), 'Dream body.'); assert.equal(await note.locator('[data-newer-field="Status"] pre').innerText(), 'retracted');
    await noOverflow(t); await t.shot(`memory-conflict-${t.vpName}.png`);
    await st.save(); await st.form.waitFor({state: 'detached'});
    assert.equal(st.writes[1].expected_updated_at, later); assert.deepEqual([st.entry.body, st.entry.title, st.entry.status], [TYPED, 'Deploys on Monday', 'retracted'], 'the save made the entry active again');
  }},
  {...spec, name: 'memory: a deleted entry is not created again by a save; the typed text can be copied', fn: async t => {
    await t.ctx.grantPermissions(['clipboard-read', 'clipboard-write']);
    const st = await memory(t); await st.edit(); const body = st.form.getByLabel(/^Memory/);
    await body.fill(TYPED); st.entry = null; await st.save();
    const note = st.form.locator('[data-memory-deleted]'); await note.waitFor(); assert.match(await note.innerText(), /was deleted/);
    assert.equal(st.entry, null, 'the deleted entry exists again'); assert.equal(await body.inputValue(), TYPED); assert.ok(await st.form.getByRole('button', {name: 'Save changes'}).isDisabled());
    await note.getByRole('button', {name: 'Copy the text'}).click(); await note.getByText('Copied.').waitFor(); assert.match(await t.page.evaluate(() => navigator.clipboard.readText()), new RegExp(TYPED));
    await noOverflow(t); await t.shot(`memory-deleted-${t.vpName}.png`);
  }},
  ...[['Retract', 'active', 'retracted'], ['Make active again', 'retracted', 'active']].map(([name, from, to]) => ({...spec, name: `memory: "${name}" does not write over a newer version and does not bring back a deleted entry`, fn: async t => {
    const st = await memory(t, {status: from}), press = async () => { await st.detail.getByRole('button', {name, exact: true}).click(); if (name === 'Retract') await st.detail.getByRole('button', {name: 'Confirm retract'}).click(); };
    st.entry = {...st.entry, body: 'Dream body.', updated_at: later}; await press();
    await st.detail.locator('[data-action-error]').filter({hasText: 'changed after you opened it'}).waitFor(); await st.detail.locator('[data-body]').filter({hasText: 'Dream body.'}).waitFor();
    assert.deepEqual([st.entry.status, st.entry.body], [from, 'Dream body.']);
    await press(); await st.detail.locator(`[data-status=${to}]`).waitFor(); assert.deepEqual([st.entry.status, st.entry.body], [to, 'Dream body.']);
    st.entry = {...st.entry, status: from, updated_at: '2026-12-04T10:00:00Z'}; await t.page.getByRole('button', {name: 'Refresh', exact: true}).first().click();
    await t.page.getByRole('button', {name: 'Close the entry details'}).click(); await t.page.locator('[data-entry="mem-1"]').click(); await st.detail.locator('[data-body]').waitFor();
    st.entry = null; await press(); await st.detail.locator('[data-memory-deleted]').waitFor(); assert.equal(st.entry, null); await noOverflow(t); await t.shot(`memory-${to}-deleted-${t.vpName}.png`);
  }})),

  {...spec, name: 'skill approval: a proposal shows its exact source at once, with hidden characters as marks; the approved record keeps the redacted view', fn: async t => {
    await fake(t).json('GET /api/skills', [EXT, {...EXT, id: 'ext-2', name: 'Approved skill', trusted: true, installed_at: at, status: 'enabled'}]);
    await t.open({view: 'skills'}); const r = t.page.locator('[data-rec="ext-1"]'), box = r.locator('[data-instructions]'), text = box.locator('[data-source-text]');
    await box.waitFor({state: 'visible', timeout: 3000}); const shown = await box.innerText();
    for (const m of MARKERS) assert.ok(shown.includes(m), `the approver does not see ${m}`);
    assert.match(shown, /^---/m); assert.equal(await box.locator('[data-hidden-mark]').count(), 2); assert.match(await box.locator('[data-hidden-count]').innerText(), /2 hidden or direction-changing characters/);
    await noOverflow(t); await show(box); await t.shot(`skill-source-${t.vpName}.png`);
    await box.getByRole('button', {name: 'Rendered'}).press('Enter'); await box.locator('.md').waitFor(); assert.match(await box.locator('[data-rendered-note]').innerText(), /Read the source/); assert.equal(await text.count(), 0);
    await box.getByRole('button', {name: 'Source'}).press('Enter'); await text.waitFor();
    assert.ok(await r.getByRole('checkbox', {name: /I have read this skill/}).isVisible());
    const old = t.page.locator('[data-rec="ext-2"]'); await old.locator('summary', {hasText: 'View instructions'}).click(); await old.locator('.md').waitFor(); assert.ok(!(await old.innerText()).includes('quoted-marker'));
  }},
  {...spec, name: 'skill preview before an import: the exact source with hidden characters as marks', fn: async t => {
    const F = fake(t); await F.json('GET /api/skills', []);
    await F.json('GET /api/registry/stats', [{source: 'skills.sh', kind: 'skill', entries: 1, last_fetched: at}]);
    await F.json('GET /api/registry/search', [{source: 'skills.sh', key: 'o/r/x', kind: 'skill', name: 'x', description: '', url: '', data: {}, fetched_at: at}]);
    await F.json('GET /api/registry/skills/preview', {key: 'o/r/x', url: '', content: SKILL, sha256: 'a'.repeat(64), truncated: false, name: 'x', description: '', install_command: ''});
    await t.open({view: 'skills'}); await t.page.getByRole('tab', {name: 'Browse skills.sh'}).click(); await t.page.locator('[data-entry="o/r/x"]').click();
    const box = t.page.locator('[data-preview]'); await box.waitFor(); const shown = await box.innerText();
    for (const m of MARKERS) assert.ok(shown.includes(m), `the preview does not show ${m}`);
    await noOverflow(t); await show(box); await t.shot(`skill-preview-${t.vpName}.png`);
  }},

  {...spec, name: 'GitLab: a Viewer reads the saved project, cannot test or edit the connection, and sees the role that is needed', fn: async t => {
    const F = fake(t), P = t.data.projectId, calls = [];
    let saved = {project_id: P, gitlab_project: '42', token_var: null, account: 'ana', default_branch: 'main', updated_at: at};
    await auth(t, 'viewer');
    await F.json('GET /api/projects/{project}/forge/source', {github: null, connected: null}); await F.json('GET /api/projects/{project}/forge/links', []);
    await F.route(['GET /api/projects/{project}/forge'], r => json(r, saved));
    await F.route(['GET /api/forge/whoami', 'GET /api/forge/projects', 'GET /api/forge/branches'], r => { calls.push(r.request().url()); return json(r, {error: 'the operator role is required'}, 403); });
    await F.json('GET /api/forge/issues', {items: [{iid: 7, title: 'Issue of the saved project', description: '', state: 'opened', labels: [], author: 'ana', assignees: [], web_url: 'https://git.example/g/p/-/issues/7', created_at: at, updated_at: at, milestone: null}], next: null});
    await t.open({view: 'gitlab'}); const c = t.page.locator('[data-forge-connection]'); await t.page.getByText('Issue of the saved project').first().waitFor();
    assert.ok(await c.locator('[data-test-connection]').isDisabled(), 'a Viewer can press Test connection'); assert.ok(await c.getByRole('button', {name: 'Edit settings', exact: true}).isDisabled());
    assert.equal(await c.locator('[data-role-need=operator]').count(), 2); assert.match(await c.locator('[data-role-need=operator]').first().textContent(), /Needs the operator role/);
    assert.ok(!(await c.innerText()).includes('GITLAB_TOKEN'), 'the page names a variable that the controller did not report');
    await noOverflow(t); await t.shot(`gitlab-viewer-${t.vpName}.png`);
    saved = {...saved, gitlab_project: null, default_branch: null, account: null}; await t.page.reload(); await c.locator('[data-settings-reader]').waitFor();
    assert.match(await c.locator('[data-settings-reader]').innerText(), /needs the operator role/); assert.equal(await c.locator('form').count(), 0); assert.deepEqual(calls, []);
  }},

  {...spec, name: 'new passwords: the setup form and the user form say 12 characters and hold a shorter one back; the sign-in form does not', fn: async t => {
    let state = {required: true, env_forced: true, has_users: false, principal: null, route_hints: null}; const logins = [];
    await fake(t).route(['GET /api/auth/state'], r => json(r, state));
    await t.page.goto(t.BASE); const gate = t.page.locator('[data-signin]'); await gate.waitFor();
    const pass = gate.getByLabel('Password', {exact: true}), hint = gate.locator('[data-password-hint]');
    assert.equal(await hint.innerText(), 'At least 12 characters.'); assert.ok((await pass.getAttribute('aria-describedby')).includes(await hint.getAttribute('id')));
    await gate.getByLabel('Owner name').fill('ana'); await pass.fill('eleven char'); await gate.getByLabel('Repeat the password').fill('eleven char');
    assert.match(await gate.locator('[data-problem]').innerText(), /at least 12 characters/); assert.ok(await gate.getByRole('button', {name: 'Create owner and sign in'}).isDisabled());
    await noOverflow(t); await t.shot(`password-setup-${t.vpName}.png`);
    await pass.fill('twelve chars'); await gate.getByLabel('Repeat the password').fill('twelve chars'); assert.ok(await gate.getByRole('button', {name: 'Create owner and sign in'}).isEnabled());
    // Sign-in: no minimum. A slowed sign-in shows the text of the controller and keeps the form, so that one key press tries again.
    let answer = [429, 'Too many sign-in attempts. Try again.'];
    await fake(t).route(['POST /api/auth/login'], r => { logins.push(r.request().postDataJSON()); return json(r, {error: answer[1]}, answer[0]); });
    state = {...state, has_users: true}; await t.page.reload(); await gate.waitFor(); assert.equal(await hint.count(), 0);
    await gate.getByLabel('User name').fill('ana'); await pass.fill('old'); await t.page.keyboard.press('Enter');
    const err = gate.locator('[data-signin-error]'); await err.waitFor(); assert.equal(await err.innerText(), answer[1]);
    assert.equal(await gate.getByLabel('User name').inputValue(), 'ana'); assert.equal(await pass.inputValue(), 'old', 'a slowed sign-in cleared the password'); await noOverflow(t); await t.shot(`signin-slowed-${t.vpName}.png`);
    answer = [503, 'The controller checks other passwords. Try again.']; await t.page.keyboard.press('Enter'); await err.filter({hasText: answer[1]}).waitFor(); assert.equal(await gate.getByLabel('User name').inputValue(), 'ana');
    answer = [401, 'invalid credentials']; await t.page.keyboard.press('Enter'); await err.filter({hasText: 'password is wrong'}).waitFor(); assert.equal(await pass.inputValue(), ''); assert.equal(logins.length, 3);
    // Control Center, Access: the form for a new user.
    state = {required: false, env_forced: false, has_users: true, principal: {id: 'o', name: 'ana', role: 'owner'}};
    await fake(t).json('GET /api/auth/users', [{id: 'o', name: 'ana', role: 'owner'}]); await cc(t, 'Access');
    const f = t.page.getByRole('form', {name: 'Set a password'}); await f.getByLabel(/^User name/).fill('bo'); await f.getByLabel(/^Password/).fill('eleven char'); await f.getByLabel('Repeat the password').fill('eleven char');
    assert.match(await f.locator('[data-problem]').innerText(), /at least 12 characters/); assert.ok(await f.getByRole('button', {name: 'Set password'}).isDisabled()); assert.equal(await f.locator('[data-password-hint]').count(), 1);
    await show(f); await noOverflow(t); await t.shot(`password-user-${t.vpName}.png`);
  }},

  {...spec, name: 'text next to tool calls: a recorded chat, a session transcript and a Zen chat show it as assistant text before the calls', fn: async t => {
    const s = {...H.SESS('ses-old', 'Recorded work', 'completed')}; H.fakeChat(t, {sessions: [s], transcript: {'ses-old': ROWS}});
    await chatOpen(t); await H.pick(t, 'Record in session', /Recorded work/); await conv(t).getByText('All correct.').waitFor();
    const read = async () => (await conv(t).innerText()).replace(/\s+/g, ' ');
    inOrder(await read(), 'Check the data', PROGRESS, 'data.txt', 'All correct.'); assert.equal(once(await read(), PROGRESS), 1); assert.ok(!(await read()).includes('assistant_progress'), 'the page shows the name of the internal role');
    assert.equal(await conv(t).locator('.msg').count(), 2, 'one turn is not one assistant message'); assert.equal(await conv(t).locator('.msg[data-role=assistant]').count(), 1);
    await noOverflow(t); await t.shot(`progress-chat-${t.vpName}.png`);
    await t.page.locator('[data-zen-toggle]').first().click(); await conv(t).locator('.zen-work, [data-zen-work]').first().waitFor(); assert.ok(await conv(t).getByText(PROGRESS).isVisible(), 'Zen hides text that the agent wrote'); await (await H.headControl(t, '[data-zen-toggle]')).click();
    await fake(t).route(['GET /api/sessions/{session}/injections'], r => json(r, []));
    await t.go('sessions'); await t.page.locator('[data-session-row="ses-old"] .rowbtn').click(); const tr = t.page.locator('ol.transcript'); await tr.getByText('All correct.').waitFor();
    assert.deepEqual(await tr.locator(':scope > li').evaluateAll(es => es.map(e => e.dataset.role)), ['user', 'assistant', 'tool', 'assistant']); inOrder((await tr.innerText()).replace(/\s+/g, ' '), PROGRESS, 'data.txt', 'All correct.'); assert.ok(!(await tr.innerText()).includes('assistant_progress'));
    await noOverflow(t); await show(tr); await t.shot(`progress-session-${t.vpName}.png`);
  }},
  {...spec, name: 'text next to tool calls: a subagent transcript shows it as assistant text', viewports: ['desktop'], fn: async t => {
    const sub = {id: 'c9', session_id: 'ses-child', agent: 'reader', description: 'Read it', status: 'done', result_excerpt: '', usage: null};
    H.fakeChat(t, {sessions: [H.SESS('ses-old', 'Recorded work', 'completed')], transcript: {'ses-old': [ROWS[0], {at, role: 'subagent', text: JSON.stringify(sub)}, ROWS[3]], 'ses-child': ROWS}});
    await chatOpen(t); await H.pick(t, 'Record in session', /Recorded work/); await conv(t).locator('[data-subagent=c9] .sub-t').click();
    const tr = conv(t).locator('[data-sub-transcript=ses-child]'); await tr.getByText('All correct.').waitFor(); inOrder((await tr.innerText()).replace(/\s+/g, ' '), PROGRESS, 'data.txt', 'All correct.');
    assert.ok(!/assistant_progress/i.test(await tr.innerText())); assert.equal(await tr.getByText(PROGRESS).evaluate(e => !!e.closest('.m-text')), true, 'the text is not drawn as assistant text');
  }},
  {...spec, name: 'text next to tool calls: leaving Chat during a turn and coming back draws the text once', viewports: ['desktop'], fn: async t => {
    const live = []; H.fakeChat(t, {sessions: [H.SESS('ses-live', 'Live work', 'completed')], transcript: {'ses-live': live}});
    await t.page.addInitScript(STREAM); await chatOpen(t); await H.pick(t, 'Record in session', /Live work/); await ask(t); live.push(...ROWS.slice(0, 2));
    await t.go('board'); await t.go('chat'); await conv(t).locator('[data-streaming]').waitFor(); await t.page.waitForTimeout(400);
    assert.equal(once(await conv(t).innerText(), PROGRESS), 1, 'the live turn and the record both draw the text'); assert.equal(once(await conv(t).innerText(), 'Check the data'), 1);
    await send(t, 'tool_result', {id: 'c1', name: 'read', output: 'x'}); await send(t, 'delta', 'All correct.'); await send(t, 'done', {text: 'All correct.', model: 'm', thinking: null, tool_calls: ['read'], actions: [], commands: [], skills: []});
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]')); live.push(...ROWS.slice(2)); await t.page.waitForTimeout(300);
    const text = (await conv(t).innerText()).replace(/\s+/g, ' '); assert.equal(once(text, PROGRESS), 1); inOrder(text, PROGRESS, 'data.txt', 'All correct.');
    await t.page.reload(); await conv(t).getByText('All correct.').waitFor(); assert.equal(once(await conv(t).innerText(), PROGRESS), 1);
  }},
  {...spec, name: 'text next to tool calls: a lost stream shows the rest of the reply after the recorded rows, once', viewports: ['desktop'], fn: async t => {
    const live = [], sessions = [H.SESS('ses-live', 'Live work')]; H.fakeChat(t, {sessions, transcript: {'ses-live': live}});
    await t.page.addInitScript(STREAM); await chatOpen(t); await ask(t); await send(t, 'tool_result', {id: 'c1', name: 'read', output: 'x'}); await send(t, 'delta', 'Now I com');
    await conv(t).getByText('Now I com').waitFor(); live.push(...ROWS.slice(0, 3)); await t.page.evaluate(() => window.__cut());
    await conv(t).getByText('Partial reply').waitFor({timeout: 8000}); await t.page.waitForTimeout(400); const text = (await conv(t).innerText()).replace(/\s+/g, ' ');
    assert.equal(once(text, PROGRESS), 1, 'the partial reply repeats recorded text'); inOrder(text, PROGRESS, 'data.txt', 'Partial reply', 'Now I com');
    live.push(ROWS[3]); sessions[0].status = 'completed'; await conv(t).getByText('All correct.').waitFor({timeout: 8000}); await conv(t).getByText('Partial reply').waitFor({state: 'detached'}); assert.equal(once(await conv(t).innerText(), PROGRESS), 1);
  }},

  {name: 'WRITE newer versions on the real controller: a refused short password, a feed mode, an agent conflict and a memory conflict', writes: true, viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const {page} = t, P = t.data.projectId, NAME = 'newer-owner', PASS = 'newer-owner-pass', id = `newer-${Date.now()}`;
    await t.open({view: 'settings'});
    // Same-origin calls with the session of the page.
    const call = (method, path, body) => page.evaluate(async ([m, p, b]) => { const r = await fetch('/api' + p, {method: m, headers: {'Content-Type': 'application/json'}, body: b && JSON.stringify(b)}); return {status: r.status, body: await r.json()}; }, [method, path, body]);
    const must = async (...args) => { const r = await call(...args); assert.ok(r.status < 300, `${args[0]} ${args[1]}: ${r.status} ${JSON.stringify(r.body)}`); return r.body; };
    if ((await must('GET', '/auth/state')).has_users) throw new Skip('needs a fresh scratch controller with no user');
    await cc(t, 'Access'); const f = page.getByRole('form', {name: 'Create the first owner'}), set = async p => { await f.getByLabel('Password', {exact: true}).fill(p); await f.getByLabel('Repeat the password').fill(p); };
    await f.getByLabel('Owner name').fill(NAME); await set('eleven char'); assert.ok(await f.getByRole('button', {name: 'Create owner and sign in'}).isDisabled());
    const short = await call('POST', '/auth/setup', {name: NAME, password: 'eleven char'}); assert.equal(short.status, 400); assert.match(short.body.error, /at least 12 characters/); console.log('    short password: ' + short.body.error);
    await t.shot('real-short-password.png'); await set(PASS); await f.getByRole('button', {name: 'Create owner and sign in'}).click(); await page.locator('[data-account]').waitFor();
    // Feed mode.
    await cc(t, 'Forge activity'); await page.getByRole('radio', {name: 'Anyone'}).check(); await page.locator('[data-anyone-warning]').waitFor(); await page.getByRole('button', {name: 'Save forge activity'}).click(); await page.getByText('Forge activity settings saved.').first().waitFor();
    assert.equal((await must('GET', `/projects/${P}/forge/activity`)).mode, 'anyone'); await t.shot('real-feed-mode.png');
    await page.getByRole('radio', {name: 'Accounts with write access'}).check(); await page.getByRole('button', {name: 'Save forge activity'}).click(); await page.waitForFunction(p => fetch(`/api/projects/${p}/forge/activity`).then(r => r.json()).then(s => s.mode === 'collaborators'), P);
    // Agent.
    const def = {name: id, soul_md: 'Old soul.', system_prompt: 'Old prompt.', model: '', tool_allow: ['read'], scope: 'global'}; await must('POST', '/agents/definitions/global/create', def);
    await cc(t, 'Agents'); await panel(t).getByRole('button', {name: `Edit global agent ${id}`}).click(); const d = page.getByRole('dialog', {name: `Edit global agent ${id}`}); await d.getByLabel('SOUL.md').fill(TYPED);
    await must('PATCH', '/agents/definitions', {...def, soul_md: 'Other soul.', system_prompt: 'Other prompt.'});
    const save = d.getByRole('button', {name: 'Save changes to definition'}), stored = async () => (await must('GET', '/agents/definitions/global')).find(x => x.name === id);
    await save.click(); await conflict(d).waitFor(); assert.equal((await stored()).soul_md, 'Other soul.'); await t.shot('real-agent-conflict.png');
    await save.click(); await d.waitFor({state: 'detached'}); const after = await stored(); assert.deepEqual([after.soul_md, after.system_prompt], [TYPED, 'Other prompt.']); await must('DELETE', `/agents/${id}?scope=global`);
    // Memory.
    const e = await must('POST', '/memory/entries', {...MEM, id: '', title: id}); await t.go('memory'); await page.locator(`[data-node][data-title="${id}"]`).click(); const det = page.locator('[data-detail]'); await det.getByRole('button', {name: 'Edit', exact: true}).click();
    const form = page.getByRole('form', {name: 'Edit memory entry'}); await form.getByLabel(/^Memory/).fill(TYPED); await must('PUT', `/memory/entries/${e.id}`, {...e, body: 'Other body.', title: id + ' two'});
    await form.getByRole('button', {name: 'Save changes'}).click(); await conflict(form).waitFor(); assert.equal((await must('GET', `/memory/entries/${e.id}`)).body, 'Other body.'); await t.shot('real-memory-conflict.png');
    await form.getByRole('button', {name: 'Save changes'}).click(); await form.waitFor({state: 'detached'}); const m = await must('GET', `/memory/entries/${e.id}`); assert.deepEqual([m.body, m.title], [TYPED, id + ' two']);
    // Deleted meanwhile: the save answers 404 and makes nothing.
    await det.locator('[data-body]').waitFor(); await det.getByRole('button', {name: 'Edit', exact: true}).click(); await form.getByLabel(/^Memory/).fill('again'); await must('DELETE', `/memory/entries/${e.id}`); await form.getByRole('button', {name: 'Save changes'}).click(); await form.locator('[data-memory-deleted]').waitFor(); assert.equal((await call('GET', `/memory/entries/${e.id}`)).status, 404);
  }}
]);
