// 1.09: durable approvals are explicit. "Always for this project" names tool, agent, project and duration before it is sent;
// Once stays one step. A local review approval says it completes the card without publication and needs a confirmation.
// Every write is a browser fixture, so the read-only pass sends nothing to the controller.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'approval-grant');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow} = H;
const S = require('./m781.cjs').streamHelpers;

const at = '2026-12-01T00:00:00Z';
const OPTIONS = ['once', 'session', 'project'];
const focused = (t, selector) => t.page.evaluate(s => !!document.activeElement?.closest(s), selector);

async function liveCard(t, rows) {
  const seed = t.data.cards.find(c => c.status !== 'archived');
  if (!seed) throw new Skip('needs a card');
  const card = {...seed, status: 'running'}, state = {rows, calls: [], reads: 0};
  await fake(t.page).route(['GET /api/permissions/pending'], r => { state.reads++; return json(r, state.rows); });
  await fake(t.page).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => {
    state.calls.push([r.params.id, r.request().postDataJSON()]);
    state.rows = state.rows.filter(row => row.id !== r.params.id);
    return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'});
  });
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
  await t.page.addInitScript(S.installStreams);
  await t.open(); await t.openDrawer(card.title); await t.inspect('Execution'); await S.streamReady(t, 'card');
  return state;
}
const pendingRow = (id, project) => ({id, agent: 'reviewer', tool: 'bash', state: 'pending', arguments_hash: 'sha256:' + id, created_at: at,
  project, session: 'ses-card', resources: [{command: 'ls -la'}], remember_options: OPTIONS});
const ask = (t, id) => S.send(t, 'card', 'approval', {id: 'call-' + id, request_id: id, name: 'bash', arguments: {command: 'ls -la'},
  resources: [{command: 'ls -la'}], remember_options: OPTIONS});

