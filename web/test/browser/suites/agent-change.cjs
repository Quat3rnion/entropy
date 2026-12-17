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
  {...bothScreens, needs: ['cards'], name: 'Card run: request_install reviews the child workstation and approves once', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const seed = t.data.cards.find(c => c.status !== 'archived'), card = {...seed, status: 'running'};
    const project = t.data.projectId, agent = 'reviewer', tool = 'request_install';
    const proposal = {kind: tool, source: 'crates.io', name: 'ripgrep', version: '14.1.1', reason: 'Search the checkout.',
      project, agent, workstation: `specialist-${hash}`, resolved: {source: 'crates.io', name: 'ripgrep', version: '14.1.1'}};
    const install = {...row('install-child', tool, project), agent, project, proposal, remember_options: ['once', 'project']};
    const calls = await pending(t, [install]); await t.page.addInitScript(S.installStreams);
    await controller(t.page, 'agent-change').route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await t.open(); await t.openDrawer(card.title); await t.inspect('Execution'); await S.streamReady(t, 'card');
    await S.send(t, 'card', 'subagent_started', {id: 'child', agent, session_id: 'ses-child', parent_session: 'ses-card'});
    await S.send(t, 'card', 'subagent_event', {id: 'child', event: {type: 'approval', data: {
      id: 'call', request_id: install.id, name: tool, arguments: {name: 'untrusted stream target'},
      remember_options: install.remember_options}}});
    const item = t.page.locator('[data-subagent="child"] [data-card-approval="install-child"]');
    await item.locator('[data-approve]:enabled').waitFor();
    await item.evaluate(el => el.scrollIntoView({block: 'start'}));
    await t.shot(`card-install-${t.vpName}.png`);
    assert.equal(await item.getByRole('combobox').count(), 0);
    assert.doesNotMatch(await item.innerText(), /untrusted stream target/);
    assert.ok((await item.innerText()).includes(proposal.workstation));
    assert.ok((await item.innerText()).includes(agent));
    assert.match(await item.innerText(), /build scripts/i);
    assert.match(await item.innerText(), /public registry at install time/i);
    assert.match(await item.innerText(), /does not install anything on the host or grant general network access/i);
    assert.match(await item.innerText(), /request expires/i);
    await item.locator('summary').press('Enter');
    await item.getByLabel('Exact install proposal').waitFor();
    assert.deepEqual(JSON.parse(await item.locator('pre').innerText()), proposal);
    await H.noOverflow(t);
    await t.page.keyboard.press('Tab');
    await t.page.keyboard.press('Tab');
    assert.ok(await item.locator('[data-approve]').evaluate(el => el === document.activeElement));
    await t.shot(`card-install-exact-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await item.locator('[data-approval-disclosure] summary').press('Enter');
    await item.getByLabel('Exact install proposal').waitFor();
    await S.send(t, 'card', 'approval', {id: 'expired', request_id: 'gone', name: tool, arguments: proposal});
    const expired = t.page.locator('[data-card-approval="gone"]');
    await expired.locator('[data-not-pending]').waitFor();
    assert.ok(await expired.locator('[data-approve]').isDisabled());
    assert.deepEqual(calls, [['install-child', {remember: 'once', reviewed_hash: hash}]]);
  }},
  {...bothScreens, name: 'Control Center: request_install cannot approve an absent preview or mismatched agent', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const project = t.data.projectId, tool = 'request_install';
    const proposal = {kind: tool, source: 'npm', name: 'typescript', version: '5.9.3', reason: 'Check types.',
      project, agent: 'other', workstation: 'orchestrator', resolved: {source: 'npm', name: 'typescript', version: '5.9.3'}};
    const rows = [undefined, proposal].map((p, i) => ({...row(`invalid-${i}`, tool, project), project, proposal: p}));
    const calls = await pending(t, rows);
    await H.cc(t, 'Tool permissions');
    for (const r of rows) {
      const item = t.page.locator(`[data-approval="${r.id}"]`);
      await item.getByText(/Approval is unavailable/).waitFor();
      assert.ok(await item.locator('[data-approve]').isDisabled());
    }
    await t.page.locator('[data-approval="invalid-1"]').getByRole('button', {name: /^Deny/}).press('Enter');
    await t.page.locator('.note.ok', {hasText: 'Denied request_install'}).waitFor();
    assert.deepEqual(calls, [['invalid-1', {}]]);
  }},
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
    const disclosure = card.locator('summary');
    await disclosure.waitFor();
    assert.match(await disclosure.innerText(), /agent_delete[\s\S]*approved/i);
    assert.doesNotMatch(await disclosure.innerText(), /untrusted stream/);
    assert.equal(await card.getByLabel('Exact agent change').isVisible(), false);
    await disclosure.press('Enter');
    await card.getByLabel('Exact agent change').waitFor();
    assert.deepEqual(await card.locator('pre').allTextContents(), [JSON.stringify(del.proposal, null, 2)]);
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
  {...bothScreens, viewports: ['desktop'], name: 'Live recorded Chat: an Operator can open the protected preview after approval in another tab', fn: async t => {
    const session = 'ses-live-agent-edit';
    const edit = row('live-edit', 'agent_edit', t.data.projectId);
    await H.agentAuth(t, 'operator', false);
    H.fakeChat(t, {sessions: [H.SESS(session, 'Live agent edit')]});
    await t.page.addInitScript(S.installStreams);
    await pending(t, [edit]);
    const reads = [];
    await controller(t.page, 'agent-change').route(['GET /api/sessions/{session}/approvals/{id}/review'], r => {
      reads.push([r.params.session, r.params.id]);
      if (r.params.session !== session || r.params.id !== edit.id || edit.state !== 'approved') {
        return json(r, {error: 'Review unavailable'}, 404);
      }
      return json(r, edit);
    });
    await H.chatOpen(t);
    await H.pick(t, 'Record in session', /Live agent edit/);
    await H.send(t, 'Edit the reviewer.');
    await S.streamReady(t, 'chat');
    await S.send(t, 'chat', 'approval', {id: 'call', request_id: edit.id, name: edit.tool,
      arguments: {name: 'untrusted stream target'}, transcript_session: session});
    const item = t.page.locator('[data-chat-approval="live-edit"]');
    await item.getByLabel('Exact agent change').waitFor();
    const other = {...t, page: await t.page.context().newPage()};
    try {
      await H.agentAuth(other, 'operator', false);
      const fake = controller(other.page, 'agent-change');
      await fake.route(['GET /api/permissions/pending'], r => json(r, edit.state === 'pending' ? [edit] : []));
      await fake.route(['POST /api/permissions/approvals/{id}/approve'], r => {
        assert.equal(r.params.id, edit.id);
        assert.deepEqual(r.request().postDataJSON(), {reviewed_hash: hash});
        edit.state = 'approved';
        return json(r, {id: edit.id, state: edit.state});
      });
      await other.page.goto(`${t.BASE}?project=${encodeURIComponent(t.data.projectId)}`);
      await other.page.locator('#view-settings').click();
      await other.page.locator('.cc-nav').getByRole('button', {name: 'Tool permissions', exact: true}).click();
      const card = other.page.locator('[data-approval="live-edit"]');
      await card.getByRole('button', {name: 'Approve', exact: true}).click();
      await card.getByRole('button', {name: 'Confirm approve'}).click();
      await other.page.locator('.note.ok', {hasText: 'Approved agent_edit'}).waitFor();
      await S.send(t, 'chat', 'approval_resolved', {request_id: edit.id, state: edit.state, transcript_session: session});
      const summary = item.locator('summary');
      await summary.waitFor();
      assert.match(await summary.innerText(), /approved/i);
      assert.doesNotMatch(await summary.innerText(), /untrusted stream/);
      assert.deepEqual(reads, []);
      await summary.press('Enter');
      const preview = item.getByLabel('Exact agent change');
      await preview.waitFor({timeout: 4000}).catch(async error => {
        throw new Error(`${error.message}\nRow: ${await item.innerText()}`);
      });
      assert.equal(await preview.innerText(), JSON.stringify(edit.proposal, null, 2));
      assert.deepEqual(reads, [[session, edit.id]]);
      await t.page.locator('.c-head [data-zen-toggle]').click();
      await summary.press('Enter');
      await preview.waitFor();
      assert.equal(await preview.innerText(), JSON.stringify(edit.proposal, null, 2));
      assert.deepEqual(reads, [[session, edit.id], [session, edit.id]]);
    } finally {
      await other.page.close();
    }
  }},
  {...bothScreens, viewports: ['desktop'], name: 'Recorded Chat: a decided approval stays compact through reload', fn: async t => {
    const session = 'ses-agent-change-history';
    const edit = {...row('historical-edit', 'agent_edit', t.data.projectId), state: 'approved'};
    let signedIn = true;
    const auth = controller(t.page, 'agent-change');
    await auth.route(['GET /api/auth/state'], r => json(r, {required: false, env_forced: false, has_users: true,
      route_hints: null, principal: signedIn ? {id: 'agent-tester', name: 'Agent tester', role: 'operator'} : null}));
    await auth.route(['POST /api/auth/logout'], r => { signedIn = false; return json(r, {ok: true}); });
    H.fakeChat(t, {sessions: [H.SESS(session, 'Agent change history', 'completed')], transcript: {[session]: [
      {at: edit.created_at, role: 'user', text: 'Edit the reviewer.'},
      {at: edit.created_at, role: 'tool_approval', text: JSON.stringify({request_id: edit.id, name: edit.tool, arguments: {name: 'reviewer'}, state: 'approved', transcript_session: session})},
      {at: edit.created_at, role: 'assistant', text: 'Done.'},
    ]}});
    let reads = 0;
    await controller(t.page, 'agent-change').route(['GET /api/sessions/{session}/approvals/{id}/review'], r => {
      reads++;
      return json(r, edit);
    });
    await H.chatOpen(t);
    await H.pick(t, 'Record in session', /Agent change history/);
    const card = t.page.locator('[data-chat-approval="historical-edit"]');
    await card.locator('summary').waitFor();
    await t.page.reload();
    if (!(await card.count())) await H.pick(t, 'Record in session', /Agent change history/);
    await card.locator('summary').waitFor();
    assert.equal(await card.getByLabel('Exact agent change').isVisible(), false);
    assert.equal(reads, 0, 'loading a transcript does not load the exact preview');
    await card.locator('summary').press('Enter');
    await card.getByLabel('Exact agent change').waitFor();
    assert.equal(await card.getByLabel('Exact agent change').innerText(), JSON.stringify(edit.proposal, null, 2));
    assert.equal(reads, 1);
    await t.page.locator('[data-user-btn]').click();
    await t.page.locator('[data-sign-out]').click();
    await card.getByLabel('Exact agent change').waitFor({state: 'detached'});
    assert.equal(await t.page.getByText('Old prompt', {exact: false}).count(), 0);
    assert.equal(reads, 1);
  }},
  {...bothScreens, needs: ['cards'], name: 'Card run: an edit requires the same signed-in review', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const seed = t.data.cards.find(c => c.status !== 'archived'), card = {...seed, status: 'running'};
    const edit = row('card-edit', 'agent_edit', t.data.projectId);
    const calls = await pending(t, [edit]); await t.page.addInitScript(S.installStreams);
    await controller(t.page, 'agent-change').route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await t.open(); await t.openDrawer(card.title); await t.inspect('Execution'); await S.streamReady(t, 'card');
    await S.send(t, 'card', 'approval', {id: 'call', request_id: edit.id, name: edit.tool, arguments: {scope: 'project', name: 'reviewer'}});
    const item = t.page.locator('[data-card-approval="card-edit"]');
    await item.getByLabel('Exact agent change').waitFor();
    await item.scrollIntoViewIfNeeded(); await t.shot(`card-agent-edit-${t.vpName}.png`);
    assert.deepEqual(await item.locator('pre').allTextContents(), [JSON.stringify(edit.proposal, null, 2)]);
    await item.getByRole('button', {name: 'Approve'}).press('Enter');
    const disclosure = item.locator('summary');
    await disclosure.waitFor();
    assert.match(await disclosure.innerText(), /agent_edit[\s\S]*approved/i);
    await disclosure.press('Enter');
    await item.getByLabel('Exact agent change').waitFor();
    assert.deepEqual(calls, [['card-edit', {remember: 'once', reviewed_hash: hash}]]);
  }}
]);
