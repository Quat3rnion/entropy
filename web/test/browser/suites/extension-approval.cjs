// Slice 5: the Web approval surface for agent-proposed extension changes.
// An Operator must see a pending proposal's exact preview in Control Center >
// Tool permissions and approve or reject it through the existing decision
// route. Fixtures are contract-checked fakes of GET /api/permissions/pending
// and the approve/deny routes, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const hash = 'a'.repeat(64);
const digest = 'b'.repeat(64);
const bothScreens = {viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true};

// A pending request row exactly as GET /api/permissions/pending returns it for
// an exact-approval extension proposal: the proposal is the nine-key preview,
// arguments_hash is its digest, and the request can only be decided once.
function row(id, tool, proposal, projectId) {
  return {id, agent: 'orchestrator', tool, state: 'pending', created_at: '2026-12-10T00:00:00Z',
    arguments_hash: hash, proposal, project: projectId, remember_options: ['once'], resources: []};
}
function skillAdd(projectId) {
  return {kind: 'skill_add', name: 'review-skill', scope: 'project', project_id: projectId, before_revision: hash,
    source: {kind: 'hub', source_id: 'src-1', entry_id: 'entry-1'}, content_digest: digest, before: null,
    after: {id: 'ext-1', kind: 'skill', name: 'review-skill', source: 'proposal:hub:src-1:entry-1', scope: 'user', status: 'available', trusted: false, config: {instructions: 'Review the thing.', files: {}}, note: '', installed_at: null}};
}
function pluginAdd() {
  return {kind: 'plugin_add', name: 'review-plugin', scope: 'global', project_id: null, before_revision: hash,
    source: {kind: 'local', path: '/srv/packages/review-plugin'}, content_digest: digest, before: null,
    after: {manifest: {id: 'review-plugin', name: 'Review Plugin', version: '1.0.0', description: '', capabilities: [], scope: {type: 'global'}, settings: []},
      config: {}, enabled: false, trusted: false, status: 'proposed',
      package: {runtime: 'lua', revision: digest, artifact_sha256: 'd'.repeat(64), requested_capabilities: [], panels: []}}};
}
function mcpStdio() {
  return {kind: 'mcp_add', name: 'review-mcp', scope: 'global', project_id: null, before_revision: hash,
    source: {kind: 'stdio', command: 'review-mcp-server', args: ['--verbose'], env_names: ['REVIEW_TOKEN', 'HOME']},
    content_digest: digest, before: null,
    after: {id: 'ext-2', kind: 'mcp', name: 'review-mcp', source: 'proposal:mcp', scope: 'user', status: 'available', trusted: false, config: {command: 'review-mcp-server'}, note: '', installed_at: null}};
}
async function pending(t, rows) {
  const calls = [];
  const fake = controller(t.page, 'extension-approval');
  await fake.route(['GET /api/permissions/pending'], r => json(r, rows));
  await fake.route(['POST /api/permissions/approvals/{id}/approve', 'POST /api/permissions/approvals/{id}/deny'], r => {
    calls.push([r.params.id, r.request().postDataJSON()]);
    return json(r, {id: r.params.id, state: r.op.key.endsWith('/approve') ? 'approved' : 'denied'});
  });
  return calls;
}

