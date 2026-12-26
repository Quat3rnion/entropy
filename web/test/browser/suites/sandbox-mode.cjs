const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fs = require('node:fs');
const path = require('node:path');

// Element screenshot of the Worker sandbox panel: the panel fills the frame, so a reviewer sees the
// control itself (heading, pickers, save button, caveat note). t.shot() captures the whole page,
// where this panel sits below the fold.
async function shotPanel(t, name) {
  if (!process.env.SHOT_DIR) return;
  const panel = t.page.locator('[data-worker-sandbox]');
  await panel.scrollIntoViewIfNeeded();
  fs.mkdirSync(process.env.SHOT_DIR, {recursive: true});
  await panel.screenshot({path: path.join(process.env.SHOT_DIR, name)});
}

// The RoleNeed reason lives in a top-layer popover, which an element screenshot would clip: open it
// and capture the viewport with the panel scrolled into view, so panel and reason are both in frame.
async function shotViewerReason(t) {
  if (!process.env.SHOT_DIR) return;
  const panel = t.page.locator('[data-worker-sandbox]');
  await panel.scrollIntoViewIfNeeded();
  await panel.getByRole('button', {name: 'About why changing the worker sandbox is disabled'}).click();
  // The header note and the RoleNeed note both render a popover: wait for the open one, wherever it is.
  await t.page.waitForFunction(() => [...document.querySelectorAll('[data-worker-sandbox] [data-info-pop]')].some(el => el.dataset.open === 'true'));
  await t.page.waitForTimeout(250); // the popup is placed after open; give it one frame
  fs.mkdirSync(process.env.SHOT_DIR, {recursive: true});
  await t.page.screenshot({path: path.join(process.env.SHOT_DIR, 'sandbox-panel-viewer.png')});
}

// t_cec49131: the worker sandbox control in Control Center -> Project workflow. The fake merges a
// partial sandbox object like the controller does (apply_project_settings) and echoes the merged
// settings back, so the read-only pass proves the request shape and the echo check without writes.
const SANDBOX = {mode: 'required', network: 'none', browser_allowlist: []};

async function openSettings(t, {role = 'admin', sandbox = SANDBOX, patch, mock = true} = {}) {
  const writes = [], reads = {count: 0};
  if (mock) {
    const fake = controller(t.page, 'sandbox-mode');
    await fake.route('GET /api/auth/state', r => json(r, {
      required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
    }));
    const state = {auto_triage: true, auto_dispatch: true, auto_review_profile: null, sandbox};
    await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
      if (r.request().method() === 'GET') reads.count++;
      if (r.request().method() === 'PATCH') {
        const body = r.request().postDataJSON();
        writes.push(body);
        if (patch) return patch(r, body);
        state.sandbox = {...state.sandbox, ...body.sandbox};
      }
      return json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, ...state});
    });
  }
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Worker sandbox', exact: true});
  return {
    region, writes, reads,
    mode: region.getByRole('combobox', {name: 'Sandbox mode'}),
    network: region.getByRole('combobox', {name: 'Network'}),
    save: region.getByRole('button', {name: 'Save sandbox settings'}),
  };
}

