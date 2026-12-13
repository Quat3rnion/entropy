// 2.03: an editor that opens away from its trigger is scrolled into view and gets the focus on the right field, and Cancel gives
// the focus back to the trigger. Every list here is long enough that the editor starts outside the viewport. The controller is
// MOCKED for every read the editors need and for the one preview POST, so the read-only pass writes nothing.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'reveal-editors');
const {json, projectStats} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const viewports = ['desktop', 'mobile'];
const at = '2026-12-01T10:00:00Z';
const pad = n => String(n).padStart(2, '0');

// The element is below the sticky header and above the footer.
async function inView(t, loc, what) {
  const r = await loc.evaluate(el => {
    const b = el.getBoundingClientRect(), head = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--chrome-h')) || 0;
    return {top: Math.round(b.top), bottom: Math.round(b.bottom), head, foot: Math.round(document.querySelector('.foot')?.getBoundingClientRect().top ?? innerHeight)};
  });
  assert.ok(r.top >= r.head - 2 && r.top <= r.foot - 16, `${what} is not in view: ${JSON.stringify(r)}`);
}
const active = t => t.page.evaluate(() => { const e = document.activeElement; return e ? `${e.tagName.toLowerCase()}#${e.id} "${(e.getAttribute('aria-label') || e.labels?.[0]?.innerText || e.innerText || '').trim().slice(0, 50)}"` : 'none'; });
async function focused(t, loc, what) {
  const handle = await loc.elementHandle();
  try { await t.page.waitForFunction(el => el === document.activeElement, handle, {timeout: 3000}); }
  catch { assert.fail(`${what} does not have the focus; the focus is on ${await active(t)}`); }
  await inView(t, loc, what);
}

// ---------- fixtures ----------
const providers = Array.from({length: 12}, (_, i) => ({id: `prv-${pad(i)}-reveal`, name: `Provider ${i + 1}`, kind: 'hosted', model: 'model-a', models: ['model-a'],
  endpoint: `https://p${i}.example/v1`, protocol: 'openai', auth: {type: 'none'}, enabled: true}));
const baseProfile = {archived: false, description: '', avatar: '', agent: null, permissions: {default: 'deny', rules: [], order: 'last_match'}, skill_ids: [], secret_refs: []};
const profiles = [{...baseProfile, id: 'general', name: 'general'}, ...Array.from({length: 10}, (_, i) => ({...baseProfile, id: `prof-${pad(i)}`, name: `Profile ${i + 1}`, description: 'A specialist profile with a description line.'}))];
async function fakeProfiles(t) {
  const path = `/api/projects/${t.data.projectId}/profiles`;
  await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles, schedules: []}), {url: `**${path}`});
  await fake(t.page).route(['GET /api/projects/{project}/profiles/choices'], r => json(r, {agents: [], orchestrator: 'orchestrator', skills: [], secret_refs: []}), {url: `**${path}/choices`});
}
const AG = name => ({name, soul_md: `# ${name}`, system_prompt: `You are ${name}.`, model: '', tool_allow: [], scope: 'global'});
const routes = Array.from({length: 10}, (_, i) => ({key: `agent-${pad(i)}`, project_id: null, primary: {provider_id: providers[0].id, model: 'model-a'}, fallbacks: []}));
const ROW = (id, name) => ({id, name, directory: `/srv/${id}`, git_url: null, repo: {branch: 'main', dirty: false, changed_files: 0}, cards: {by_status: {ready: 1}},
  running: 0, stalled: 0, sessions_active: 0, interactions_pending: 0, last_activity_at: at, sandbox: {mode: 'required', network: 'none', offline: false, local_only: false}, errors: {}});

