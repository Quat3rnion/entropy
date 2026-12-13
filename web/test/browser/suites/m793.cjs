const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm793');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

async function mock(t, role = 'operator') {
  const host = {id: 'host-fixture', project_id: t.data.projectId, name: 'VM fixture', address: 'vm.example.invalid', user: 'ops', port: 22,
    tags: ['vm'], runbooks: ['apt-upgrade'], key_fingerprint: 'SHA256:confirmed', last_probe: '2026-12-01T00:00:00Z', status: 'unhealthy',
    probes: [{id: 'probe-1', name: 'Web readiness', last: {at: '2026-12-01T00:00:00Z', ok: false, detail: 'HTTP 503'}}], runs: [], pending: []};
  const dry_run = {hash: 'a'.repeat(64), fingerprint: 'b'.repeat(64), expires_at: new Date(Date.now() + 600_000).toISOString(),
    plan: {type: 'apt', upgrades: [{package: 'fixture', from: '1.0', to: '2.0'}]}};
  const run = {card_id: 'card-runbook-fixture', host_id: host.id, name: 'apt-upgrade', dry_run, state: 'awaiting_approval'};
  const calls = [];
  let current = host;
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await fake(t.page).route(['GET /api/hosts'], r => json(r, current ? [current] : []));
  await fake(t.page).route(['GET /api/hosts/keys'], r => { calls.push(['keys']); return json(r, ['ops-key']); });
  await fake(t.page).route(['GET /api/projects/{project}/runbooks'], r => json(r, [{name: 'apt-upgrade', description: 'Upgrade packages'}]), {url: '**/api/projects/*/runbooks'});
  await fake(t.page).route(['POST /api/runbooks/dry-run'], r => {
    calls.push(['dry-run', r.request().postDataJSON()]);
    host.pending = [run];
    return json(r, run, 201);
  });
  await fake(t.page).route(['POST /api/runbooks/{card}/apply', 'POST /api/runbooks/{card}/approve', 'POST /api/runbooks/{card}/rollback/confirm', 'POST /api/runbooks/{card}/rollback/prepare'], r => {
    const step = r.request().url().split(`${run.card_id}/`).at(-1);
    calls.push([step, r.request().postDataJSON()]);
    if (step === 'approve') run.state = 'approved';
    if (step === 'apply') { run.state = 'rollback_offered'; run.reason = 'One or more health probes failed.'; }
    if (step === 'rollback/prepare') { run.state = 'rollback_armed'; return json(r, {run, challenge: 'one-use-fixture'}); }
    if (step === 'rollback/confirm') { run.state = 'rolled_back'; run.reason = null; host.pending = []; host.runs = [run]; }
    return json(r, run);
  }, {url: `**/api/runbooks/${run.card_id}/**`});
  return {host, run, calls, empty: () => { current = null; }};
}

module.exports = suite('m793', [
  {name:'5.12 expiry during review and host address correction', viewports:['desktop','mobile'], needs:['project'], noWaitRows:true, fn:async t => {
    const {host, run, calls} = await mock(t);
    host.pending = [run];
    await t.page.clock.install();
    await t.open({view:'hosts'});
    await t.page.getByRole('button',{name:'Review approval'}).click();
    const dlg = t.page.getByRole('dialog');
    await t.page.clock.fastForward(610000);
    await t.shot(`approval-expiry-${t.vpName}.png`);
    assert.match(await dlg.innerText(), /expired/i);
    assert.ok(await dlg.getByRole('button',{name:'Approve dry run'}).isDisabled());
    await t.page.keyboard.press('Escape');
    assert.ok(!calls.some(([act]) => act === 'approve'));
    await t.page.getByRole('button',{name:'Add host'}).click();
    await t.page.getByLabel('Host name').fill('Fixture');
    const addr = t.page.getByLabel('SSH address');
    await addr.fill('bad address');
    assert.equal(await addr.getAttribute('autocorrect'),'off');
    assert.match(await addr.getAttribute('aria-describedby'), /problem/);
    await addr.fill('vm.invalid'); await t.page.getByLabel('SSH user').fill('ops');
    assert.equal(await addr.getAttribute('aria-invalid'),null);
  }},
  {name: 'm793 dry run, exact approval, apply, health failure and two-step rollback', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const {host, run, calls} = await mock(t);
    const page = t.page;
    await t.open({view: 'hosts'});
    await page.getByText('HTTP 503', {exact: true}).waitFor();
    const select = t.combo('Runbook');
    await select.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await select.click();
    await select.fill('apt');
    await page.getByRole('option', {name: /apt-upgrade/}).waitFor();
    await select.press('Enter');
    await page.getByRole('button', {name: 'Start dry run'}).click();
    await page.getByRole('button', {name: 'Review approval'}).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByText(/1\.0 → 2\.0/).waitFor();
    assert.match(await dialog.innerText(), new RegExp(run.dry_run.fingerprint));
    await noOverflow(t);
    await t.shot(`m793-plan-${t.vpName}.png`);
    await dialog.getByRole('button', {name: 'Approve dry run'}).click();
    await page.getByRole('button', {name: 'Apply changes'}).waitFor();
    assert(!calls.some(([action]) => action === 'apply'));
    await page.getByRole('button', {name: 'Apply changes'}).click();
    await dialog.getByRole('button', {name: 'Confirm apply'}).click();
    await page.getByText('One or more health probes failed.').waitFor();
    await page.getByRole('button', {name: 'Prepare rollback'}).click();
    await dialog.getByRole('heading', {name: 'Confirm rollback?'}).waitFor();
    assert(!calls.some(([action]) => action === 'rollback/confirm'));
    await dialog.getByRole('button', {name: 'Confirm rollback'}).click();
    await page.locator('[data-host-run="rolled_back"]').waitFor();
    assert.deepEqual(calls.filter(([action]) => action !== 'keys'), [
      ['dry-run', {project_id: t.data.projectId, host_id: host.id, recipe: 'apt-upgrade'}],
      ['approve', {hash: run.dry_run.hash, fingerprint: run.dry_run.fingerprint}],
      ['apply', {}], ['rollback/prepare', {}], ['rollback/confirm', {challenge: 'one-use-fixture'}],
    ]);
    await noOverflow(t);
  }},
  {name: 'm793 viewer sees probe status and pending approval but cannot modify hosts', needs: ['project'], fn: async t => {
    const {host, run, calls} = await mock(t, 'viewer');
    host.pending = [run];
    host.key_fingerprint = null;
    host.candidate_fingerprint = 'SHA256:scanned';
    await t.open({view: 'hosts'});
    await t.page.getByText('SHA256:scanned', {exact: true}).waitFor();
    for (const name of ['Add host', 'Trust host key', 'Review approval', 'Run probe now']) {
      assert(await t.page.getByRole('button', {name, exact: true}).isDisabled(), name);
    }
    assert.deepEqual(calls, []);
  }},
  {name: 'm793 empty project lists no hosts and does not invent status', viewports: ['mobile'], needs: ['project'], fn: async t => {
    const {empty} = await mock(t);
    empty();
    await t.open({view: 'hosts'});
    await t.page.getByText('No hosts in this project. Add an SSH host to start.').waitFor();
    assert.equal(await t.page.locator('[data-host-probe]').count(), 0);
    await noOverflow(t);
  }},
]);
