const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const saved = H.SESS('ses-last', 'Completed design review', 'completed');
const entries = Array.from({length: 32}, (_, i) => ({at: saved.created_at, role: 'user', text: `Design note ${i + 1}`}));
function fixture(t, sessions = [saved], options = {}) {
  const writes = [];
  t.page.on('request', r => { if (new URL(r.url()).pathname.startsWith('/api/') && r.method() !== 'GET') writes.push(r.method() + ' ' + r.url()); });
  const st = H.fakeChat(t, {sessions, transcript: {[saved.id]: entries}, ...options});
  return {...st, writes};
}
const restored = t => H.conv(t).getByText('Design note 32', {exact: true}).waitFor({timeout: 3000});
const empty = t => H.conv(t).getByText(/No messages yet/).waitFor({timeout: 3000});
const spec = {needs: ['project'], noWaitRows: true, allowResourceErrors: true};

module.exports = suite('chat-restore', [
  {...spec, name: 'Chat reopens the last completed transcript on Back and reload without writes', viewports: ['desktop', 'mobile'], fn: async t => {
    const st = fixture(t);
    await H.chatOpen(t);
    await H.pick(t, 'Record in session', /Completed design review/);
    await restored(t);
    await H.sessionPop(t);
    await t.combo('Record in session').press('Escape');
    await t.shot(`session-menu-${t.vpName}.png`);
    await t.page.keyboard.press('Escape');
    await H.conv(t).evaluate(e => { e.scrollTop = 120; });
    await t.page.locator('[data-jump-latest]').waitFor();
    await t.go('board');
    await t.page.goBack();
    await restored(t);
    assert.equal(await H.conv(t).evaluate(e => Math.round(e.scrollTop)), 120);
    await t.page.locator('[data-jump-latest]').click();
    await t.page.reload();
    await restored(t);
    assert.match(await t.page.locator('[data-context=session]').innerText(), /completed/);
    assert.deepEqual(st.writes, []);
    assert.equal(await t.page.evaluate(() => JSON.stringify(localStorage).includes('Design note')), false);
    await H.noOverflow(t);
    await t.shot(`restored-${t.vpName}.png`);
  }},
  ...['stream', 'JSON'].map(transport => ({...spec, name: `Chat remembers the session recorded by ${transport} Send; New chat opens a blank composer without creating a session`, fn: async t => {
    const st = fixture(t, [saved], {respond: {hello: {session_id: saved.id, text: 'Recorded reply', commands: [], skills: [], actions: [], tool_calls: []}}});
    if (transport === 'JSON') await controller(t.page, 'chat-restore').route(['POST /api/chat/stream'], r => json(r, {error: 'no stream endpoint'}, 404));
    await H.chatOpen(t);
    await H.send(t, 'hello');
    await H.conv(t).getByText('Recorded reply').waitFor();
    await t.go('board'); await t.go('chat');
    await restored(t);
    await H.sessionPop(t);
    await t.combo('Record in session').press('Escape');
    const fresh = t.page.getByRole('button', {name: 'New chat', exact: true});
    await fresh.waitFor({timeout: 2000});
    await fresh.press('Enter');
    await empty(t); await t.go('board'); await t.go('chat'); await empty(t);
    assert.equal(await t.page.locator('[data-session-label]').innerText(), 'not recorded');
    await t.page.reload(); await empty(t);
    assert.equal(st.writes.length, transport === 'stream' ? 1 : 2, 'only the explicit Send may write');
  }})),
  {...spec, name: 'Display can turn off chat restoration; an explicit selection still opens without writes', viewports: ['desktop', 'mobile'], fn: async t => {
    const st = fixture(t);
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Completed design review/); await restored(t);
    await t.go('settings'); await t.page.locator('.cc-nav').getByRole('button', {name: 'Display', exact: true}).click();
    const pref = t.page.getByRole('checkbox', {name: 'Reopen the last chat per project'});
    await pref.waitFor({timeout: 2000}); assert.ok(await pref.isChecked());
    await pref.focus(); await pref.press('Space'); assert.ok(!(await pref.isChecked()));
    await H.noOverflow(t); await t.shot(`display-${t.vpName}.png`);
    await t.go('chat'); await empty(t); await H.pick(t, 'Record in session', /Completed design review/); await restored(t);
    await t.page.reload(); await empty(t); assert.deepEqual(st.writes, []);
  }},
  ...['removed', 'forbidden', 'list unavailable'].map(reason => ({...spec, name: `Chat explains a ${reason} saved transcript and does not create a session`, fn: async t => {
    const rows = [saved], st = fixture(t, rows), fc = controller(t.page, 'chat-restore');
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Completed design review/); await restored(t);
    const reads = st.gets.filter(x => x === 'transcript ' + saved.id).length;
    if (reason === 'removed') rows.pop();
    else if (reason === 'forbidden') await fc.route(['GET /api/sessions/{session}/transcript'], r => json(r, {error: 'access denied'}, 403));
    else await fc.route(['GET /api/sessions'], r => json(r, {error: 'temporarily offline'}, 503));
    await t.page.reload();
    await H.conv(t).getByRole('status').filter({hasText: /last chat/i}).waitFor({timeout: 2000});
    assert.equal(await t.page.locator('[data-session-label]').innerText(), 'not recorded');
    if (reason !== 'forbidden') assert.equal(st.gets.filter(x => x === 'transcript ' + saved.id).length, reads);
    assert.deepEqual(st.writes, []);
  }})),
  {...spec, name: 'Chat does not borrow the last chat from another project or signed-in account', fn: async t => {
    const st = fixture(t), fc = controller(t.page, 'chat-restore');
    let account = 'one';
    await fc.route(['GET /api/auth/state'], r => json(r, {required: false, env_forced: false, has_users: true, principal: {id: account, name: account, role: 'operator'}}));
    const p = t.data.projects.find(p => p.id === t.data.projectId), other = {...p, id: 'prj-other', name: 'Other restore project'};
    await fc.route(['GET /api/projects'], r => json(r, [p, other]));
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Completed design review/); await restored(t);
    await H.send(t, 'Private question for project one');
    const visits = () => st.gets.filter(x => x === 'transcript ' + saved.id).length, first = visits();
    await t.rail().locator('.proj-item', {hasText: other.name}).click();
    await empty(t); assert.equal(visits(), first);
    await H.composer(t).press('ArrowUp'); assert.equal(await H.composer(t).inputValue(), '');
    await t.rail().locator('.proj-item', {hasText: p.name}).click(); await restored(t);
    account = 'two'; await t.page.reload(); await empty(t); assert.equal(visits(), first + 1);
    account = 'one'; await t.page.reload(); await restored(t); assert.equal(st.writes.length, 1);
  }},
  ...[false, true].map(crossProject => ({...spec, name: `An explicit parent-chat link in ${crossProject ? 'another' : 'the current'} project wins over the last chat`, fn: async t => {
    const parent = H.SESS('ses-parent', 'Linked parent'), child = {...H.SESS('ses-child', 'Child chat'), parent_id: parent.id};
    const st = fixture(t, [saved, parent, child], {transcript: {[saved.id]: entries, [parent.id]: [{at: saved.created_at, role: 'user', text: 'Explicit parent entry'}]}});
    const p = t.data.projects.find(p => p.id === t.data.projectId), other = {...p, id: 'prj-linked', name: 'Linked project'};
    const fc = controller(t.page, 'chat-restore');
    if (crossProject) await fc.route(['GET /api/projects'], r => json(r, [p, other]));
    if (crossProject) await fc.route(['GET /api/sessions'], r => {
      const project = new URL(r.request().url()).searchParams.get('project');
      return json(r, [{...saved, project: p.id}, {...parent, project: other.id}, {...child, project: other.id}].filter(s => !project || s.project === project));
    });
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Completed design review/); await restored(t);
    await t.go('sessions'); if (crossProject) await t.page.getByRole('combobox', {name: 'Scope'}).selectOption('all');
    await t.page.locator(`[data-session-row="${child.id}"] .rowbtn`).click();
    await t.page.getByRole('button', {name: 'Open the parent chat'}).click();
    await H.conv(t).getByText('Explicit parent entry').waitFor();
    assert.equal(new URL(t.page.url()).searchParams.get('project'), crossProject ? other.id : p.id);
    assert.equal(st.gets.filter(x => x === 'transcript ' + saved.id).length, 1);
    await t.page.reload(); await H.conv(t).getByText('Explicit parent entry').waitFor();
    assert.deepEqual(st.writes, []);
  }}))
]);
