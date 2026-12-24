const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

async function openAgents(t, role, isNew = false) {
  const fake = controller(t.page, 'agent-policy');
  const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles[role].hints;
  const project = t.data.projectId;
  const definition = {
    name: 'checker', soul_md: '', system_prompt: 'Check the result.',
    model: '', tool_allow: ['read'], scope: {project},
  };
  let agent = isNew ? null : definition;
  const calls = [], policyReads = [];
  const fixture = {calls, policyReads, saved: true, policy: {default: 'deny', order: 'last_match', rules: [{tool: 'read', permission: 'ask', path: 'docs/**'}]}};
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
  await fake.route('GET /api/permissions/{agent}/saved', r => fixture.saved === null
    ? json(r, {error: 'Saved state unavailable'}, 400) : json(r, {agent: r.params.agent, saved: fixture.saved}));
  await fake.route(['GET /api/permissions/{agent}', 'PUT /api/permissions/{agent}'], r => {
    if (r.request().method() === 'GET') {
      policyReads.push(r.params.agent);
    } else {
      calls.push('PUT policy');
      fixture.policy = r.request().postDataJSON();
      fixture.saved = true;
    }
    return json(r, fixture.policy);
  });
  await t.open({view: 'settings'});
  await t.page.locator('.cc-nav').getByRole('button', {name: 'Agents', exact: true}).click();
  return fixture;
}

