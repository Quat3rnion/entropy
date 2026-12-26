const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const fs = require('node:fs');
const path = require('node:path');

// The sandbox that commands get now (effective_sandbox) in Control Center -> Project workflow. The panel shows the answer of the
// controller and computes nothing, so each case gives the saved and the effective setting as a real controller reports them.
const CASES = {
  equal: {saved: ['required', 'none'], now: ['required', 'none', null], text: 'Commands run in the sandbox without network.', tone: ''},
  host: {saved: ['off', 'host'], now: ['off', 'host', null], text: 'Commands run on the host, without a sandbox', tone: 'warn'},
  unconfined: {saved: ['off', 'none'], now: ['off', 'host', 'unconfined'], text: 'Commands run on the host, without a sandbox', why: 'Network None has no effect', tone: 'warn'},
  specialists: {saved: ['off', 'host'], now: ['required', 'none', 'specialists'], text: 'Commands run in the sandbox without network.', why: 'specialist profiles', link: 'Open Profiles', tone: 'info'},
  unverified: {saved: ['off', 'host'], now: ['required', 'none', 'unverified'], text: 'Commands run in the sandbox without network.', why: 'cannot check', link: 'Open Profiles', tone: 'info'},
  offline: {saved: ['required', 'host'], now: ['required', 'none', 'offline'], text: 'Commands run in the sandbox without network.', why: 'offline', link: 'offline and local-only', tone: 'info'},
  'offline-refused': {saved: ['off', 'host'], now: ['off', 'none', 'offline'], text: 'Commands are refused.', why: 'offline', link: 'offline and local-only', tone: 'warn'},
  'local-only': {saved: ['best_effort', 'host'], now: ['required', 'none', 'local_only'], text: 'Commands run in the sandbox without network.', why: 'local-only', link: 'offline and local-only', tone: 'info'},
  'local-only-refused': {saved: ['off', 'none'], now: ['off', 'none', 'local_only'], text: 'Commands are refused.', why: 'local-only', link: 'offline and local-only', tone: 'warn'},
  'ssh-keys': {saved: ['best_effort', 'host'], now: ['required', 'host', 'ssh_keys'], text: 'Commands run in the sandbox with the host network.', why: 'SSH keys', link: 'Open Hosts', tone: 'info'},
  'ssh-keys-refused': {saved: ['off', 'host'], now: ['off', 'host', 'ssh_keys'], text: 'Commands are refused.', why: 'SSH keys', link: 'Open Hosts', tone: 'warn'},
  unknown: {saved: ['off', 'host'], now: null, text: 'This controller does not report which setting applies', tone: ''},
};
const eff = now => (now ? {effective_sandbox: {mode: now[0], network: now[1], reason: now[2], note: now[2] ? 'Note of the controller.' : null}} : {});
const sb = ([mode, network]) => ({mode, network, browser_allowlist: []});

async function open(t, {saved, now, after, holdReads = false}) {
  const fake = controller(t.page, 'effective-sandbox');
  await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'admin', role: 'admin'}}));
  await fake.route('GET /api/hosts/keys', r => json(r, ['ops-key'])); // the scratch controller refuses it while sign-in is off
  const state = {sandbox: sb(saved), ...eff(now)};
  let written = false;
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
    const answer = () => json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, auto_triage: true, auto_dispatch: true, auto_review_profile: null, ...state});
    if (r.request().method() === 'PATCH') {
      written = true;
      state.sandbox = {...state.sandbox, ...r.request().postDataJSON().sandbox};
      delete state.effective_sandbox;
      Object.assign(state, eff(after));
      return answer();
    }
    // Reads after the save fail: only the answer of the save can show the new setting.
    return written && holdReads ? json(r, {error: 'Read failed.'}, 503) : answer();
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Worker sandbox', exact: true});
  await region.getByRole('combobox', {name: 'Sandbox mode'}).waitFor();
  return {region, now: region.locator('[data-sandbox-effective]'), mode: region.getByRole('combobox', {name: 'Sandbox mode'}), network: region.getByRole('combobox', {name: 'Network'}), save: region.getByRole('button', {name: 'Save sandbox settings'})};
}

async function shots(t, region, name) {
  if (!process.env.SHOT_DIR) return;
  fs.mkdirSync(process.env.SHOT_DIR, {recursive: true});
  for (const theme of ['dark', 'light']) {
    if (await t.page.evaluate(want => document.documentElement.dataset.theme !== want, theme)) {
      await t.page.setViewportSize({width: 1440, height: 900}); // a phone header has no theme switch
      await t.page.getByRole('button', {name: theme === 'dark' ? 'Dark' : 'Light', exact: true}).first().click();
      await t.page.setViewportSize(t.vp);
      await t.page.waitForTimeout(600); // the page layout settles after the resize
    }
    await t.page.waitForFunction(want => document.documentElement.dataset.theme === want, theme);
    await region.scrollIntoViewIfNeeded();
    await region.screenshot({path: path.join(process.env.SHOT_DIR, `${name}-${theme}-${t.vp.width}.png`)});
  }
}

