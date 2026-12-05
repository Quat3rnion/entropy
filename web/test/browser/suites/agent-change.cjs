const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const S = require('./m781.cjs').streamHelpers;

const hash = 'b'.repeat(64);
const before = {system_prompt: 'Review <script>literal</script> source.', soul_md: '', model: '', planner_model: {route: 'plan'}, editor_model: null};
const after = {...before, system_prompt: 'Summarize\n' + 'x'.repeat(160), editor_model: {provider_id: 'local', model: 'mini'}};
function row(id, kind, project) {
  return {id, agent: 'orchestrator', tool: kind, state: 'pending', created_at: '2026-12-05T00:00:00Z', arguments_hash: hash,
    proposal: {kind, scope: 'project', project_id: project, name: 'reviewer', before_revision: 'a'.repeat(64), before, after: kind === 'agent_edit' ? after : null}};
}
async function pending(t, rows) {
  const calls = [], fake = controller(t.page, 'agent-change');
  await fake.route(['GET /api/permissions/pending'], r => json(r, rows));
  await fake.route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => {
    calls.push([r.params.id, r.request().postDataJSON()]);
    return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'});
  });
  return calls;
}
const bothScreens = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
module.exports = suite('agent-change', [
  {...bothScreens, name: 'Control Center: review the literal agent edit and confirm its hash', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const edit = row('edit', 'agent_edit', t.data.projectId), del = row('del', 'agent_delete', t.data.projectId);
    const calls = await pending(t, [edit, {...del, arguments_hash: ''}, {...edit, id: 'masked', proposal: {...edit.proposal, before: {...before, system_prompt: '[REDACTED]'}}}]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="edit"]');
    await card.scrollIntoViewIfNeeded(); await t.shot(`control-agent-edit-${t.vpName}.png`);
    assert.deepEqual(await card.locator('pre').allTextContents(), [JSON.stringify(edit.proposal, null, 2)]);
    assert.equal(await card.locator('pre script').count(), 0);
    await H.noOverflow(t);
    const approve = card.getByRole('button', {name: 'Approve', exact: true});
    await approve.focus(); await t.page.keyboard.press('Enter'); assert.equal(calls.length, 0);
    await t.page.keyboard.press('Enter');
    await t.page.locator('.note.ok', {hasText: 'Approved agent_edit for orchestrator.'}).waitFor();
    assert.deepEqual(calls, [['edit', {reviewed_hash: hash}]]);
    for (const id of ['del', 'masked']) {
      const item = t.page.locator(`[data-approval="${id}"]`);
      assert.ok(await item.getByRole('button', {name: 'Approve', exact: true}).isDisabled());
      assert.ok(await item.getByRole('button', {name: /^Deny/}).isEnabled());
    }
    await t.page.locator('[data-approval="del"]').getByRole('button', {name: /^Deny/}).click();
    await t.page.locator('.note.ok', {hasText: 'Denied agent_delete for orchestrator.'}).waitFor();
    assert.deepEqual(calls[1], ['del', {}]);
  }},
  {...bothScreens, name: 'Chat: approve only the matching signed-in pending preview, never the streamed arguments', fn: async t => {
    await H.agentAuth(t, 'operator', false); H.fakeChat(t);
    const del = row('delete', 'agent_delete', t.data.projectId);
    del.proposal = {...del.proposal, scope: 'global', project_id: null};
    const calls = await pending(t, [del, {...del, id: 'mismatch', tool: 'agent_edit'}]);
    const stream = ['mismatch', 'not-on-list', 'delete'].map(id =>
      `event: approval\ndata: ${JSON.stringify({id, name: 'agent_delete', request_id: id, arguments: {...del.proposal, name: 'untrusted stream target'}, arguments_hash: '0'.repeat(64)})}\n\n`
    ).join('') + 'event: done\ndata: {"text":"Waiting for a decision.","tool_calls":[],"actions":[],"commands":[],"skills":[]}\n\n';
    await controller(t.page, 'agent-change').route(['POST /api/chat/stream'], r => r.fulfill({status: 200, contentType: 'text/event-stream', body: stream}));
    await H.chatOpen(t); await H.send(t, 'Review a proposed deletion.');
    const card = t.page.locator('[data-chat-approval="delete"]');
    await card.getByLabel('Exact agent change').waitFor();
    await card.scrollIntoViewIfNeeded(); await t.shot(`chat-agent-delete-${t.vpName}.png`);
    assert.deepEqual(await card.locator('pre').allTextContents(), [JSON.stringify(del.proposal, null, 2)]);
    assert.doesNotMatch(await card.innerText(), /untrusted stream target/);
    assert.equal(await card.locator('script').count(), 0);
    await H.noOverflow(t);
    await card.getByRole('region', {name: 'Exact agent change'}).focus();
    await t.page.keyboard.press('End'); await t.page.keyboard.press('Tab');
    assert.ok(await card.getByRole('button', {name: 'Approve', exact: true}).evaluate(e => e === document.activeElement));
    await t.page.keyboard.press('Enter');
    await card.locator('[data-decision]').waitFor();
    assert.deepEqual(calls, [['delete', {reviewed_hash: hash}]]);
    for (const id of ['mismatch', 'not-on-list']) {
      const item = t.page.locator(`[data-chat-approval="${id}"]`);
      assert.ok(await item.getByRole('button', {name: 'Approve'}).isDisabled());
      assert.ok(await item.getByRole('button', {name: 'Deny'}).isEnabled());
    }
  }},
  {...bothScreens, viewports: ['desktop'], name: 'Unsigned Chat cannot load or approve the operator preview', fn: async t => {
    await H.agentAuth(t, null, false); H.fakeChat(t); await t.page.addInitScript(S.installStreams);
    let reads = 0;
    const del = row('unsigned', 'agent_delete', t.data.projectId);
    await controller(t.page, 'agent-change').route(['GET /api/permissions/pending'], r => { reads++; return json(r, [del]); });
    await H.chatOpen(t); await H.send(t, 'Review a deletion.'); await S.streamReady(t, 'chat');
    await S.send(t, 'chat', 'approval', {id: 'call', request_id: del.id, name: del.tool, arguments: del.proposal, arguments_hash: hash});
    const item = t.page.locator('[data-chat-approval="unsigned"]');
    await item.getByText(/Sign in as an Operator/).waitFor();
    assert.equal(reads, 0);
    assert.equal(await item.locator('pre').count(), 0);
    assert.ok(await item.getByRole('button', {name: 'Approve'}).isDisabled());
  }},
  {...bothScreens, needs: ['cards'], name: 'Card run: an edit requires the same signed-in review', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const seed = t.data.cards.find(c => c.status !== 'archived'), card = {...seed, status: 'running'};
    const edit = row('card-edit', 'agent_edit', t.data.projectId);
    const calls = await pending(t, [edit]); await t.page.addInitScript(S.installStreams);
    await controller(t.page, 'agent-change').route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await t.open(); await t.openDrawer(card.title); await S.streamReady(t, 'card');
    await S.send(t, 'card', 'approval', {id: 'call', request_id: edit.id, name: edit.tool, arguments: {scope: 'project', name: 'reviewer'}});
    const item = t.page.locator('[data-card-approval="card-edit"]');
    await item.getByLabel('Exact agent change').waitFor();
    await item.scrollIntoViewIfNeeded(); await t.shot(`card-agent-edit-${t.vpName}.png`);
    assert.deepEqual(await item.locator('pre').allTextContents(), [JSON.stringify(edit.proposal, null, 2)]);
    await item.getByRole('button', {name: 'Approve'}).press('Enter');
    await item.getByText('Approved', {exact: true}).waitFor();
    assert.deepEqual(calls, [['card-edit', {remember: 'once', reviewed_hash: hash}]]);
  }}
]);