module.exports = suite('extension-approval', [
  {...bothScreens, name: 'Control Center: an Operator reviews and approves an exact skill proposal', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const pid = t.data.projectId;
    const skill = row('skill-add', 'skill_add', skillAdd(pid), pid);
    const calls = await pending(t, [skill]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="skill-add"]');
    await card.scrollIntoViewIfNeeded();
    await t.shot(`ext-approval-skill-${t.vpName}.png`);
    // The honest preview: kind, scope/project, source and the content digest.
    await card.getByRole('heading', {name: 'Proposed project skill: review-skill'}).waitFor();
    const review = card.locator('[data-extension-review]');
    assert.match(await review.innerText(), /skill · staging/i);
    assert.match(await review.innerText(), /project/);
    assert.match(await review.innerText(), /Skills Hub source src-1, catalogue entry entry-1/);
    assert.match(await review.innerText(), new RegExp(digest));
    assert.match(await card.innerText(), /stages the skill untrusted and not enabled/);
    // The exact preview the approval binds to is inspectable.
    const exact = card.locator('[data-extension-exact]');
    await exact.locator('summary').click();
    assert.deepEqual(JSON.parse(await exact.locator('pre').innerText()), skill.proposal);
    // Approve is a two-step confirm and sends the reviewed hash, once only.
    const approve = card.getByRole('button', {name: 'Approve', exact: true});
    await approve.press('Enter');
    assert.deepEqual(calls, [], 'the first press only arms the confirmation');
    await card.getByRole('button', {name: 'Confirm approve'}).press('Enter');
    await t.page.locator('.note.ok', {hasText: 'Approved skill_add for orchestrator.'}).waitFor();
    assert.deepEqual(calls, [['skill-add', {remember: 'once', reviewed_hash: hash}]]);
    await H.noOverflow(t);
  }},
  {...bothScreens, name: 'Control Center: an Operator rejects a plugin proposal that stages disabled and untrusted', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const pid = t.data.projectId;
    const plugin = row('plugin-add', 'plugin_add', pluginAdd(), pid);
    const calls = await pending(t, [plugin]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="plugin-add"]');
    await card.scrollIntoViewIfNeeded();
    await t.shot(`ext-approval-plugin-${t.vpName}.png`);
    await card.getByRole('heading', {name: 'Proposed global plugin: review-plugin'}).waitFor();
    const review = card.locator('[data-extension-review]');
    // The plugin facts and the staged-state honesty the task requires.
    assert.match(await review.innerText(), /plugin · staging/i);
    assert.match(await review.innerText(), /review-plugin/);
    assert.match(await review.innerText(), /global/);
    assert.match(await review.innerText(), /lua/);
    assert.match(await card.innerText(), /stages the package DISABLED and untrusted: no build, no connect, nothing runs/i);
    assert.match(await review.innerText(), new RegExp('/srv/packages/review-plugin'));
    await card.getByRole('button', {name: /^Deny/}).press('Enter');
    await t.page.locator('.note.ok', {hasText: 'Denied plugin_add for orchestrator.'}).waitFor();
    assert.deepEqual(calls, [['plugin-add', {}]]);
    await H.noOverflow(t);
  }},
  {...bothScreens, name: 'Control Center: an MCP stdio proposal shows environment variable NAMES only', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const pid = t.data.projectId;
    const mcp = row('mcp-add', 'mcp_add', mcpStdio(), pid);
    await pending(t, [mcp]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="mcp-add"]');
    await card.scrollIntoViewIfNeeded();
    await t.shot(`ext-approval-mcp-${t.vpName}.png`);
    await card.getByRole('heading', {name: 'Proposed global MCP server: review-mcp'}).waitFor();
    const review = card.locator('[data-extension-review]');
    assert.match(await review.innerText(), /review-mcp-server/);
    assert.match(await review.innerText(), /REVIEW_TOKEN, HOME/);
    // No secret value is ever shown: the registration carries names, not values.
    assert.doesNotMatch(await card.innerText(), /sk-|ghp_|glpat-|Bearer|password/i);
    await H.noOverflow(t);
  }},
  {...bothScreens, viewports: ['desktop'], name: 'Control Center: a tampered proposal disables Approve but keeps Deny', fn: async t => {
    await H.agentAuth(t, 'operator', false);
    const pid = t.data.projectId;
    // A skill add carrying a remote source: the wrong shape for skill_add, so
    // the controller would refuse the decision and the panel must not offer it.
    const tampered = row('tampered', 'skill_add', {...skillAdd(pid), source: {kind: 'remote_git', url: 'https://x.test/r.git', revision: 'c'.repeat(40)}}, pid);
    const calls = await pending(t, [tampered]);
    await H.cc(t, 'Tool permissions');
    const card = t.page.locator('[data-approval="tampered"]');
    await card.scrollIntoViewIfNeeded();
    await t.shot(`ext-approval-tampered-${t.vpName}.png`);
    await card.getByText(/did not provide a complete extension proposal/).waitFor();
    assert.ok(await card.getByRole('button', {name: 'Approve', exact: true}).isDisabled());
    assert.ok(await card.getByRole('button', {name: /^Deny/}).isEnabled());
    await card.getByRole('button', {name: /^Deny/}).press('Enter');
    await t.page.locator('.note.ok', {hasText: 'Denied skill_add for orchestrator.'}).waitFor();
    assert.deepEqual(calls, [['tampered', {}]]);
  }}
]);