module.exports = suite('agent-policy', [
  {name: 'agent editor: moving a populated rule keeps its picker, focus, preview and save scope', needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fixture = await openAgents(t, 'admin');
    const broad = {tool: 'read*', permission: 'allow'}, exact = {tool: 'read', permission: 'ask'};
    fixture.policy.rules = [broad, exact];
    await controller(t.page, 'agent-policy').json('GET /api/tools/catalogue', ['read', 'read_file'].map(name => ({name, description: '', source: {kind: 'builtin'}, input_schema: {type: 'object'}})));
    await t.page.getByRole('button', {name: 'Edit project agent checker'}).click();
    const dialog = t.page.getByRole('dialog'), rows = dialog.locator('[data-rule]');
    const picker = i => rows.nth(i).getByLabel('Tool pattern');
    const id = await picker(0).getAttribute('id');
    await dialog.getByLabel(/System prompt/).fill('Draft definition.');
    const probe = dialog.getByRole('combobox', {name: 'Tool name', exact: true});
    await probe.fill('read'); await probe.press('Escape');
    assert.match(await dialog.locator('[data-verdict]').innerText(), /ask: last matching rule 2/);
    const down = rows.first().getByRole('button', {name: 'Move rule 1 down'});
    await down.focus(); await down.press('Enter');
    await t.shot(`moved-policy-${t.vpName}.png`);
    assert.equal(await picker(1).getAttribute('id'), id, 'the moved rule lost its picker');
    assert.ok(await rows.nth(1).getByRole('button', {name: 'Move rule 2 up'}).evaluate(el => el === document.activeElement));
    assert.match(await rows.nth(1).locator('p[data-matches]').first().innerText(), /Matches 2 known tools/);
    assert.match(await dialog.locator('[data-verdict]').innerText(), /allow: last matching rule 2/);
    await dialog.getByRole('button', {name: 'Save policy'}).click();
    await dialog.getByText('Permissions saved for checker.', {exact: true}).waitFor();
    assert.deepEqual(fixture.calls, ['PUT policy']);
    assert.deepEqual(fixture.policy.rules, [exact, broad]);
    assert.equal(await dialog.getByLabel(/System prompt/).inputValue(), 'Draft definition.');
  }},
  {name: 'agent editor: a newer policy is not overwritten by an open draft', needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fixture = await openAgents(t, 'admin');
    await t.page.getByRole('button', {name: 'Edit project agent checker'}).click();
    const dialog = t.page.getByRole('dialog', {name: 'Edit project agent checker'});
    const decision = dialog.locator('[data-rule] select');
    await decision.selectOption('allow');
    fixture.policy = {...fixture.policy, rules: [{tool: 'read', permission: 'deny', path: 'private/**'}]};
    const save = dialog.getByRole('button', {name: 'Save policy'});
    await save.focus();
    await t.shot(`agent-policy-before-save-${t.vpName}.png`);
    await save.press('Enter');
    const reload = dialog.getByRole('button', {name: 'Reload current policy'});
    await reload.or(dialog.getByText('Permissions saved for checker.', {exact: true})).waitFor();
    assert.deepEqual(fixture.calls, [], 'A draft based on an older policy must not be written');
    assert.equal(await decision.inputValue(), 'allow');
    await reload.focus();
    await t.shot(`agent-policy-conflict-${t.vpName}.png`);
    await reload.press('Enter');
    await t.page.waitForFunction(() => document.querySelector('[data-rule] select')?.value === 'deny');
    assert.equal(await dialog.getByLabel('Path', {exact: true}).inputValue(), 'private/**');
    assert.ok(await save.isDisabled());
    // Rust accepts this exact skill matcher. Comparing normalized form fields loses it.
    await decision.selectOption('allow');
    fixture.policy.rules[0].skill = '\uFEFF';
    await save.click();
    await reload.or(dialog.getByText('Permissions saved for checker.', {exact: true})).waitFor();
    assert.deepEqual(fixture.calls, []);
  }},
  // The same pattern rules decide differently in the two orders, so a kept rule must keep its own order.
  ...[['legacy', 'last_match'], ['last_match', 'legacy']].flatMap(([mine, theirs]) => ['rules', 'default'].map(edited => ({
    name: `agent editor: a kept ${mine} policy (edited ${edited}) stays ${mine} after another user saved a ${theirs} policy`, needs: ['project'], noWaitRows: true, viewports: ['desktop', 'mobile'], fn: async t => {
      const fixture = await openAgents(t, 'admin');
      const rules = [{pattern: 'bash', permission: 'deny'}, {pattern: 'b*', permission: 'allow'}];
      fixture.policy = {default: 'deny', order: mine, rules};
      await t.page.getByRole('button', {name: 'Edit project agent checker'}).click();
      const dialog = t.page.getByRole('dialog', {name: 'Edit project agent checker'}), decision = dialog.locator('[data-rule] select');
      await decision.first().waitFor();
      if (edited === 'rules') await decision.nth(1).selectOption('ask'); else await dialog.getByLabel('Default when no rule matches').selectOption('ask');
      const kept = edited === 'rules' ? [rules[0], {pattern: 'b*', permission: 'ask'}] : rules;
      fixture.policy = {default: 'deny', order: theirs, rules: [{pattern: 'read', permission: 'allow'}]};
      const save = dialog.getByRole('button', {name: 'Save policy'}), note = dialog.locator('[data-edit-conflict]');
      await save.click(); await note.waitFor();
      assert.deepEqual(fixture.calls, []);
      assert.equal(await note.locator('[data-newer-field="Rule order"]').getAttribute('data-kept'), 'true');
      assert.match(await dialog.locator('[data-explain]').innerText(), mine === 'legacy' ? /Legacy policy\./ : /Last match wins\./);
      await note.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
      await t.shot(`policy-order-${mine}-${edited}-${t.vpName}.png`);
      await save.press('Enter');
      await dialog.getByText('Permissions saved for checker.', {exact: true}).waitFor();
      assert.deepEqual(fixture.policy, {default: edited === 'default' ? 'ask' : 'deny', order: mine, rules: kept});
    }
  }))),
  {name: 'agent editor: create checks that the identical deny-all is still unsaved', needs: ['project'], noWaitRows: true, fn: async t => {
    const fixture = await openAgents(t, 'admin');
    fixture.policy = {default: 'deny', rules: []};
    fixture.saved = false;
    await t.page.getByRole('button', {name: 'Edit project agent checker'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.locator('[data-saved-state=unsaved]').waitFor();
    fixture.saved = true;
    await dialog.getByRole('button', {name: 'Create policy', exact: true}).click();
    await dialog.getByRole('button', {name: 'Reload current policy'}).click();
    await dialog.locator('[data-saved-state=saved]').waitFor();
    assert.ok(await dialog.getByRole('button', {name: 'Save policy'}).isDisabled());
    assert.deepEqual(fixture.calls, []);
  }},
  {name: 'agent editor: a failed policy check or reload leaves the draft in place', needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const fixture = await openAgents(t, 'admin');
    await t.page.getByRole('button', {name: 'Edit project agent checker'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.locator('[data-saved-state=saved]').waitFor();
    const decision = dialog.locator('[data-rule] select');
    await decision.selectOption('allow');
    fixture.saved = null;
    await dialog.getByRole('button', {name: 'Save policy'}).click();
    const reload = dialog.getByRole('button', {name: 'Reload current policy'});
    await reload.click();
    await dialog.getByRole('alert').filter({hasText: 'Could not reload'}).waitFor();
    assert.equal(await decision.inputValue(), 'allow');
    assert.deepEqual(fixture.calls, []);
  }},
  {name: 'agent editor: a definition save keeps an unsaved policy draft', needs: ['project'], noWaitRows: true, allowResourceErrors: true, viewports: ['desktop', 'mobile'], fn: async t => {
    const fixture = await openAgents(t, 'admin');
    const edit = t.page.getByRole('button', {name: 'Edit project agent checker'});
    await edit.click();
    const dialog = t.page.getByRole('dialog', {name: 'Edit project agent checker'});
    const policy = dialog.locator('fieldset[aria-label="Policy for checker"]');
    await policy.waitFor({timeout: 3000}).catch(async error => { throw new Error(`${error.message}\n${await dialog.innerText()}`); });
    const decision = policy.locator('[data-rule] select');
    await decision.selectOption('allow');
    await dialog.getByLabel(/System prompt/).fill('Check the exact result.');
    await dialog.getByRole('button', {name: 'Save changes to definition'}).click();
    const savedDefinition = dialog.getByRole('status').filter({hasText: 'Definition saved. The policy still has unsaved changes.'});
    await savedDefinition.waitFor();
    await dialog.getByRole('button', {name: 'Save policy'}).waitFor();
    assert.equal(await decision.inputValue(), 'allow');
    assert.deepEqual(fixture.calls, ['PATCH definition']);
    fixture.saved = null;
    await dialog.getByRole('button', {name: 'Save policy'}).click();
    await dialog.getByRole('alert').filter({hasText: 'No policy changes were sent'}).waitFor();
    assert.ok(await savedDefinition.isVisible());
    assert.equal(await decision.inputValue(), 'allow');
    assert.deepEqual(fixture.calls, ['PATCH definition']);
    await t.shot(`partial-policy-${t.vpName}.png`);
    fixture.saved = true;
    fixture.policy = {rules: fixture.policy.rules, order: 'last_match', default: 'deny'};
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
