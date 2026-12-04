const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm765');
const {json} = require('./_shared.cjs');
const {chatOpen, composer} = require('./orchestrator.cjs').helpers;

module.exports = suite('m765', [
  {name: 'm765 custom slash command completion, source badges, template preview and argument hint', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const catalog = [
      {name: '/review', source: 'builtin', description: 'Request a review'},
      {name: '/review:security', source: 'project', description: 'Inspect a component', argument_hint: '<component>'},
      {name: '/review:summary', source: 'global', description: 'Summarize the findings'}
    ];
    const requests = [];
    await fake(t.page).route(['GET /api/commands', 'GET /api/commands/{id}'], r => {
      const url = new URL(r.request().url());
      requests.push({path: decodeURIComponent(url.pathname), project: url.searchParams.get('project')});
      return json(r, url.pathname === '/api/commands' ? catalog : {name: catalog[1].name, body: 'Review $ARGUMENTS using @notes.md.'});
    }, {url: /\/api\/commands(?:\/[^?]+)?\?/});
    await chatOpen(t);
    assert.equal(requests.length, 0);
    const box = composer(t);
    await box.fill('/');
    const list = t.page.getByRole('listbox', {name: 'Slash commands'});
    const project = list.getByRole('option', {name: /\/review:security/});
    const global = list.getByRole('option', {name: /\/review:summary/});
    await project.waitFor({timeout: 5000});
    assert.match(await project.innerText(), /project[\s\S]*Inspect a component[\s\S]*<component>/);
    assert.match(await global.innerText(), /global[\s\S]*Summarize the findings/);
    await box.fill('/review:');
    await t.page.getByRole('button', {name: 'Preview /review:security'}).click();
    const preview = t.page.getByRole('dialog', {name: 'Template for /review:security'});
    await preview.getByText('Review $ARGUMENTS using @notes.md.').waitFor();
    await t.page.getByRole('button', {name: 'Close template preview'}).click();
    await box.press('Enter');
    assert.equal(await box.inputValue(), '/review:security ');
    assert.equal(await t.page.locator('[data-command-hint]').innerText(), '<component>');
    assert.deepEqual(requests, [
      {path: '/api/commands', project: t.data.projectId},
      {path: '/api/commands/review:security', project: t.data.projectId}
    ]);
  }}
]);