module.exports = suite('reveal-editors', [
  {name: '2.03 providers: Edit and Add focus the visible Name field; Cancel returns the focus to the trigger', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    H.fakeProviders(t, providers); await H.cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(11).waitFor();
    const form = t.page.locator('#pv-form'), name = form.getByLabel('Name (required)', {exact: true});
    // Keyboard: Enter on Edit of the third provider.
    const edit = t.page.getByRole('button', {name: 'Edit provider Provider 3', exact: true});
    await edit.focus(); await t.page.keyboard.press('Enter'); await form.waitFor();
    await focused(t, name, 'the Name field after Edit'); assert.equal(await name.inputValue(), 'Provider 3');
    await t.shot(`reveal-provider-edit-${t.vpName}.png`);
    await form.getByRole('button', {name: 'Cancel', exact: true}).click(); await form.waitFor({state: 'detached'});
    await focused(t, edit, 'Edit provider Provider 3 after Cancel');
    // Add provider, custom endpoint: the trigger of the form is the picker entry, which is gone, so the focus goes back to Add provider.
    await H.addProvider(t, 'custom'); await focused(t, name, 'the Name field after Add provider');
    await form.getByRole('button', {name: 'Cancel', exact: true}).focus(); await t.page.keyboard.press('Enter'); await form.waitFor({state: 'detached'});
    await focused(t, t.page.getByRole('button', {name: 'Add provider', exact: true}), 'Add provider after Cancel');
  }},
  {name: '2.03 profiles: Create, Edit and Clone focus the visible profile name; Cancel returns the focus to the trigger', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    await fakeProfiles(t); await t.open({view: 'settings'});
    await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Profiles', exact: true}).click();
    await t.page.locator('[data-profile=prof-09]').waitFor();
    const editor = t.page.getByRole('region', {name: /^(Create|Edit|Clone) profile$/}), name = editor.getByLabel('Profile name');
    const create = t.page.getByRole('button', {name: 'Create profile', exact: true});
    await create.click(); await focused(t, name, 'Profile name after Create'); assert.equal(await name.inputValue(), '');
    await editor.getByRole('button', {name: 'Cancel', exact: true}).click(); await editor.waitFor({state: 'detached'});
    await focused(t, create, 'Create profile after Cancel');
    const edit = t.page.locator('[data-profile=prof-08]').getByRole('button', {name: 'Edit', exact: true});
    await edit.focus(); await t.page.keyboard.press('Enter'); await focused(t, name, 'Profile name after Edit'); assert.equal(await name.inputValue(), 'Profile 9');
    await t.shot(`reveal-profile-edit-${t.vpName}.png`);
    await editor.getByRole('button', {name: 'Cancel', exact: true}).click(); await editor.waitFor({state: 'detached'});
    await focused(t, edit, 'Edit of Profile 9 after Cancel');
    const clone = t.page.locator('[data-profile=prof-02]').getByRole('button', {name: 'Clone', exact: true});
    await clone.click(); await focused(t, name, 'Profile name after Clone');
    await editor.getByRole('button', {name: 'Cancel', exact: true}).click(); await focused(t, clone, 'Clone of Profile 3 after Cancel');
  }},
  {name: '2.03 model routes: Edit and Add focus the visible route editor; Cancel returns the focus to the trigger', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/model-routes'], r => json(r, routes));
    await fake(t.page).route(['GET /api/providers', 'GET /api/providers/{id}/auth'], r => (/\/auth$/.test(new URL(r.request().url()).pathname) ? json(r, {status: 'not_required'}) : json(r, providers)));
    H.fakeAgents(t, {globals: routes.map(r => AG(r.key))}); await H.cc(t, 'Agents');
    await t.page.locator('[data-route=agent-09]').waitFor();
    const form = t.page.locator('#mr-form');
    const edit = t.page.getByRole('button', {name: 'Edit the route for agent-02', exact: true});
    await edit.focus(); await t.page.keyboard.press('Enter'); await form.waitFor();
    await focused(t, form.getByRole('heading', {name: 'Edit the route for agent-02'}), 'the route editor heading after Edit');
    await t.shot(`reveal-route-edit-${t.vpName}.png`);
    await form.getByRole('button', {name: 'Cancel', exact: true}).click(); await form.waitFor({state: 'detached'});
    await focused(t, edit, 'Edit the route for agent-02 after Cancel');
    const add = t.page.getByRole('button', {name: 'Add model route', exact: true});
    await add.click(); await focused(t, form.getByRole('heading', {name: 'Add model route'}), 'the route editor heading after Add');
    assert.equal(await t.page.locator('ul[role=listbox]').count(), 0, 'a searchable select opened by itself');
    await form.getByRole('button', {name: 'Cancel', exact: true}).click(); await focused(t, add, 'Add model route after Cancel');
  }},
  {name: '2.03 skills hub: Preview focuses the visible review; Close review returns the focus to Preview', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    const version = 'a'.repeat(64);
    const catalogue = Array.from({length: 14}, (_, i) => ({id: `entry-${pad(i)}`, source_id: 'source', name: `skill ${i + 1}`, description: 'Writes tabular notes from a report.', version}));
    await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [{id: 'general', name: 'general', archived: false}], schedules: []}), {url: '**/api/projects/*/profiles'});
    await fake(t.page).route(['GET /api/projects/{project}/skills-hub'], r => json(r, {sources: [{id: 'source', kind: 'local', location: '/arboretum/catalogue'}], catalogue, installed: [], proposals: [], jobs: []}), {url: '**/api/projects/*/skills-hub'});
    await fake(t.page).route(['POST /api/projects/{project}/skills-hub/catalogue/{entry}/preview'], r => json(r, {version, review: 'review-one', content: 'Example skill text.', diff: '', findings: []}), {url: '**/skills-hub/catalogue/*/preview'});
    await t.open({view: 'skills'}); await t.page.getByRole('tab', {name: 'Skills Hub', exact: true}).click();
    const hub = t.page.locator('[data-skills-hub]'), last = hub.locator('li', {hasText: 'skill 14'}).getByRole('button', {name: 'Preview skill'});
    await last.click();
    await focused(t, hub.getByRole('heading', {name: 'Review skill 14'}), 'the review heading after Preview');
    await t.shot(`reveal-skill-review-${t.vpName}.png`);
    await hub.getByRole('button', {name: 'Close review', exact: true}).click();
    await focused(t, last, 'Preview skill of skill 14 after Close review');
  }},
  {name: '2.03 prices: Edit focuses the visible input price and Add the override form; Cancel returns the focus to the trigger', viewports, needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    const overrides = Array.from({length: 15}, (_, i) => ({provider_id: providers[0].id, model_id: `model-${pad(i)}`, input: 1, output: 2, cache_read: null, cache_write: null, reasoning: null, free: false}));
    fake(t.page).route(['GET /api/stats'], r => json(r, {error: 'not found'}, 404));
    fake(t.page).route(['GET /api/providers'], r => json(r, providers));
    fake(t.page).route(['GET /api/pricing'], r => json(r, {fetched_at: at, last_error: null, providers_known: 1, models_known: 15, overrides}));
    fake(t.page).route(['GET /api/pricing/lookup'], r => json(r, {price: null, source: 'unknown', priced: false}), {url: /\/api\/pricing\/lookup\?/});
    await t.open(); await t.go('stats');
    const p = t.page.locator('[data-prices]'); await p.locator('[data-override]').nth(14).waitFor();
    const form = p.locator('[data-override-form]');
    const edit = p.locator('[data-override$="/model-11"]').getByRole('button', {name: 'Edit', exact: true});
    await edit.click(); await focused(t, form.locator('input[data-price=input]'), 'the Input price after Edit');
    await t.shot(`reveal-price-edit-${t.vpName}.png`);
    await form.getByRole('button', {name: 'Cancel', exact: true}).click(); await form.waitFor({state: 'detached'});
    await focused(t, edit, 'Edit of model-11 after Cancel');
    const add = p.locator('#pr-add'); await add.focus(); await t.page.keyboard.press('Enter');
    await focused(t, form.getByRole('heading', {name: 'New override'}), 'the override form heading after Add override');
    assert.equal(await t.page.locator('ul[role=listbox]').count(), 0, 'a searchable select opened by itself');
    await form.getByRole('button', {name: 'Cancel', exact: true}).click(); await focused(t, add, 'Add override after Cancel');
  }},
  {name: '2.03 projects: Add project is in the first screen above a long list and focuses the visible project name', viewports, needs: ['project'], noWaitRows: true, fn: async t => {
    const rows = [ROW(t.data.projectId, 'Real board'), ...Array.from({length: 30}, (_, i) => ROW(`prj-reveal-${pad(i)}`, `Project ${i + 1}`))];
    await fake(t.page).route(['GET /api/projects/summary'], r => json(r, rows));
    await fake(t.page).route(['GET /api/stats'], r => json(r, projectStats({cost: 1, requests: 2})), {url: /\/api\/stats\?/});
    await t.open({view: 'projects'}); await t.page.locator('[data-project-row]').nth(30).waitFor({state: 'attached'});
    await t.page.evaluate(() => scrollTo(0, 0));
    const add = t.page.getByRole('button', {name: 'Add project', exact: true});
    await inView(t, add, 'Add project in the first screen');
    await add.focus(); await t.page.keyboard.press('Enter');
    const name = t.createForm().getByRole('textbox', {name: 'Project name'});
    await focused(t, name, 'Project name after Add project');
    await t.shot(`reveal-project-add-${t.vpName}.png`);
  }}
]);
