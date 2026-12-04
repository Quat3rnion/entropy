const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm796');
const {json} = require('./_shared.cjs');

async function mount(t, role = 'admin') {
  const calls = [];
  const source = `<p id="status">waiting</p><script>
    window.entropyPanel.call('storage.get', {key: 'session'}).then(value => {
      document.querySelector('#status').textContent = value;
    });
    window.entropyPanel.call('tool.call', {name: 'not granted'}).catch(() => {});
  </script>`;
  const proposal = {
    manifest: {id: 'sample', name: 'Sample package', version: '2', capabilities: ['storage', 'ui:panels'], scope: {type: 'global'}},
    enabled: false, trusted: false, status: 'proposed', runtime: 'ts-process', revision: 'sample-revision',
    requested_capabilities: ['storage', 'ui:panels'], config: {}, installed_at: '2026-12-02T00:00:00Z',
    panels: [{id: 'sample-view', kind: 'view', title: 'Sample view', html: ''},
      {id: 'sample-card', kind: 'card', title: 'Sample card', html: ''}]
  };
  const records = role === 'viewer' ? [proposal] : [];
  const write = (route, op) => calls.push([op, route.request().postDataJSON()]);
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await fake(t.page).route(['GET /api/plugins'], r => json(r, records));
  await fake(t.page).route(['GET /api/plugins/{id}/receipts'], r => json(r, [{id: 'receipt-1', event: 'session_start', ok: true,
    plugin_id: 'sample', at: '2026-12-02T00:00:00Z', detail: 'stored the sample session'}]), {url: '**/api/plugins/**/receipts?limit=*'});
  await fake(t.page).route(['GET /api/plugins/receipts'], r => json(r, []), {url: '**/api/plugins/receipts?limit=*'});
  await fake(t.page).route(['POST /api/plugins/install'], r => { write(r, 'install'); records.push(proposal); return json(r, proposal, 201); });
  await fake(t.page).route(['POST /api/plugins/{id}/enable'], r => {
    write(r, 'enable');
    Object.assign(proposal, {enabled: true, trusted: true, status: 'enabled'});
    for (const panel of proposal.panels) panel.html = source;
    return json(r, proposal);
  }, {url: '**/api/plugins/sample/enable'});
  await fake(t.page).route(['POST /api/plugins/{id}/disable'], r => {
    write(r, 'disable');
    Object.assign(proposal, {enabled: false, status: 'disabled'});
    return json(r, proposal);
  }, {url: '**/api/plugins/sample/disable'});
  await fake(t.page).route(['POST /api/plugins/{id}/ui'], r => {
    write(r, 'panel');
    return json(r, {result: 'stored session'});
  }, {url: '**/api/plugins/sample/ui'});
  await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Plugins', exact: true}).click();
  return calls;
}

module.exports = suite('m796', [
  {name: 'm796 package proposal, separate trust, receipts and opaque panels', viewports: ['desktop', 'mobile'], fn: async t => {
    const calls = await mount(t);
    await t.page.getByRole('button', {name: 'Install a plugin', exact: true}).click();
    await t.page.getByLabel('Package path on the controller').fill('/packages/sample');
    await t.page.getByRole('button', {name: 'Install as a proposal'}).click();
    const row = t.page.locator('[data-plugin=sample]');
    await row.getByRole('button', {name: 'Review and enable Sample package'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.getByRole('checkbox', {name: /I have reviewed/}).check();
    const enable = dialog.getByRole('button', {name: /^Enable with/});
    assert(await enable.isDisabled());
    await dialog.getByRole('checkbox', {name: /I approve the higher-trust/}).check();
    await dialog.getByRole('checkbox', {name: /Store data/}).check();
    await dialog.getByRole('checkbox', {name: /Show UI panels/}).check();
    await enable.click();
    assert.deepEqual(calls[0], ['install', {path: '/packages/sample'}]);
    await row.locator('[data-plugin-panel=sample-view]').getByRole('button', {name: 'Open panel'}).click();
    assert.equal(await row.locator('iframe').getAttribute('sandbox'), 'allow-scripts');
    await row.frameLocator('iframe').getByText('stored session').waitFor();
    assert.deepEqual(calls[1], ['enable', {trusted: true, capabilities: ['storage', 'ui:panels'], revision: 'sample-revision', allow_process: true}]);
    assert.deepEqual(calls[2], ['panel', {panel: 'sample-view', revision: 'sample-revision', method: 'storage.get', params: {key: 'session'}}]);
    await row.getByRole('button', {name: 'Receipts', exact: true}).click();
    await row.getByText('stored the sample session').waitFor();
    await row.getByRole('button', {name: 'Disable Sample package'}).click();
    await row.locator('iframe').waitFor({state: 'detached'});
    assert.deepEqual(calls.map(c => c[0]), ['install', 'enable', 'panel', 'disable']);
  }},
  {name: 'm796 viewer can inspect a proposal but cannot install or approve it', fn: async t => {
    const calls = await mount(t, 'viewer');
    assert(await t.page.getByRole('button', {name: 'Install a plugin', exact: true}).isDisabled());
    assert(await t.page.getByRole('button', {name: 'Review and enable Sample package'}).isDisabled());
    assert.deepEqual(calls, []);
  }}
]);
