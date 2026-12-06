const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openAgents(t, role, isNew = false) {
  const fake = controller(t.page, 'agent-policy');
  const hints = require('../../fixtures/controller-route-hints.json').roles[role].hints;
  const project = t.data.projectId;
  const definition = {
    name: 'checker', soul_md: '', system_prompt: 'Check the result.',
    model: '', tool_allow: ['read'], scope: {project},
  };
  let agent = isNew ? null : definition;
  let policy = {default: 'deny', order: 'last_match', rules: [{tool: 'read', permission: 'ask', path: 'docs/**'}]};
  const calls = [], policyReads = [];
  await fake.json('GET /api/auth/state', {
    principal: {id: 'policy-fixture', name: 'Policy fixture', role},
    required: false, env_forced: false, has_users: true, route_hints: hints,
  });
  await fake.json('GET /api/agents/definitions/global', []);
  await fake.json('GET /api/providers', []);
  await fake.route('GET /api/projects/{project}/agents', r => json(r, agent ? [agent] : []));
  await fake.route(['POST /api/projects/{project}/agents/create', 'PATCH /api/projects/{project}/agents'], r => {
    const method = r.request().method();
    calls.push(method + ' definition');
    agent = r.request().postDataJSON();
    return json(r, agent, method === 'POST' ? 201 : 200);
  });
  await fake.route('GET /api/permissions/{agent}/saved', r => json(r, {agent: r.params.agent, saved: true}));
  await fake.route(['GET /api/permissions/{agent}', 'PUT /api/permissions/{agent}'], r => {
    if (r.request().method() === 'GET') {
      policyReads.push(r.params.agent);
    } else {
      calls.push('PUT policy');
      policy = r.request().postDataJSON();
    }
    return json(r, policy);
  });
  await t.open({view: 'settings'});
  await t.page.locator('.cc-nav').getByRole('button', {name: 'Agents', exact: true}).click();
  return {calls, policyReads, get policy() { return policy; }};
}

module.exports = suite('agent-policy', [
  {name: 'agent editor: a definition save keeps an unsaved policy draft', needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fixture = await openAgents(t, 'admin');
    const edit = t.page.getByRole('button', {name: 'Edit project agent checker'});
    await edit.click();
    const dialog = t.page.getByRole('dialog', {name: 'Edit project agent checker'});
    const policy = dialog.locator('fieldset[aria-label="Policy for checker"]');
    await policy.waitFor({timeout: 3000}).catch(async error => { throw new Error(`${error.message}\n${await dialog.innerText()}`); });
    const decision = policy.locator('[data-rule] select');
    await decision.selectOption('allow');
    await dialog.getByLabel(/System prompt/).fill('Check the exact result.');
    await dialog.getByRole('button', {name: 'Save changes'}).click();
    await dialog.getByRole('button', {name: 'Save policy'}).waitFor();
    assert.equal(await decision.inputValue(), 'allow');
    assert.deepEqual(fixture.calls, ['PATCH definition']);
    await dialog.getByRole('button', {name: 'Save policy'}).click({timeout: 3500})
      .catch(async error => { throw new Error(`${error.message}\n${await dialog.innerText()}`); });
    await dialog.getByText('Permissions saved for checker.', {exact: true}).waitFor();
    assert.deepEqual(fixture.calls, ['PATCH definition', 'PUT policy']);
    assert.deepEqual(fixture.policy.rules, [{tool: 'read', permission: 'allow', path: 'docs/**'}]);
    await dialog.getByRole('button', {name: 'Cancel'}).click();
    await edit.click();
    assert.equal(await dialog.getByLabel(/System prompt/).inputValue(), 'Check the exact result.');
    assert.equal(await decision.inputValue(), 'allow');
    assert.ok(await dialog.evaluate(d => d.scrollWidth <= d.clientWidth));
  }},
  {name: 'agent editor: policy is not loaded or written for a name before creation', needs: ['project'], noWaitRows: true, fn: async t => {
    const fixture = await openAgents(t, 'operator', true);
    await t.page.getByRole('button', {name: 'Add project agent'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.getByLabel(/Name \(case-sensitive\)/).fill('checker');
    await dialog.getByLabel(/System prompt/).fill('Check the result.');
    assert.deepEqual(fixture.policyReads, []);
    await dialog.getByRole('button', {name: 'Create agent'}).click();
    await dialog.getByText(/Read-only.*signed-in administrator or owner/).waitFor();
    const policy = dialog.locator('fieldset[aria-label="Policy for checker"]');
    const decision = policy.locator('[data-rule] select');
    await decision.waitFor({timeout: 3000}).catch(async error => { throw new Error(`${error.message}\n${await dialog.innerText()}`); });
    assert.ok(await decision.isDisabled());
    assert.ok(await dialog.getByRole('button', {name: 'Save policy'}).isDisabled());
    assert.deepEqual(fixture.policyReads, ['checker']);
    assert.deepEqual(fixture.calls, ['POST definition']);
  }},
]);
