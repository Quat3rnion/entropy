const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const viewports = ['desktop', 'mobile'];
const registry = '/api/acp/agents/{name}', prompt = '/api/projects/{project}/acp/prompt';
const models = '/api/projects/{project}/acp/models';
const helpers = require('./orchestrator.cjs').helpers;
const button = (t, name) => t.page.getByRole('button', {name, exact: true});
const fake = t => controller(t.page, 'acp');

async function open(t) {
  await fake(t).json('GET /api/board/meta', {project: t.data.projectId, total: 0, cards: {}});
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
    assert.ok(await button(t, 'Load models').isDisabled());
    await t.shot(`acp-empty-${t.vpName}.png`);
  }},
  {name: 'ACP model lookup follows the agent and profile and never silently replaces a selection', viewports, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const F = fake(t), {page} = t, calls = [], prompts = [];
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.operator.hints;
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'op', name: 'Operator', role: 'operator'}, route_hints: hints});
    await F.json('GET /api/acp/agents', ['first', 'second'].map(name => ({name, command: 'example', args: [], env_names: []})));
    await F.json('GET /api/projects/{project}/profiles', {profiles: [{id: 'audit', name: 'Auditor', skill_ids: []}], schedules: []});
    let release;
    const delayed = new Promise(resolve => release = resolve);
    const choices = [{id: 'fast', name: 'Fast'}, {id: 'deep', name: 'Detailed', description: 'Review ' + 'x'.repeat(150)}];
    await F.route(`POST ${models}`, async r => {
      assert.equal(r.params.project, t.data.projectId);
      calls.push(r.request().postDataJSON());
      if (calls.length === 1) {
        await delayed;
        return json(r, {models: [{id: 'old', name: 'Obsolete'}], current_model_id: 'old'});
      }
      if (calls.length === 4) return json(r, {error: 'Agent offline'}, 400);
      return json(r, {models: calls.length === 3 ? [] : choices, current_model_id: calls.length === 3 ? null : 'fast'});
    });
    await F.route(`POST ${prompt}`, r => {
      prompts.push(r.request().postDataJSON());
      return json(r, {error: 'Agent refused the prompt'}, 400);
    });
    await open(t);
    const load = button(t, 'Load models'), send = button(t, 'Start session');
    const model = page.getByRole('combobox', {name: 'ACP model'}), draft = page.getByLabel('Prompt', {exact: true});
    assert.ok(await load.isDisabled());
    await helpers.pick(t, 'ACP agent', /first/);
    await draft.fill('Keep this draft');
    assert.deepEqual(calls, []);
    await load.click();
    assert.ok(await send.isDisabled());
    await helpers.pick(t, 'ACP agent', /second/);
    await helpers.pick(t, 'Profile', /Auditor/);
    await load.click();
    await page.getByText('Current model: Fast').waitFor();
    const old = page.waitForResponse(r => r.url().endsWith('/acp/models'));
    release();
    await (await old).finished();
    assert.deepEqual(calls, [{agent: 'first'}, {agent: 'second', profile_id: 'audit'}]);
    assert.equal(await model.inputValue(), '');
    await model.fill('Review');
    await page.getByRole('option', {name: /Detailed/}).waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`acp-model-${t.vpName}.png`);
    await model.press('Enter');
    await send.click();
    await page.getByText(/Agent refused the prompt/).first().waitFor();
    assert.deepEqual(prompts, [{agent: 'second', profile_id: 'audit', model_id: 'deep', prompt: 'Keep this draft'}]);
    await load.click();
    await page.getByText('The agent reported no models.').waitFor();
    assert.ok(await send.isDisabled());
    await load.click();
    await page.getByText('Agent offline').waitFor();
    assert.ok(await send.isDisabled());
    assert.equal(await draft.inputValue(), 'Keep this draft');
    await button(t, 'Use agent default').click();
    await load.click();
    await page.getByText('Current model: Fast').waitFor();
    await send.click();
    await page.getByText(/Agent refused the prompt/).first().waitFor();
    assert.deepEqual(prompts[1], {agent: 'second', profile_id: 'audit', prompt: 'Keep this draft'});
    await helpers.pick(t, 'ACP model', /Detailed/);
    await button(t, 'Clear Profile').click();
    assert.equal(await model.count(), 0);
    assert.ok(await send.isEnabled());
  }},
  {name: 'ACP registration, prompt, live transcript, resume and Stop', viewports, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const F = fake(t), page = t.page, id = 'ses-acp', at = '2026-12-01T10:00:00Z';
    const rows = [], sessions = [], transcript = [], requests = [];
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.admin.hints;
    await F.json('GET /api/auth/state', {required: true, has_users: true, env_forced: false,
      principal: {id: 'admin', name: 'Admin', role: 'admin'}, route_hints: hints});
    const lookups = [];
    await F.route(`POST ${models}`, r => {
      lookups.push(r.request().postDataJSON());
      return json(r, {models: [{id: 'fast', name: 'Fast'}, {id: 'deep', name: 'Detailed', description: 'Checks code'}], current_model_id: 'fast'});
    });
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
    assert.deepEqual(lookups, []);
    await button(t, 'Load models').press('Enter', {timeout: 2000});
    const model = page.getByRole('combobox', {name: 'ACP model'});
    await model.fill('Detailed');
    await model.press('Enter');
    assert.deepEqual(lookups, [{agent: 'test-agent', session_id: id}]);
    await t.shot(`acp-resume-${t.vpName}.png`);
    await button(t, 'Resume session').click();
    await button(t, 'Stop session').click();
    await button(t, 'Confirm stop').click();
    await page.locator('[data-detail-status][data-session=stopped]').waitFor();
    assert.deepEqual(requests[1], {agent: 'test-agent', prompt: 'Check again', session_id: id, model_id: 'deep'});
    await page.locator('#st-acp').click();
    await button(t, 'Delete').click();
    await button(t, 'Confirm delete').click();
    await page.getByText(/No agents registered/).waitFor();
    assert.deepEqual(rows, []);
  }}
]);