const VPS = [['desktop', 1440, 900], ['phone', 390, 844]];

module.exports = suite('effective-sandbox', [
  ...Object.entries(CASES).map(([name, c]) => ({name: `the setting that applies now: ${name}`, needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, now} = await open(t, c);
    for (const [, width, height] of VPS.filter(v => (v[0] === 'desktop') === (t.vpName === 'desktop'))) {
      await t.page.setViewportSize({width, height}); t.vp = {width, height};
      await now.waitFor({timeout: 3000});
      const text = await now.innerText();
      assert.ok(text.includes(c.text), text);
      if (c.link) assert.ok(text.includes(`Saved: ${{required: 'Required', best_effort: 'Best effort', off: 'Off (trusted local)'}[c.saved[0]]}, network`), text);
      if (c.why) assert.ok(text.includes(c.why), text);
      assert.equal(await now.evaluate(el => (el.classList.contains('warn') ? 'warn' : el.classList.contains('info') ? 'info' : '')), c.tone);
      assert.equal(await region.locator('.note.warn').count(), c.tone === 'warn' ? 1 : 0, 'one warning at most');
      assert.equal(/controller user/.test(text), ['host', 'unconfined'].includes(name), 'the host warning shows only where commands can run on the host');
      if (c.link) assert.ok(await now.locator('button.link, a').filter({hasText: c.link}).count() === 1, 'a link to the cause');
      assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways overflow');
      await shots(t, region, name);
    }
  }})),
  {name: 'before the save the panel warns about mode off, and the answer of the save replaces it', needs: ['project'], viewports: ['desktop', 'mobile'], allowResourceErrors: true, fn: async t => {
    const {region, now, mode, network, save} = await open(t, {saved: ['required', 'none'], now: ['required', 'none', null], after: ['required', 'none', 'specialists'], holdReads: true});
    const draft = region.locator('[data-sandbox-draft]');
    assert.equal(await draft.count(), 0);
    await network.selectOption('host');
    await draft.waitFor({timeout: 3000});
    assert.match(await draft.innerText(), /Specialist profiles, the offline or local-only setting or stored SSH keys/);
    assert.equal(await region.locator('.note.warn').count(), 0);
    await mode.selectOption('off');
    assert.match(await draft.innerText(), /controller user.*change real systems\. Specialist profiles/s);
    assert.equal(await region.locator('.note.warn').count(), 1);
    if (t.vpName === 'mobile') { t.vp = {width: 390, height: 844}; await t.page.setViewportSize(t.vp); }
    await shots(t, region, 'draft-off');
    await save.click();
    await now.getByText('This project has specialist profiles').waitFor({timeout: 5000});
    assert.equal(await draft.count(), 0);
    assert.equal(await now.getAttribute('aria-live'), 'polite');
  }},
  ...[['specialists', 'Open Profiles', '#cc-panel :text("Profiles")'], ['ssh-keys', 'Open Hosts', '[data-hosts]']].map(([name, label, target]) => ({name: `${label} goes to the cause by keyboard`, needs: ['project'], viewports: ['desktop'], fn: async t => {
    const {region, now} = await open(t, CASES[name]);
    await now.getByRole('button', {name: label}).press('Enter', {timeout: 3000});
    await region.waitFor({state: 'detached', timeout: 5000});
    await t.page.locator(target).first().waitFor({timeout: 5000});
  }})),
  {name: 'WRITE the real controller reports what applies after a save', needs: ['project'], writes: true, fn: async t => {
    const url = `${t.BASE}api/projects/${encodeURIComponent(t.data.projectId)}/settings`;
    const patch = body => fetch(url, {method: 'PATCH', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)});
    const before = await (await fetch(url)).json();
    await patch({sandbox: {mode: 'required', network: 'none'}, offline: false, local_only: false});
    try {
      await t.open({view: 'settings'});
      await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
      const region = t.page.getByRole('region', {name: 'Worker sandbox', exact: true}), now = region.locator('[data-sandbox-effective]');
      await now.getByText('Commands run in the sandbox without network.').waitFor({timeout: 5000});
      await patch({offline: true});
      await region.getByRole('combobox', {name: 'Sandbox mode'}).selectOption('off');
      await region.getByRole('button', {name: 'Save sandbox settings'}).click();
      await region.getByText('Sandbox settings saved.').waitFor();
      const real = (await (await fetch(url)).json()).effective_sandbox;
      if (real.reason === 'specialists') await now.getByText('This project has specialist profiles').waitFor();
      else { assert.equal(real.reason, 'offline'); await now.getByText('Commands are refused.').waitFor(); }
    } finally {
      await patch({sandbox: {mode: before.sandbox.mode, network: before.sandbox.network}, offline: before.offline, local_only: before.local_only});
    }
  }},
]);