// ---- review mocks (same shapes as m779) ----
const patch = 'diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,1 +1,1 @@\n-a\n+b\n';
async function reviewCard(t, {policy, child = false}) {
  const fixture = t.data.cards.find(c => c.status === 'review');
  if (!fixture) throw new Skip('needs a seeded review card');
  const card = {...fixture, ...(child ? {parent_id: 'card-parent', owner: 'builder'} : {})}, calls = [];
  const state = {attempt_id: 'attempt-1', patch, truncated: false, checks: {regression: 'passed', base: 'passed', candidate_revision: 'a'.repeat(40)},
    attempts: [{id: 'attempt-1', number: 1}], comments: [], history: [], publish_policy: policy, publish_requested: null, manual_rework: false};
  const cardPath = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${cardPath}`});
  await fake(t.page).json('GET /api/projects/{project}/forge/upstreams', []);
  const gate = {hold: null, held: null};
  await fake(t.page).route(['POST /api/cards/{card}/review/approve', 'GET /api/cards/{card}/review/comments'], async r => {
    if (r.request().method() === 'GET') {
      // While a hold is set, every review read waits for it, so no newer read can answer first with older data.
      if (gate.hold) { gate.held?.(); await gate.hold; }
      return json(r, state);
    }
    calls.push(r.request().postDataJSON());
    if (gate.refuse) return json(r, {error: 'Review refused'}, 409);
    state.history.push({kind: 'review.approved', at, attempt_id: 'attempt-1', reviewer: 'Rae', note: ''});
    card.status = 'done';
    return json(r, card);
  }, {url: `**${cardPath}/review/**`});
  await t.open(); await t.openDrawer(card.title); await t.inspect('Decision');
  const region = t.page.getByRole('region', {name: 'Review', exact: true});
  await region.locator('summary').filter({hasText: 'Candidate diff'}).waitFor();
  return {region, calls, card, state, gate};
}

// ---- recorded transcript: two runs whose approval sits at the same row position (t_f72b10cd) ----
const SES = (id, created, status) => ({id, agent: 'reviewer', project: '', profile_id: 'general', goal: 'card run', status, created_at: created, updated_at: created});
const approvalEntry = (id, command) => ({at, role: 'tool_approval', text: JSON.stringify({request_id: id, name: 'bash', arguments: {command},
  resources: [{command}], remember_options: OPTIONS})});
async function transcriptCard(t) {
  const seed = t.data.cards.find(c => !['running', 'archived'].includes(c.status));
  if (!seed) throw new Skip('needs a card that is not running');
  const card = {...seed}, project = t.data.projectId;
  const runs = {'ses-new': [{at, role: 'user', text: 'Clean up.'}, approvalEntry('apr-a', 'ls -la')],
    'ses-old': [{at, role: 'user', text: 'Clean up.'}, approvalEntry('apr-b', 'rm -rf build')]};
  const sessions = [{...SES('ses-new', '2026-12-01T11:00:00Z', 'running'), project}, {...SES('ses-old', '2026-12-01T10:00:00Z', 'running'), project}];
  const state = {rows: [pendingRow('apr-a', project), pendingRow('apr-b', project)], calls: []};
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
  await fake(t.page).json('GET /api/sessions', sessions);
  await fake(t.page).route(['GET /api/cards/{card}/transcript'], r => {
    const id = new URL(r.request().url()).searchParams.get('session') || 'ses-new';
    return json(r, {session: sessions.find(x => x.id === id), runs: ['ses-new', 'ses-old'], entries: runs[id]});
  }, {url: new RegExp(`/api/cards/${card.id}/transcript(\\?.*)?$`)});
  await fake(t.page).route(['GET /api/permissions/pending'], r => json(r, state.rows));
  await fake(t.page).route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => {
    state.calls.push([r.params.id, r.request().postDataJSON()]);
    return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'});
  });
  await t.open(); await t.openDrawer(card.title); await t.inspect('Execution');
  const tr = t.page.locator('[data-card-transcript]');
  await tr.locator('[data-transcript-count]').waitFor();
  if ((await tr.getAttribute('open')) === null) await tr.locator(':scope > summary').click();
  await tr.locator('[data-card-approval="apr-a"]').waitFor();
  const olderRun = async () => {
    await H.openCombo(t, 'Run');
    await t.page.locator('ul[role=listbox]').getByRole('option', {name: /Run 1/}).click();
    await tr.locator('[data-card-approval="apr-b"]').waitFor();
  };
  return {tr, state, olderRun};
}

const VP = ['desktop', 'mobile'];
module.exports = suite('approval-grant', [
  {name: 'card run: Always for this project names tool, agent, project and duration; Cancel and Escape send nothing; confirm sends one project grant', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const project = t.data.projectId, label = t.data.projects.find(p => p.id === project)?.name || project;
    const st = await liveCard(t, [pendingRow('apr-grant', project)]);
    await ask(t, 'apr-grant');
    const item = t.page.locator('[data-card-approval="apr-grant"]');
    await item.getByLabel('Approve for').selectOption('project');
    const approve = item.locator('[data-approve]');
    await approve.focus(); await t.page.keyboard.press('Enter');
    const panel = item.locator('[data-grant-confirm]');
    await panel.locator('[data-grant-text]').waitFor();
    const text = await panel.innerText();
    assert.ok(text.includes(`Always allow bash for agent reviewer in project ${label}`), text);
    assert.match(text, /listed resources only/);
    assert.match(text, /stays until an Admin removes it in Control Center → Tool permissions, agent reviewer/);
    assert.equal(await approve.getAttribute('aria-expanded'), 'true');
    assert.ok(await focused(t, '[data-grant-confirm]'), 'focus moves to the confirmation');
    assert.deepEqual(st.calls, [], 'the first press sends nothing');
    await panel.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`grant-confirm-${t.vpName}.png`);
    // Cancel: nothing sent, focus returns to Approve.
    await panel.getByRole('button', {name: 'Cancel', exact: true}).press('Enter');
    await panel.waitFor({state: 'detached'});
    assert.ok(await focused(t, '[data-approve]'), 'Cancel returns focus to Approve');
    // Escape closes only the confirmation; the drawer stays open.
    await t.page.keyboard.press('Enter'); await panel.locator('[data-grant-text]').waitFor();
    await t.page.keyboard.press('Escape'); await panel.waitFor({state: 'detached'});
    assert.ok(await t.page.getByRole('complementary', {name: 'Card inspector'}).isVisible(), 'Escape keeps the inspector open');
    // Changing the scope closes an open confirmation.
    await approve.click(); await panel.locator('[data-grant-text]').waitFor();
    await item.getByLabel('Approve for').selectOption('session'); await panel.waitFor({state: 'detached'});
    assert.deepEqual(st.calls, [], 'cancel, Escape and a scope change send nothing');
    await item.getByLabel('Approve for').selectOption('project');
    await approve.click();
    await panel.getByRole('button', {name: 'Confirm approve for this project'}).click();
    await item.locator('summary').waitFor();
    assert.match(await item.locator('summary').innerText(), /approved[\s\S]*remembered/i);
    assert.deepEqual(st.calls, [['apr-grant', {remember: 'project'}]]);
  }},
  {name: 't_f72b10cd transcript: an open project-grant confirmation does not follow its row to another request', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {tr, state, olderRun} = await transcriptCard(t);
    const row = tr.locator('[data-card-approval]');
    await row.getByLabel('Approve for').selectOption('project');
    await row.locator('[data-approve]').click();
    await row.locator('[data-grant-text]').waitFor();
    assert.match(await row.locator('[data-grant-confirm]').innerText(), /Always allow bash for agent reviewer/);
    await olderRun();
    assert.match(await row.getAttribute('data-card-approval'), /^apr-b$/, 'the same row now shows the older request');
    assert.equal(await row.locator('[data-grant-confirm]').count(), 0, 'the confirmation for apr-a is gone');
    assert.equal(await row.getByLabel('Approve for').inputValue(), 'once', 'the durable scope does not carry over');
    assert.deepEqual(state.calls, []);
    await row.locator('[data-approve]').click(); await row.locator('summary').waitFor();
    assert.deepEqual(state.calls, [['apr-b', {remember: 'once'}]], 'only an explicit choice on the new request is sent');
    await noOverflow(t); await t.shot(`grant-transcript-${t.vpName}.png`);
  }},
  {name: 't_f72b10cd transcript: a local decision does not mark another request as decided', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {tr, state, olderRun} = await transcriptCard(t);
    const row = tr.locator('[data-card-approval]');
    await row.locator('[data-approve]').click(); await row.locator('summary').waitFor();
    assert.match(await row.locator('summary').innerText(), /approved/);
    await olderRun();
    await row.locator('[data-approve]').waitFor();
    assert.equal(await row.locator('summary').count(), 0, 'apr-b is still pending');
    assert.equal(await row.getByRole('button', {name: 'Deny', exact: true}).isEnabled(), true);
    assert.deepEqual(state.calls, [['apr-a', {remember: 'once'}]]);
  }},
  {name: 't_f72b10cd Tool permissions lists the implicit card worker, where its project grants are revoked', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    H.fakePerm(t, {agents: ['reviewer']});
    await H.cc(t, 'Tool permissions');
    await H.openCombo(t, 'Agent');
    const options = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts();
    assert.deepEqual(options.map(x => x.split('\n')[0]), ['orchestrator', 'reviewer', 'worker']);
    assert.match(options[2], /card worker without a definition/);
    await t.page.locator('ul[role=listbox]').getByRole('option', {name: /^worker/}).click();
    await t.page.locator('[data-saved-state]').first().waitFor();
  }},
  {name: 'card run: Once and This session stay one step and read no grant target', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const st = await liveCard(t, [pendingRow('apr-once', t.data.projectId), pendingRow('apr-session', t.data.projectId)]);
    await ask(t, 'apr-once'); await ask(t, 'apr-session');
    const once = t.page.locator('[data-card-approval="apr-once"]'), session = t.page.locator('[data-card-approval="apr-session"]');
    await once.locator('[data-approve]').waitFor();
    const reads = st.reads;
    assert.equal(await once.locator('[data-approve]').getAttribute('aria-expanded'), null);
    await once.locator('[data-approve]').click(); await once.locator('summary').waitFor();
    await session.getByLabel('Approve for').selectOption('session');
    await session.locator('[data-approve]').click(); await session.locator('summary').waitFor();
    assert.deepEqual(st.calls, [['apr-once', {remember: 'once'}], ['apr-session', {remember: 'session'}]]);
    assert.equal(st.reads, reads, 'one-shot approvals read no grant target');
    assert.equal(await t.page.locator('[data-grant-confirm]').count(), 0);
  }},
  {name: 'card run: a request that no longer offers a project grant cannot be confirmed', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const st = await liveCard(t, []);
    await ask(t, 'apr-gone');
    const item = t.page.locator('[data-card-approval="apr-gone"]');
    await item.getByLabel('Approve for').selectOption('project');
    await item.locator('[data-approve]').click();
    const panel = item.locator('[data-grant-confirm="missing"]');
    await panel.getByRole('alert').waitFor();
    assert.match(await panel.innerText(), /no longer offers a project grant/);
    assert.ok(await panel.getByRole('button', {name: 'Confirm approve for this project'}).isDisabled());
    assert.deepEqual(st.calls, []);
  }},
  {name: 'review: Local patch only says it completes the card without publication and needs a confirmation', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {region, calls} = await reviewCard(t, {policy: 'patch_only'});
    const note = region.locator('[data-local-completion]');
    assert.match(await note.innerText(), /Local completion: approval moves the card to Done[\s\S]*Local patch only[\s\S]*No branch is pushed and no forge is contacted/);
    const approve = region.getByRole('button', {name: 'Approve', exact: true});
    await approve.scrollIntoViewIfNeeded(); await approve.press('Enter');
    assert.deepEqual(calls, [], 'the first press sends nothing');
    const confirm = region.getByRole('button', {name: 'Confirm local completion'});
    await confirm.waitFor(); await noOverflow(t);
    await confirm.evaluate(el => Promise.all(el.getAnimations().map(a => a.finished)));
    await t.shot(`review-local-${t.vpName}.png`);
    // Moving focus away cancels.
    await region.getByRole('textbox', {name: 'Approval note (optional)'}).focus();
    await approve.waitFor();
    assert.deepEqual(calls, []);
    await approve.click(); await confirm.click();
    await region.locator('[data-local-completion]').waitFor({state: 'detached'});
    assert.deepEqual(calls, [{attempt_id: 'attempt-1', publish_policy: 'patch_only', note: ''}]);
  }},
  {name: '2.09 review: a refusal never records success; one explicit retry records one approval after refresh', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {region, calls, gate} = await reviewCard(t, {policy: 'patch_only'});
    const approve = async () => {
      await region.getByRole('button', {name: 'Approve', exact: true}).click();
      await region.getByRole('button', {name: 'Confirm local completion'}).click();
    };
    gate.refuse = true;
    await approve();
    await region.getByRole('alert').waitFor();
    await t.inspect('Overview');
    const log = t.page.getByRole('list', {name: 'Action log of this tab'});
    assert.equal(await log.locator('[data-tone=ok]').count(), 0);
    assert.equal(calls.length, 1);
    gate.refuse = false;
    await t.inspect('Decision');
    await approve();
    await region.locator('[data-local-completion]').waitFor({state: 'detached'});
    await t.inspect('Overview');
    assert.equal(await log.locator('[data-tone=ok]').count(), 1);
    assert.match(await log.innerText(), /Review approved/);
    assert.equal(calls.length, 2);
  }},
  {name: 't_f72b10cd review: an armed local approval does not carry over to a new attempt', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {region, calls, state, gate} = await reviewCard(t, {policy: 'patch_only'});
    const approve = region.getByRole('button', {name: 'Approve', exact: true});
    await approve.scrollIntoViewIfNeeded();
    // Hold the next review read (the 5 s board poll), arm while it waits, then answer it with a new attempt.
    // The answer arrives well inside the 5 s disarm timer, so only the attempt change can disarm the button.
    let release; gate.hold = new Promise(resolve => { release = resolve; });
    const held = new Promise(resolve => { gate.held = resolve; });
    await held;
    await approve.press('Enter');
    await region.getByRole('button', {name: 'Confirm local completion'}).waitFor();
    Object.assign(state, {attempt_id: 'attempt-2', attempts: [{id: 'attempt-1', number: 1}, {id: 'attempt-2', number: 2}],
      checks: {...state.checks, candidate_revision: 'b'.repeat(40)}});
    const armedAt = Date.now();
    gate.hold = null; release();
    await region.getByText('Attempt 2 (current)', {exact: true}).waitFor();
    assert.ok(Date.now() - armedAt < 4000, 'checked before the disarm timer');
    assert.equal(await region.getByRole('button', {name: 'Confirm local completion'}).count(), 0, 'the armed approval for attempt-1 is gone');
    await approve.waitFor();
    assert.deepEqual(calls, []);
  }},
  {name: 'review: a delegated child under a network policy is a local completion, not a publication', viewports: ['desktop'], needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {region, calls} = await reviewCard(t, {policy: 'draft_pr', child: true});
    assert.match(await region.locator('[data-local-completion]').innerText(), /delegated child card; its parent card publishes the work/);
    assert.equal(await region.getByRole('combobox', {name: 'Secondary destination'}).count(), 0);
    assert.doesNotMatch(await region.innerText(), /Approval requests publication/);
    await region.getByRole('button', {name: 'Approve', exact: true}).click();
    await region.getByRole('button', {name: 'Confirm local completion'}).click();
    await region.locator('[data-local-completion]').waitFor({state: 'detached'});
    assert.deepEqual(calls, [{attempt_id: 'attempt-1', publish_policy: 'draft_pr', note: ''}]);
  }},
]);