module.exports = suite('sandbox-mode', [
  {name: 'worker sandbox switches mode and network and saves one partial PATCH', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, mode, network, save, writes} = await openSettings(t);
    await mode.waitFor({timeout: 3000});
    assert.equal(await mode.inputValue(), 'required', 'the saved mode shows in the control');
    assert.equal(await network.inputValue(), 'none');
    assert.ok(await save.isDisabled(), 'nothing changed: no save offered');
    await region.getByRole('button', {name: 'About the worker sandbox'}).waitFor();
    await mode.selectOption('off');
    await network.selectOption('host');
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways overflow');
    await t.shot(`sandbox-mode-${t.vpName}.png`);
    await shotPanel(t, `sandbox-panel-${t.vpName}.png`);
    await save.click();
    await region.getByText('Sandbox settings saved.').waitFor();
    assert.deepEqual(writes, [{sandbox: {mode: 'off', network: 'host'}}], 'one PATCH with a partial sandbox object');
    await t.page.waitForFunction(() => {
      const m = document.querySelector('[data-sandbox-mode]'), n = document.querySelector('[data-sandbox-network]');
      return m?.value === 'off' && n?.value === 'host';
    }, null, {timeout: 5000});
    assert.match(await region.locator('[data-sandbox-effective]').innerText(), /does not report which setting applies/, 'this fake answers like an older controller');
    assert.ok(await save.isDisabled(), 'the confirmed value is not offered again');
    if (t.vpName === 'desktop') await shotPanel(t, 'sandbox-panel-saved.png'); // the confirmed state: saved message, disabled save
  }},
  {name: 'worker sandbox is operable by keyboard on desktop', needs: ['project'], viewports: ['desktop'], fn: async t => {
    const {region, mode, network, save, writes} = await openSettings(t);
    await mode.waitFor({timeout: 3000});
    await mode.focus();
    await t.page.keyboard.press('ArrowDown'); // required -> best_effort
    await t.page.keyboard.press('ArrowDown'); // -> off
    await t.page.keyboard.press('Tab'); // to the network picker
    assert.ok(await network.evaluate(el => el === document.activeElement));
    await t.page.keyboard.press('ArrowDown'); // none -> host
    await t.page.keyboard.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement), 'Tab reaches the save button');
    await t.page.keyboard.press('Enter');
    await region.getByText('Sandbox settings saved.').waitFor();
    assert.deepEqual(writes, [{sandbox: {mode: 'off', network: 'host'}}]);
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `worker sandbox is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {region, mode, network, save, writes} = await openSettings(t, {role, sandbox: {mode: 'best_effort', network: 'host', browser_allowlist: []}});
      await mode.waitFor({timeout: 3000});
      assert.equal(await mode.inputValue(), 'best_effort', 'the saved values still show');
      assert.equal(await network.inputValue(), 'host');
      assert.ok(await mode.isDisabled() && await network.isDisabled() && await save.isDisabled());
      await region.locator('[data-role-need]').waitFor(); // the reason shows next to the disabled controls
      assert.deepEqual(writes, []);
      if (role === 'viewer') await shotViewerReason(t);
    },
  })),
  {name: 'worker sandbox says so when the controller does not report it', needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'sandbox-mode');
    await fake.route(['GET /api/projects/{project}/settings'], r => json(r, {
      project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null,
      auto_triage: true, auto_review_profile: null,
    }));
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Worker sandbox', exact: true});
    await region.getByText(/did not report a usable sandbox setting/).waitFor();
    assert.equal(await region.getByRole('combobox').count(), 0);
  }},
  {name: 'a rejected save shows the controller error and keeps the choice unsaved', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {region, mode, save, writes} = await openSettings(t, {patch: r => json(r, {error: 'Sandbox refused.'}, 403)});
    await mode.waitFor({timeout: 3000});
    await mode.selectOption('off');
    await save.click();
    await region.getByText('Sandbox refused.').waitFor();
    assert.deepEqual(writes, [{sandbox: {mode: 'off', network: 'none'}}]);
    assert.equal(await region.getByText('Sandbox settings saved.').count(), 0);
    assert.equal(await mode.inputValue(), 'off', 'the unsaved choice stays in the control');
  }},
  {name: 'worker sandbox keeps unsaved edits when the board polls again', needs: ['project'], fn: async t => {
    const {mode, reads} = await openSettings(t);
    await mode.waitFor({timeout: 3000});
    await mode.selectOption('best_effort');
    const seen = reads.count;
    const deadline = Date.now() + 12000;
    while (reads.count <= seen && Date.now() < deadline) await t.page.waitForTimeout(250);
    assert.ok(reads.count > seen, 'the board did not poll the settings again');
    await t.page.waitForTimeout(300);
    assert.equal(await mode.inputValue(), 'best_effort', 'the poll did not drop the unsaved edit');
  }},
  {name: 'WRITE worker sandbox: the controller persists the switch and the Projects row shows the same posture', needs: ['project'], writes: true, fn: async t => {
    // No fakes: the real scratch controller answers, so this proves persistence and the echo, and
    // that the read-only display on the Projects page agrees with the control.
    const id = t.data.projectId, q = encodeURIComponent(id);
    const {region, mode, network, save} = await openSettings(t, {mock: false});
    await mode.waitFor({timeout: 3000});
    const before = {mode: await mode.inputValue(), network: await network.inputValue()};
    await mode.selectOption('off');
    await network.selectOption('host');
    await save.click();
    await region.getByText('Sandbox settings saved.').waitFor(); // the echo check passed
    const persisted = await (await fetch(`${t.BASE}api/projects/${q}/settings`)).json();
    assert.equal(persisted.sandbox.mode, 'off', 'a fresh read shows the new mode');
    assert.equal(persisted.sandbox.network, 'host');
    try {
      await t.go('projects');
      const cell = t.page.locator(`[data-project-row="${id}"] [data-pj-sandbox]`);
      await cell.waitFor({timeout: 8000});
      assert.match(await cell.innerText(), /Off \(trusted local\) · network setting: host/, 'the display shows the same saved posture');
    } finally {
      await fetch(`${t.BASE}api/projects/${q}/settings`, {method: 'PATCH', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({sandbox: before})});
    }
  }},
]);