const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const viewports = ['desktop', 'mobile'];
const registry = '/api/acp/agents/{name}', prompt = '/api/projects/{project}/acp/prompt';
const helpers = require('./orchestrator.cjs').helpers;
const button = (t, name) => t.page.getByRole('button', {name, exact: true});
const fake = t => controller(t.page, 'acp');

async function open(t) {
  await t.open({view: 'sessions'});
  await t.page.locator('#st-sessions').press('ArrowRight');
  assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'ACP');
}

module.exports = suite('acp', [
  {name: 'ACP requires sign-in even when panel sign-in is optional', viewports, needs: ['project'], fn: async t => {
    await fake(t).json('GET /api/acp/agents', []);
    await open(t);
    await t.page.getByText(/No agents registered/).waitFor();
    await t.page.locator('[data-acp-empty]').getByText(/administrator/i).waitFor({timeout: 2000});
    assert.equal(await button(t, 'Set up an ACP agent').count(), 0);
    assert.ok(await t.page.getByRole('button', {name: 'Register agent'}).isDisabled());
    assert.ok(await t.page.getByRole('button', {name: 'Start session'}).isDisabled());
    await t.shot(`acp-empty-${t.vpName}.png`);
  }},
  {name: 'ACP registration, prompt, live transcript, resume and Stop', viewports, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const F = fake(t), page = t.page, id = 'ses-acp', at = '2026-12-01T10:00:00Z';
    const rows = [], sessions = [], transcript = [], requests = [];
    const hints = require('../../fixtures/controller-route-hints.json').roles.admin.hints;
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'admin', name: 'Admin', role: 'admin'}, route_hints: [...hints,
        {method: 'PUT', path: registry, allowed: true}, {method: 'DELETE', path: registry, allowed: true},
        {method: 'POST', path: prompt, allowed: true}]});
    await F.route('GET /api/acp/agents', r => json(r, rows));
    await F.route(`PUT ${registry}`, r => {
      assert.equal(r.params.name, 'test-agent');
      rows[0] = r.request().postDataJSON();
      return json(r, rows[0]);
    });
    await F.route(`DELETE ${registry}`, r => {
      assert.equal(r.params.name, 'test-agent');
      rows.pop();
      return json(r, {deleted: true});
    });
    helpers.fakeChat(t, {sessions, transcript: {[id]: transcript}});
    await F.json('GET /api/sessions/{session}/injections', []);
    await F.route(`POST ${prompt}`, r => {
      assert.equal(r.params.project, t.data.projectId);
      requests.push(r.request().postDataJSON());
      sessions[0] = {...helpers.SESS(id, 'Check changes', 'running'), agent: 'test-agent'};
      transcript.push({role: 'acp_session', at, text: '{"load_session":true}'});
      return json(r, {session_id: id}, 202);
    });
    await F.route('POST /api/sessions/{session}/inject', r => {
      assert.equal(r.params.session, id);
      assert.deepEqual(r.request().postDataJSON(), {kind: 'stop'});
      sessions[0].status = 'stopped';
      return json(r, {id: 'stop', session_id: id, kind: 'stop', state: 'delivered', created_at: at, text: ''}, 201);
    });
    await t.open({view: 'sessions'});
    await page.locator('#sess-q').fill('previous search');
    await page.getByRole('button', {name: /^Archived/}).first().click();
    await page.locator('#st-acp').click();
    await button(t, 'Set up an ACP agent').click({timeout: 2500});
    assert.equal(await page.evaluate(() => document.activeElement.id), 'acp-name');
    await page.keyboard.type('test-agent');
    await page.keyboard.press('Tab');
    await page.keyboard.type('example');
    await button(t, 'Add argument').click();
    await page.getByLabel('Argument 1', {exact: true}).fill('two words');
    const env = page.getByLabel(/Environment variable names/);
    await env.fill('INVALID=value');
    assert.ok(await button(t, 'Save agent').isDisabled());
    await env.fill('EXAMPLE_KEY');
    await t.shot(`acp-edit-${t.vpName}.png`);
    await button(t, 'Save agent').click();
    await button(t, 'Edit').click();
    assert.deepEqual(rows[0], {name: 'test-agent', command: 'example', args: ['two words'], env_names: ['EXAMPLE_KEY']});
    await page.getByLabel('Executable').fill('example-agent');
    await button(t, 'Save agent').click();
    await button(t, 'Edit').waitFor();
    assert.equal(rows[0].command, 'example-agent');
    await helpers.pick(t, 'ACP agent', /test-agent/);
    await page.getByLabel('Prompt', {exact: true}).fill('Check changes');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`acp-${t.vpName}.png`);
    await button(t, 'Start session').click();
    await page.locator('[data-detail-status][data-session=running]').waitFor();
    assert.equal(await page.locator('#sess-q').inputValue(), 'previous search');
    assert.equal(await page.getByRole('combobox', {name: 'Scope', exact: true}).inputValue(), 'project');
    assert.equal(await page.getByRole('group', {name: 'Session filter'}).getByRole('button', {name: /^Archived/}).getAttribute('aria-pressed'), 'true');
    assert.deepEqual(requests, [{agent: 'test-agent', prompt: 'Check changes'}]);
    transcript.push({role: 'assistant', at, text: 'Checks finished.'});
    sessions[0].status = 'completed';
    await page.locator('ol.transcript').getByText('Checks finished.').waitFor({timeout: 7000});
    assert.equal(await page.getByText('Steer or queue a message').count(), 0);
    await page.getByLabel('Follow-up prompt').fill('Check again');
    await t.shot(`acp-resume-${t.vpName}.png`);
    await button(t, 'Resume session').click();
    await button(t, 'Stop session').click();
    await button(t, 'Confirm stop').click();
    await page.locator('[data-detail-status][data-session=stopped]').waitFor();
    assert.deepEqual(requests[1], {agent: 'test-agent', prompt: 'Check again', session_id: id});
    await page.locator('#st-acp').click();
    await button(t, 'Delete').click();
    await button(t, 'Confirm delete').click();
    await page.getByText(/No agents registered/).waitFor();
    assert.deepEqual(rows, []);
  }}
]);
