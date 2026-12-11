const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm785');
const {json, projectStats} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const map = {
  status: 'available', revision: 'e5a61cdef26c4849e7b42bd1a63dc89e07d91136',
  built_at: '2026-12-02T08:00:00Z', text: 'src/lib.rs:\n  3: pub fn run<T>(arg: T)\n',
  tokens: 12, budget: 200, shown_files: 1, indexed_files: 3, shown_definitions: 1,
};

module.exports = suite('m785', [
  {name: 'm785 Projects opens a read-only map for the selected checkout and retries a cold index',
    viewports: ['desktop', 'mobile'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
      const project = 'prj-m785';
      await fake(t.page).route(['GET /api/projects/summary'], r => json(r, [{id: project, name: 'Map fixture', directory: '/srv/map', cards: {by_status: {}}}]));
      await fake(t.page).route(['GET /api/stats'], r => json(r, projectStats()), {url: '**/api/stats?*'});
      let requests = 0;
      await fake(t.page).route(['GET /api/projects/{project}/repo-map'], r => {
        assert.equal(r.request().method(), 'GET');
        return json(r, ++requests === 1 ? {status: 'building', reason: 'Repository map is not ready.'}
          : {...map, semantic_coverage: 'reduced', semantic_languages: ['rust'], partial: true});
      }, {url: `**/api/projects/${project}/repo-map`});
      await t.open({view: 'projects'});
      const open = t.page.locator(`[data-project-row="${project}"]`).getByRole('button', {name: 'Repository map'});
      await open.waitFor();
      assert.equal(requests, 0, 'only fetch a map when it is opened');
      await open.click();
      const dialog = t.page.getByRole('dialog', {name: 'Repository map: Map fixture'});
      await dialog.getByText('Repository map is not ready.').waitFor();
      await dialog.getByRole('button', {name: 'Retry'}).click();
      const output = dialog.getByLabel('Repository map contents');
      await output.waitFor();
      assert.match(await output.innerText(), /pub fn run<T>\(arg: T\)/);
      assert.equal(await dialog.locator('[data-map-revision]').innerText(), map.revision);
      assert.match(await dialog.locator('[data-map-size]').innerText(), /12 \/ 200 estimated tokens/);
      assert.equal(await dialog.locator('[data-map-age] time').getAttribute('datetime'), map.built_at);
      assert.equal(await dialog.getByText('Symbol indexing is limited to Rust.').count(), 1);
      assert.equal(await dialog.getByText('The index reached a scan limit. This map shows part of the checkout.').count(), 1);
      assert.equal(await t.page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), true);
      await t.shot(`m785-map-${t.vpName}.png`);
      await t.page.keyboard.press('Escape');
      await dialog.waitFor({state: 'hidden'});
      assert.equal(await open.evaluate(el => el === document.activeElement), true);
    }},
  {name: 'm785 chat shows path-only repo_map results with a coverage notice', needs: ['project'],
    noWaitRows: true, allowResourceErrors: true, fn: async t => {
      await t.page.addInitScript(payload => {
        const fetch = window.fetch.bind(window);
        window.fetch = (url, opts) => {
          if (!String(url).endsWith('/api/chat/stream')) return fetch(url, opts);
          const events = [
            ['tool_call', {id: 'map1', name: 'repo_map', arguments: {focus_paths: ['src/lib.rs']}}],
            ['tool_result', {id: 'map1', name: 'repo_map', output: JSON.stringify(payload)}],
            ['delta', 'Map read.'],
          ].map(([name, data]) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`).join('');
          return Promise.resolve(new Response(events, {headers: {'Content-Type': 'text/event-stream'}}));
        };
      }, {...map, text: 'src/lib.rs:\n', shown_definitions: 0, semantic_coverage: 'path_only', semantic_languages: []});
      H.fakeChat(t);
      await H.chatOpen(t);
      await H.composer(t).fill('Find run'); await t.page.keyboard.press('Enter');
      const row = t.page.locator('[data-tool-call="repo_map"][data-family="files"]');
      await row.locator('summary').click();
      assert.match(await row.locator('[data-tool-summary]').innerText(), /Read repository map.*src\/lib.rs/);
      assert.equal(await row.locator('[data-chip=tokens]').innerText(), '12 tokens');
      await row.locator('[data-kind=repomap]').getByLabel('Repository map contents').waitFor();
      assert.match(await row.getByLabel('Repository map contents').innerText(), /src\/lib\.rs/);
      assert.equal(await row.getByText('This build has no symbol parsers. This map lists file paths only.').count(), 1);
    }},
  {name: 'm785 project budget accepts a fixed size and restores the automatic default', needs: ['project'],
    noWaitRows: true, allowResourceErrors: true, fn: async t => {
      let settings = {publish_policy: 'patch_only', plan_mode: false, repo_map_budget: null, auto_triage: false, auto_review_profile: null};
      const patches = [];
      let received;
      const reverted = new Promise(resolve => { received = resolve; });
      await fake(t.page).route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
        if (r.request().method() === 'PATCH') {
          const data = r.request().postDataJSON();
          patches.push(data);
          settings = {...settings, ...data};
          if (patches.length === 2) received();
        }
        return json(r, settings);
      }, {url: `**/api/projects/${t.data.projectId}/settings`});
      await t.open({view: 'settings'});
      await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
      const region = t.page.getByRole('region', {name: 'Repository map', exact: true});
      const budget = region.getByRole('spinbutton', {name: 'Estimated tokens'});
      const save = region.getByRole('button', {name: 'Save map budget'});
      await budget.fill('8001');
      assert.ok(await save.isDisabled());
      assert.equal(await budget.getAttribute('aria-invalid'), 'true');
      assert.match(await region.innerText(), /0 to 8,000/);
      await region.getByRole('button', {name: 'Reset'}).click();
      assert.equal(await budget.inputValue(), '');
      await budget.fill('250');
      assert.match(await region.innerText(), /Unsaved changes/);
      await save.click({timeout: 5000});
      await t.page.getByText(/Repository map budget saved\./).waitFor();
      await region.getByText('Saved', {exact: true}).waitFor();
      await budget.fill('');
      await save.click({timeout: 5000});
      let timeout;
      try {
        await Promise.race([reverted, new Promise((_, reject) => { timeout = setTimeout(() => reject(new Error(`Expected two budget writes: ${JSON.stringify(patches)}`)), 3000); })]);
      } finally { clearTimeout(timeout); }
      assert.deepEqual(patches, [{repo_map_budget: 250}, {repo_map_budget: null}]);
    }},
]);
