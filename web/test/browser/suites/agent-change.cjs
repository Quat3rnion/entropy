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
function policyRow(project) {
  const edit = row('policy', 'agent_edit', project);
  edit.remember_options = ['once'];
  edit.proposal = {...edit.proposal, policy_scope: 'agent_name',
    before: {saved: false, policy: {default: 'deny', rules: []}},
    after: {saved: true, policy: {default: 'ask', order: 'last_match', rules: [
      {tool: 'bash', command: ' git \u202e\\u202e  ', literal: true, permission: 'deny'},
      {pattern: 'read*', permission: 'allow'}
    ]}}};
  return edit;
}
async function pending(t, rows, {removeDecided = false} = {}) {
  const calls = [], fake = controller(t.page, 'agent-change');
  await fake.route(['GET /api/permissions/pending'], r => json(r, rows));
  await fake.route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => {
    calls.push([r.params.id, r.request().postDataJSON()]);
    if (removeDecided) rows = rows.filter(row => row.id !== r.params.id);
    return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'});
  });
  return calls;
}
const bothScreens = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};
module.exports = suite('agent-change', [
  ...[false, true].map(canApprove => ({...bothScreens, name: `Control Center: ${canApprove ? 'Admin or Owner approves' : 'Operator reads'} an exact name-wide tool policy`, fn: async t => {
    const role = canApprove ? (t.vpName === 'desktop' ? 'admin' : 'owner') : 'operator';
    await H.agentAuth(t, role, false);
    const edit = policyRow(t.data.projectId);
    const calls = await pending(t, [edit]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="policy"]');
    await card.scrollIntoViewIfNeeded(); await t.shot(`policy-${role}-${t.vpName}.png`);
    assert.deepEqual(await card.locator('pre').allTextContents(), [JSON.stringify(edit.proposal, null, 2).replace('\u202e', '\\u202e')]);
    assert.match(await card.innerText(), /every definition named reviewer, across all projects/i);
    assert.match(await card.innerText(), /signed-in Admin or Owner/);
    assert.equal(await card.getByRole('combobox').count(), 0);
    await H.noOverflow(t);
    const approve = card.getByRole('button', {name: 'Approve', exact: true});
    assert.equal(await approve.isEnabled(), canApprove);
    if (canApprove) {
      await approve.press('Enter'); assert.deepEqual(calls, []);
      await card.getByRole('button', {name: 'Confirm approve'}).press('Enter');
      await t.page.locator('.note.ok', {hasText: 'Approved agent_edit'}).waitFor();
      assert.deepEqual(calls, [['policy', {remember: 'once', reviewed_hash: hash}]]);
    } else {
      await card.getByRole('button', {name: /^Deny/}).press('Enter');
      await t.page.locator('.note.ok', {hasText: 'Denied agent_edit'}).waitFor();
      assert.deepEqual(calls, [['policy', {}]]);
    }
  }})),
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
    const calls = await pending(t, [del, policyRow(t.data.projectId), {...del, id: 'mismatch', tool: 'agent_edit'}], {removeDecided: true});
    const stream = ['mismatch', 'not-on-list', 'policy', 'delete'].map(id =>
      `event: approval\ndata: ${JSON.stringify({id, name: id === 'policy' ? 'agent_edit' : 'agent_delete', request_id: id,
        arguments: {...del.proposal, name: 'untrusted stream target'}, arguments_hash: '0'.repeat(64),
        ...(id === 'policy' ? {remember_options: ['once', 'project'], resources: [{path: 'untrusted stream resource'}]} : {})})}\n\n`
    ).join('') + 'event: done\ndata: {"text":"Waiting for a decision.","tool_calls":[],"actions":[],"commands":[],"skills":[]}\n\n';
    await controller(t.page, 'agent-change').route(['POST /api/chat/stream'], r => r.fulfill({status: 200, contentType: 'text/event-stream', body: stream}));
    await H.chatOpen(t); await H.send(t, 'Review a proposed deletion.');
    const policy = t.page.locator('[data-chat-approval="policy"]');
    await policy.getByRole('heading', {name: 'Replace tool policy: reviewer'}).waitFor();
    assert.doesNotMatch(await policy.innerText(), /untrusted stream/);
    assert.equal(await policy.getByRole('combobox').count(), 0);
    assert.ok(await policy.getByRole('button', {name: 'Approve'}).isDisabled());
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
    // Zen re-renders the review after the accepted request leaves the pending list.
    await t.page.locator('.c-head [data-zen-toggle]').click();
    await card.locator('[data-decision]').waitFor();
    await card.getByText(/Loading the agent change/).waitFor({state: 'hidden'});
    assert.doesNotMatch(await card.innerText(), /Approval is unavailable/);
    assert.equal(await card.getByRole('button', {name: 'Approve', exact: true}).count(), 0);
    for (const id of ['mismatch', 'not-on-list']) {
      const item = t.page.locator(`[data-chat-approval="${id}"]`);
      assert.ok(await item.getByRole('button', {name: 'Approve'}).isDisabled());
      assert.ok(await item.getByRole('button', {name: 'Deny'}).isEnabled());
    }
    // CH-17: a request that is not in the pending list was decided or expired elsewhere; the card does not blame the controller.
    const gone = t.page.locator('[data-chat-approval="not-on-list"]');
    await gone.locator('[data-not-pending]').waitFor();
    assert.doesNotMatch(await gone.innerText(), /did not provide a complete proposal/);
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
