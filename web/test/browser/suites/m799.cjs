const {suite, assert} = require('../lib.cjs');
const {json} = require('./_shared.cjs');

const viewports = ['desktop', 'mobile'];
const profiles = [{id: 'general', name: 'general', archived: false}, {id: 'specialist', name: 'Specialist', archived: false}];
const proposed = {id: 'fact-one', text: 'Prefers tabular summaries.', status: 'proposed', confidence: 0.92,
  evidence: [{session_id: 'session-one', message: 7, quote: 'I prefer tabular summaries.'}]};
const version = 'a'.repeat(64), next = 'b'.repeat(64), improved = 'c'.repeat(64);

async function noOverflow(t) {
  const widths = await t.page.evaluate(() => [document.documentElement.scrollWidth, innerWidth]);
  assert(widths[0] <= widths[1], `document overflows: ${widths[0]} > ${widths[1]}`);
}

async function pick(t, name, value) {
  const input = t.combo(name);
  await input.scrollIntoViewIfNeeded();
  await input.click();
  await input.fill(value);
  await t.page.getByRole('option', {name: value, exact: true}).waitFor();
  await input.press('Enter');
}

module.exports = suite('m799', [
  {name: 'm799 evidence and acceptance stay in the selected profile', viewports, needs: ['project'], fn: async t => {
    let rows = [proposed];
    await t.page.route('**/api/projects/*/profiles', route => json(route, {profiles, schedules: []}));
    await t.page.route(/\/api\/sessions\?project=/, route => json(route, [
      {id: 'session-one', goal: 'General chat', profile_id: 'general', status: 'completed'},
      {id: 'session-two', goal: 'Specialist chat', profile_id: 'specialist', status: 'completed'}
    ]));
    await t.page.route('**/profiles/general/user-model', route => json(route, {facts: rows, jobs: [], auto_accept: false}));
    await t.page.route('**/profiles/specialist/user-model', route => json(route, {facts: [], jobs: [], auto_accept: false}));
    await t.page.route('**/profiles/general/user-model/facts/fact-one', route => {
      assert.equal(route.request().method(), 'PUT');
      rows = [{...proposed, ...route.request().postDataJSON()}];
      return json(route, rows[0]);
    });
    await t.open({view: 'memory'});
    const panel = t.page.locator('[data-user-model]');
    await panel.getByText('Prefers tabular summaries.', {exact: true}).waitFor();
    await panel.getByText('Evidence (1)', {exact: true}).click();
    await panel.getByText('I prefer tabular summaries.', {exact: true}).waitFor();
    await panel.getByRole('button', {name: 'Accept', exact: true}).click();
    await panel.locator('[data-fact="accepted"]').waitFor();
    await noOverflow(t);
    await t.shot(`m799-memory-${t.vpName}.png`);
    await pick(t, 'Fact profile', 'Specialist');
    await panel.getByText('No operator facts yet', {exact: true}).waitFor();
    assert.equal(await panel.getByText('Prefers tabular summaries.', {exact: true}).count(), 0);
  }},
  {name: 'm799 catalogue requires warning approval and presents updates and improvement diffs', viewports, needs: ['project'], fn: async t => {
    const calls = [];
    let installed = [], proposals = [];
    const listing = () => ({
      sources: [{id: 'source', kind: 'local', location: '/arboretum/catalogue'}],
      catalogue: [{id: 'entry', source_id: 'source', name: 'summaries', description: 'Tabular notes', version}],
      installed, proposals, jobs: [],
    });
    const scan = {version, review: 'review-one', content: 'Example skill text.', diff: '',
      findings: [{code: 'invisible_unicode', line: 5, blocked: false, detail: 'This line contains invisible characters.'}]};
    await t.page.route('**/api/projects/*/profiles', route => json(route, {profiles, schedules: []}));
    await t.page.route('**/api/projects/*/skills-hub', route => json(route, listing()));
    await t.page.route('**/skills-hub/catalogue/entry/preview', route => json(route, scan));
    await t.page.route('**/skills-hub/catalogue/entry/install', route => {
      calls.push(route.request().postDataJSON());
      installed = [{id: 'skill', name: 'summaries', version, update: next, grants: ['general'], uses: 1, completed: 1, failed: 0}];
      proposals = [{id: 'improve', skill_id: 'skill', base: version, reason: 'Keep failed checks distinct.', status: 'proposed'}];
      return json(route, installed[0], 201);
    });
    await t.page.route('**/skills-hub/installed/skill/update-preview', route => json(route, {...scan,
      version: next, findings: [], diff: '--- Installed\n+++ Proposed\n@@ -1 +1 @@\n-Old text\n+New text\n'}));
    await t.page.route('**/skills-hub/proposals/improve', route => {
      const body = route.request().postDataJSON();
      if (body.action === 'approve') {
        calls.push(body); proposals = [{...proposals[0], status: 'accepted'}]; return json(route, {status: 'accepted'});
      }
      return json(route, {...scan, review: 'review-three', version: improved, findings: [],
        diff: '--- Installed\n+++ Proposed\n@@ -1 +1 @@\n-Old text\n+Report unknown checks separately.\n'});
    });
    await t.open({view: 'skills'});
    await t.page.getByRole('tab', {name: 'Skills Hub', exact: true}).click();
    const hub = t.page.locator('[data-skills-hub]');
    await hub.getByLabel('Search catalogue').fill('missing');
    await hub.getByText('No matching skills').waitFor();
    await hub.getByLabel('Search catalogue').fill('tabular');
    await hub.getByRole('button', {name: 'Preview skill'}).click();
    await hub.getByText('This line contains invisible characters.', {exact: false}).waitFor();
    const install = hub.getByRole('button', {name: 'Install pinned skill', exact: true});
    assert(await install.isDisabled());
    await hub.getByLabel('Approve these warnings for this version').check();
    await noOverflow(t);
    await t.shot(`m799-skills-${t.vpName}.png`);
    await install.click();
    await hub.getByRole('tab', {name: 'Pinned skills'}).click();
    await hub.getByRole('button', {name: 'Review source version'}).click();
    await hub.getByText('+New text', {exact: true}).waitFor();
    await hub.getByRole('tab', {name: 'Improvements'}).click();
    await hub.getByText('Keep failed checks distinct.', {exact: true}).waitFor();
    await hub.getByRole('button', {name: 'Review improvement'}).click();
    await hub.getByText('+Report unknown checks separately.', {exact: true}).waitFor();
    await hub.getByRole('button', {name: 'Approve improvement', exact: true}).click();
    await hub.getByText('accepted', {exact: true}).waitFor();
    assert.deepEqual(calls, [
      {profile_id: 'general', review: 'review-one', approve_warnings: true},
      {action: 'approve', review: 'review-three', approve_warnings: false},
    ]);
  }},
  {name: 'm799 older controller has an honest unavailable state', viewports, needs: ['project'], fn: async t => {
    await t.page.route('**/api/projects/*/profiles', route => json(route, {profiles, schedules: []}));
    await t.page.route('**/profiles/general/user-model', route => json(route, {error: 'not found'}, 404));
    await t.page.route('**/projects/*/skills-hub', route => json(route, {error: 'not found'}, 404));
    await t.open({view: 'memory'});
    await t.page.getByText('This controller has no operator facts endpoint.', {exact: false}).waitFor();
    await t.go('skills');
    await t.page.getByRole('tab', {name: 'Skills Hub', exact: true}).click();
    await t.page.getByText('This controller has no Skills Hub endpoint.', {exact: false}).waitFor();
    await noOverflow(t);
  }},
]);
