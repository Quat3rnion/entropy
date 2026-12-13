// M7.40: searchable rule pickers (RulePicker.svelte) for tool permissions, MCP resource fields, profile tool rules and agent tool
// allowlists, and plain operator copy on the Providers page. Catalogue, permissions, agents, profiles and providers are mocked.
// M740_BEFORE=1 runs only the Providers screenshot test and skips its assertions, to record the page before the copy change.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm740');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const BEFORE = process.env.M740_BEFORE === '1';

const TOOLS = [
  {name: 'read', description: 'Read a file with line numbers. Bounded.'}, {name: 'render', description: 'Show a page to the operator.'},
  {name: 'repo_map', description: 'Summarize the checkout.'}, {name: 'grep', description: 'Search file contents.'},
  {name: 'managed_shell', description: 'Run a command in the sandbox.'}, {name: 'mcp', description: 'Call a read-only MCP tool.'},
  {name: 'tests', description: 'Run the test command.'}, {name: 'web_fetch', description: 'Fetch a web page.'}
];
const EXT = [
  {name: 'lookup_item', source: {kind:'mcp', id:'e1', label:'docs-a'}},
  {name: 'search_docs', source: {kind:'mcp', id:'e2', label:'docs-b'}},
  {name: 'plugin_4_demo_check', source: {kind:'plugin', id:'demo', label:'Demo', runtime:'lua'}},
  {name: 'provider_web_search', source: {kind:'capability', id:'p1', label:'Search provider'}},
];
function catalog(t, {toolsStatus = 200} = {}) {
  const st = {toolGets: 0, toolsStatus, scopes: []};
  fake(t.page).route(['GET /api/tools/catalogue'], r => {
    const params = Object.fromEntries(new URL(r.request().url()).searchParams);
    st.scopes.push(params);
    st.toolGets++;
    const tools = params.profile === 'prof-build' ? TOOLS.filter(x => ['read', 'grep'].includes(x.name)) : TOOLS;
    return st.toolsStatus === 200 ? json(r, [...tools.map(x => ({...x, input_schema: {type: 'object'}, source:{kind:'builtin'}})), ...(!params.profile ? EXT.map(x => ({description: '', input_schema: {type: 'object'}, ...x})) : [])]) : json(r, {error: st.toolsStatus === 404 ? 'not found' : 'tool registry is locked'}, st.toolsStatus);
  }, {url: /\/api\/tools\/catalogue(?:\?|$)/});
  return st;
}
const panel = H.panel;
const list = t => t.page.locator('ul.rp-list[role=listbox]');
const optionTexts = async t => (await list(t).locator('[role=option]').allInnerTexts()).map(x => x.split('\n')[0].trim());
const rowPicker = (t, i) => panel(t).locator('.rule').nth(i).getByRole('combobox', {name: /Tool pattern/});
const visible = t => t.page.locator('#cc-panel').innerText();

module.exports = suite('m740', [
  {name: 'm740 permissions: the tool pattern picker lists the controller tools by source, filters as you type, offers "Use pattern" with live matches, and saved rules round-trip unchanged', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, skip: BEFORE, fn: async t => {
    if (BEFORE) return;
    const rules = [{tool: 'read', path: 'src/**', permission: 'allow'}, {tool: 'mcp__github__*', permission: 'deny'}];
    const cat = catalog(t); const st = H.fakePerm(t, {sets: {reviewer: {default: 'deny', order: 'last_match', rules}}});
    await H.cc(t, 'Tool permissions'); await H.pick(t, 'Agent', /reviewer/); await panel(t).locator('.rule').nth(1).waitFor();
    assert.deepEqual(await panel(t).getByRole('combobox', {name: /Tool pattern/}).evaluateAll(es => es.map(e => e.value)), ['read', 'mcp__github__*']);
    const m0 = panel(t).locator('#rm-0'), m1 = panel(t).locator('#rm-1');
    await t.page.waitForFunction(() => /known tool/.test(document.querySelector('#rm-0')?.textContent ?? ''));
    assert.equal((await m0.innerText()).trim(), 'A known tool.'); assert.equal((await m1.innerText()).trim(), 'Matches nothing yet among the 10 known tools.');
    assert.deepEqual(cat.scopes, [{project:t.data.projectId}]);
    assert.equal(await rowPicker(t, 1).getAttribute('aria-describedby'), await m1.getAttribute('id'), 'the matches line is not the description of the field');
    assert.equal(cat.toolGets, 1, 'each picker read the catalogue again');
    // Add a rule and type a pattern: the list shows "Use pattern" first and only the tools it matches, grouped by source.
    await panel(t).getByRole('button', {name: 'Add rule'}).click(); const p2 = rowPicker(t, 2); await p2.scrollIntoViewIfNeeded(); await p2.click(); await list(t).waitFor();
    assert.ok((await list(t).locator('.rp-group').allInnerTexts()).some(g => /Built-in tools/i.test(g)), 'no source group');
    assert.deepEqual(await list(t).locator('.rp-group').evaluateAll(es => es.map(e => e.textContent.trim())), ['Built-in tools', 'Plugin: Demo', 'Provider capabilities']);
    assert.equal(await p2.getAttribute('aria-expanded'), 'true');
    await p2.pressSequentially('re*'); await t.page.waitForTimeout(100);
    const opts = await optionTexts(t); assert.deepEqual(opts, ['Use pattern "re*"', 'read', 'render', 'repo_map']);
    assert.match(await list(t).locator('[data-custom]').innerText(), /Matches 3 known tools: read, render, repo_map\./);
    assert.equal(await p2.getAttribute('aria-activedescendant'), await list(t).locator('[role=option]').first().getAttribute('id'));
    await t.shot(`m740-perm-pattern-${t.vpName}.png`);
    await t.page.keyboard.press('Enter'); await list(t).waitFor({state: 'detached'}); assert.equal(await p2.inputValue(), 're*');
    assert.match(await panel(t).locator('#rm-2').innerText(), /Matches 3 known tools/);
    // Plain text filters by name first and by description; a known tool is chosen with the keyboard.
    await p2.fill(''); await p2.pressSequentially('file'); await list(t).waitFor(); assert.deepEqual((await optionTexts(t)).slice(0, 3), ['Use pattern "file"', 'grep', 'read']);
    await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter'); assert.equal(await p2.inputValue(), 'read');
    // The list follows the field when the page moves under it (layout, anchoring), and the operator scrolling closes it.
    await p2.click(); await list(t).waitFor(); await t.page.evaluate(() => scrollBy(0, -40)); await t.page.waitForTimeout(150);
    const gap = await t.page.evaluate(() => document.querySelector('ul.rp-list')?.getBoundingClientRect().top - document.activeElement.closest('.combo-box').getBoundingClientRect().bottom);
    assert.ok(gap >= 0 && gap <= 8, 'the list did not stay with the field after a scroll: ' + gap);
    await t.page.mouse.move(5, 300); await t.page.mouse.wheel(0, 120); await list(t).waitFor({state: 'detached'}); await p2.click(); await list(t).waitFor();
    await p2.fill('tests'); await t.page.keyboard.press('Escape'); await list(t).waitFor({state: 'detached'}); assert.equal(await p2.inputValue(), 'tests', 'Escape lost the text');
    await panel(t).locator('.rule').nth(2).getByLabel('Permission').selectOption('allow');
    await panel(t).getByRole('button', {name: 'Save policy'}).click(); await t.page.locator('.note.ok', {hasText: 'Permissions saved for reviewer.'}).waitFor();
    assert.deepEqual(st.calls.at(-1).body, {default: 'deny', order: 'last_match', rules: [...rules, {tool: 'tests', permission: 'allow'}]});
    await H.noOverflow(t);
  }},
  {name: 'm740 permissions: MCP server and tool name fields share the catalogue; names follow the server pattern', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    catalog(t); H.fakePerm(t, {sets: {reviewer: {default: 'deny', order: 'last_match', rules: [{tool: 'mcp', server: 'docs-?', permission: 'allow'}]}}});
    await H.cc(t, 'Tool permissions'); await H.pick(t, 'Agent', /reviewer/); const row = panel(t).locator('.rule').first(); await row.waitFor();
    assert.equal(await row.locator('details.rule-resource').getAttribute('open'), '', 'resource matchers are closed although set');
    const server = row.getByRole('combobox', {name: 'MCP server'}); assert.equal(await server.inputValue(), 'docs-?');
    assert.match(await row.locator('[data-rule-picker=mcp-servers] [data-matches]').innerText(), /Matches 2 known MCP servers: docs-a, docs-b\./);
    const name = row.getByRole('combobox', {name: 'MCP tool name'}); await name.scrollIntoViewIfNeeded(); await name.click(); await list(t).waitFor();
    assert.deepEqual(await optionTexts(t), ['lookup_item', 'search_docs']);
    const groups = await list(t).locator('.rp-group').evaluateAll(es => es.map(e => e.textContent.trim())); assert.deepEqual(groups, ['MCP server docs-a', 'MCP server docs-b']);
    await t.page.keyboard.press('Escape'); await server.fill('docs-b'); await name.click(); await list(t).waitFor(); assert.deepEqual(await optionTexts(t), ['search_docs']); await t.page.keyboard.press('Enter'); assert.equal(await name.inputValue(), 'search_docs');
    const probe = panel(t).getByRole('combobox', {name: 'Tool name', exact: true}); await probe.scrollIntoViewIfNeeded(); await probe.pressSequentially('mc'); await list(t).waitFor(); assert.equal((await optionTexts(t))[0], 'mcp'); await t.page.keyboard.press('Enter');
    assert.equal(await probe.inputValue(), 'mcp'); assert.match(await panel(t).locator('[data-verdict]').innerText(), /^deny: no rule matches/);
    await t.shot('m740-perm-mcp.png');
  }},
  {name: 'm740 permissions: no tool list (404) or a failed read still takes a typed pattern and says why matches are missing; Retry reads again', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    const cat = catalog(t, {toolsStatus: 404}); H.fakePerm(t, {sets: {reviewer: {default: 'deny', order: 'last_match', rules: [{tool: 'read*', permission: 'allow'}]}}});
    await H.cc(t, 'Tool permissions'); await H.pick(t, 'Agent', /reviewer/); const row = panel(t).locator('.rule').first(); await row.waitFor();
    await t.page.waitForFunction(() => /does not list/.test(document.querySelector('#rm-0')?.textContent ?? ''));
    assert.equal((await panel(t).locator('#rm-0').innerText()).trim(), 'This controller does not list its tools. You can still type a pattern.');
    assert.ok(!(await rowPicker(t, 0).isDisabled())); await rowPicker(t, 0).fill('grep*'); assert.equal(await rowPicker(t, 0).inputValue(), 'grep*');
    // The catalogue is read once per page load; a new load reads it again. A failed read is an error with Retry.
    cat.toolsStatus = 500; await t.page.reload(); await H.cc(t, 'Tool permissions'); await H.pick(t, 'Agent', /reviewer/); const row2 = panel(t).locator('.rule').first(); await row2.waitFor();
    await t.page.waitForFunction(() => /Could not load/.test(document.querySelector('#rm-0')?.textContent ?? ''));
    assert.match(await panel(t).locator('#rm-0').innerText(), /Could not load the tools list: .*tool registry is locked.*You can still type a pattern/);
    cat.toolsStatus = 200; const before = cat.toolGets; await panel(t).locator('#rm-0').getByRole('button', {name: 'Retry'}).click();
    await t.page.waitForFunction(() => /known tool/.test(document.querySelector('#rm-0')?.textContent ?? ''));
    assert.equal(cat.toolGets, before + 1); assert.match(await panel(t).locator('#rm-0').innerText(), /Matches 0|Matches 1 known tool: read|Matches nothing yet/);
    await H.noOverflow(t);
  }},
  {name: 'm740 agents: the tool allowlist uses the same picker; Enter adds the first match as a chip, a name the controller does not list is flagged, Backspace removes, typed names without Enter are saved too, Save sends the exact list', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    await H.agentAuth(t, 'admin'); catalog(t); const st = H.fakeAgents(t, {orch: {...H.defOrch, tool_allow: ['read', 'goal_update']}}); await fake(t.page).route(['GET /api/providers'], r => json(r, []));
    await H.cc(t, 'Agents'); const form = t.page.getByRole('form', {name: 'Orchestrator'}); await form.waitFor();
    const chips = form.getByRole('list', {name: 'Selected Tool allowlist'}); await chips.waitFor();
    assert.deepEqual(await chips.locator('li > .truncate').allInnerTexts(), ['read', 'goal_update']); assert.deepEqual(await chips.locator('li[data-unknown] > .truncate').allInnerTexts(), ['goal_update']); assert.equal(await chips.locator('li[data-unknown] .rp-unknown').innerText(), 'not listed');
    assert.match(await form.locator('[data-matches]').innerText(), /2 tools allowed\. Not a known tool: goal_update\. The controller compares exact names\./);
    const box = form.getByRole('combobox', {name: 'Tool allowlist'}); await box.scrollIntoViewIfNeeded(); await box.click(); await box.pressSequentially('gre'); await list(t).waitFor();
    assert.deepEqual(await optionTexts(t), ['grep', 'Use name "gre"'], 'a known match must come before the typed name in an allowlist');
    await t.page.keyboard.press('Enter'); assert.equal(await box.inputValue(), ''); await box.pressSequentially('custom_tool'); await t.page.keyboard.press('Enter');
    await box.pressSequentially('tests'); await t.page.keyboard.press('Enter');
    await t.shot(`m740-allowlist-${t.vpName}.png`);
    await t.page.keyboard.press('Escape'); await t.page.keyboard.press('Backspace'); assert.equal(await chips.locator('li').count(), 4);
    // Text typed and left without Enter is said on the status line and Save sends it too; nothing moves when the field loses focus.
    await box.pressSequentially('web_fetch, extra'); await t.page.keyboard.press('Escape'); assert.match(await form.locator('[data-matches]').innerText(), /"web_fetch, extra" is not a chip yet\. Save adds it/); await form.getByRole('button', {name: 'Save orchestrator'}).click(); await t.page.locator('.note.ok', {hasText: 'Orchestrator saved.'}).waitFor();
    assert.deepEqual(st.calls.at(-1).body.tool_allow, ['read', 'goal_update', 'grep', 'custom_tool', 'web_fetch', 'extra']); assert.equal(await box.inputValue(), '', 'the saved names stay typed in the field'); assert.equal(await chips.locator('li').count(), 6);
    await panel(t).getByRole('button', {name: 'Add global agent'}).click(); const f2 = t.page.getByRole('form', {name: 'Agent definition'}); await f2.getByRole('combobox', {name: 'Tool allowlist'}).waitFor();
    assert.match(await f2.locator('[data-matches]').innerText(), /Empty list: the agent may use every tool that its tool permissions allow\./);
    await H.noOverflow(t);
  }},
  {name: 'm740 profiles: tool rules are rows with the same picker; other matchers are kept; JSON and rows switch without loss; Save sends the rules unchanged plus the new one', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    const cat = catalog(t); const project = t.data.projectId, path = `/api/projects/${project}/profiles`, calls = [];
    const rules = [{tool: 'read', path: 'src/**', permission: 'allow'}, {pattern: 'grep*', permission: 'ask'}];
    const base = {archived: false, description: '', avatar: '', agent: null, skill_ids: [], secret_refs: [], schedules: []};
    const rows = [{...base, id: 'general', name: 'general', permissions: {default: 'deny', rules: [], order: 'last_match'}}, {...base, id: 'prof-build', name: 'Build', permissions: {default: 'deny', rules, order: 'last_match'}}];
    await fake(t.page).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: rows, schedules: []}), {url: `**${path}`});
    await fake(t.page).route(['GET /api/projects/{project}/profiles/choices'], r => json(r, {agents: [], orchestrator: 'orchestrator', skills: [], secret_refs: []}), {url: `**${path}/choices`});
    await fake(t.page).route(['PUT /api/projects/{project}/profiles/{id}'], r => { const b = r.request().postDataJSON(); calls.push(b); Object.assign(rows[1], b); return json(r, rows[1]); }, {url: `**${path}/prof-build`});
    await t.open({view: 'settings'}); await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name: 'Profiles', exact: true}).click();
    await t.page.locator('[data-profile=prof-build]').getByRole('button', {name: 'Edit'}).click(); const ed = t.page.locator('[data-profile-rules]'); await ed.waitFor();
    assert.deepEqual(await ed.locator('[role=combobox]').evaluateAll(es => es.map(e => e.value)), ['read', 'grep*']);
    await t.page.waitForFunction(() => /known tool/.test(document.querySelector('[data-profile-rule="0"] [data-matches]')?.textContent ?? ''));
    assert.deepEqual(cat.scopes, [{project, profile:'prof-build'}]);
    assert.match(await ed.locator('[data-profile-rule="0"] [data-matches]').innerText(), /A known tool\. Also matches on: path src\/\*\*\./);
    assert.match(await ed.locator('[data-profile-rule="1"] [data-matches]').innerText(), /Matches 1 known tool: grep\./);
    await t.page.getByRole('button', {name: 'Save profile'}).click(); await t.page.waitForFunction(() => !document.querySelector('[data-profile-rules]'));
    assert.deepEqual(calls.at(-1).permissions.rules, rules, 'an untouched profile did not round-trip');
    await t.page.locator('[data-profile=prof-build]').getByRole('button', {name: 'Edit'}).click(); await ed.waitFor();
    await ed.getByRole('button', {name: 'Add rule'}).click(); const p = ed.locator('[data-profile-rule="2"]').getByRole('combobox', {name: /Tool pattern/}); await p.scrollIntoViewIfNeeded(); await p.click(); await p.pressSequentially('gr*'); await list(t).waitFor();
    assert.deepEqual(await optionTexts(t), ['Use pattern "gr*"', 'grep']); await t.page.keyboard.press('Enter');
    await ed.locator('[data-profile-rule="2"]').getByLabel('Permission').selectOption('deny');
    await ed.getByRole('button', {name: 'JSON'}).click(); const text = JSON.parse(await ed.getByLabel('Tool rules (JSON array)').inputValue()); assert.deepEqual(text, [...rules, {tool: 'gr*', permission: 'deny'}]);
    await ed.getByLabel('Tool rules (JSON array)').fill('[oops'); await ed.getByRole('button', {name: 'Rows'}).click(); assert.match(await ed.innerText(), /Enter valid JSON for the tool rules\. The rows were not changed\./);
    await ed.getByLabel('Tool rules (JSON array)').fill(JSON.stringify(text)); await ed.getByRole('button', {name: 'Rows'}).click(); await ed.locator('[data-profile-rule="2"]').waitFor();
    await t.shot(`m740-profile-rules-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Save profile'}).click(); await t.page.waitForFunction(() => !document.querySelector('[data-profile-rules]'));
    assert.deepEqual(calls.at(-1).permissions.rules, [...rules, {tool: 'gr*', permission: 'deny'}]);
    await H.noOverflow(t);
  }},
  {name: 'm740 providers: visible notes are plain words for an operator (no HTTP codes, API paths or cipher names); warnings stay; status codes and errors are in Details', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const PVS = [
      {id: 'prv-1111-aaaa', name: 'Hosted main', kind: 'hosted', model: 'big-1', endpoint: 'https://api.example/v1', auth: {type: 'inline', secret: H.BLOB}, enabled: true, models: []},
      {id: 'prv-2222-bbbb', name: 'Backup', kind: 'hosted', model: 'b-1', endpoint: 'https://backup.example/v1', auth: {type: 'env', var: 'BACKUP_KEY'}, enabled: true, models: []},
      {id: 'prv-3333-cccc', name: 'Local llama', kind: 'local', model: 'llama', endpoint: null, auth: {type: 'none'}, enabled: true, models: []}
    ];
    fake(t.page).route(['GET /api/providers'], r => json(r, PVS));
    fake(t.page).route(['GET /api/providers/{id}/auth'], r => { const id = r.request().url().split('/').slice(-2)[0]; return id === 'prv-3333-cccc' ? json(r, {error: 'credential store is busy'}, 503) : json(r, id === 'prv-2222-bbbb' ? {status: 'missing', source: 'env:BACKUP_KEY'} : {status: 'present'}); });
    fake(t.page).route(['POST /api/providers/{id}/test'], r => {
      const id = r.request().url().split('/').slice(-2)[0];
      if (id === PVS[0].id) {
        PVS[0].models = ['big-1', 'big-2'];
        return json(r, {id, ok: true, status: 200, auth: {status: 'present'}, models: PVS[0].models, error: null});
      }
      return json(r, {id, ok: false, status: 401, auth: {status: 'present'}, models: [], error: 'the key was refused'});
    });
    fake(t.page).route(['POST /api/providers/{id}/models/refresh'], r => json(r, {ok: false, status: 404, models: [], error: 'the endpoint does not list models'}));
    fake(t.page).route(['GET /api/concurrency'], r => json(r, {error: 'not found'}, 404)); fake(t.page).route(['GET /api/queue'], r => json(r, {error: 'not found'}, 404));
    fake(t.page).route(['GET /api/providers/presets'], r => json(r, []), {url: /\/api\/providers\/presets(\/oauth)?$/});
    await H.cc(t, 'Providers'); await t.page.locator('[data-provider]').nth(2).waitFor(); await t.page.waitForTimeout(400);
    const card = id => t.page.locator(`[data-provider="${id}"]`);
    await card('prv-1111-aaaa').getByRole('button', {name: /^Test provider/}).click(); await card('prv-1111-aaaa').locator('[data-test]').waitFor();
    if (!BEFORE) await card('prv-1111-aaaa').locator('[data-models-line]').getByText('2 discovered', {exact: true}).waitFor({timeout: 2000});
    await card('prv-2222-bbbb').getByRole('button', {name: /^Test provider/}).click(); await card('prv-2222-bbbb').locator('[data-test]').waitFor();
    await card('prv-2222-bbbb').getByRole('button', {name: /^Refresh the models/}).click(); await card('prv-2222-bbbb').locator('[data-refresh]').waitFor();
    await H.addProvider(t, 'custom'); await t.page.waitForTimeout(250);
    const full = async name => t.page.screenshot({path: require('path').join(process.env.SHOT_DIR ?? '/arboretum/entropy-pickers-shots', name), fullPage: true});
    if (process.env.SHOT_DIR) await full(`m740-providers-${BEFORE ? 'before' : 'after'}-${t.vpName}.png`);
    if (BEFORE) return;
    // 5.02: the capabilities panel is a disclosure; its grant warning is visible when the section is opened.
    const capsDisc = card('prv-1111-aaaa').locator('[data-caps-disclosure="prv-1111-aaaa"]');
    if (await capsDisc.count() && !(await capsDisc.evaluate(e => e.open))) await capsDisc.locator('summary').click();
    const text = await visible(t);
    for (const re of [/HTTP \d{3}/, /\(\d{3}\)/, /\/api\//, /\bGET \//, /AES|GCM|cipher/i, /returned 404/]) assert.doesNotMatch(text, re, `visible developer detail: ${re}`);
    // Warnings that matter stay visible.
    assert.match(text, /Secrets stay on the controller host/); assert.match(text, /A capability is a credential grant|A low cap makes chat answer "Model busy"/);
    const ok = card('prv-1111-aaaa').locator('[data-test]'); assert.match(await ok.innerText(), /Live request: The model-list request succeeded\. This does not test chat\./);
    await ok.locator('[data-test-details] summary').click(); assert.equal((await ok.locator('[data-test-status]').innerText()).trim(), 'HTTP 200');
    const bad = card('prv-2222-bbbb').locator('[data-test]'); assert.match(await bad.innerText(), /The endpoint answered, but the request failed\.[\s\S]*Reason: the key was refused/);
    const rf = card('prv-2222-bbbb').locator('[data-refresh]'); assert.match(await rf.innerText(), /Model refresh failed\. 0 models found\. the endpoint does not list models/); assert.match(await rf.locator('details').textContent(), /HTTP 404/);
    const ae = card('prv-3333-cccc').locator('[data-auth-error]'); assert.match(await ae.innerText(), /Could not check the credential\. credential store is busy/); assert.match(await ae.locator('details').textContent(), /\/providers\/prv-3333-cccc\/auth.*503/);
    const absent = t.page.locator('[data-conc-absent]').first(); assert.equal(await absent.getAttribute('role'), 'status'); assert.match(await absent.innerText(), /This controller does not offer concurrency caps\./); assert.match(await absent.locator('details').textContent(), /\/concurrency.*404/);
    assert.match(await t.page.locator('[data-queue-absent]').innerText(), /This controller has no provider queue\./);
    assert.match(await t.page.locator('#pv-form').innerText(), /The controller stores the key encrypted\. This page cannot read it back\./);
    await H.noOverflow(t);
  }},
  {name: 'm740 providers: a controller without provider management is a status note in plain words; a failed read is an alert with Retry and the details on demand', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    let status = 404; fake(t.page).route(['GET /api/providers'], r => json(r, {error: status === 404 ? 'not found' : 'database is locked'}, status));
    await H.cc(t, 'Providers'); const n = t.page.locator('[data-providers-absent]'); await n.waitFor(); assert.equal(await n.getAttribute('role'), 'status');
    assert.match(await n.innerText(), /This controller cannot manage providers\./); assert.doesNotMatch(await n.innerText(), /404|\/api|\/providers/); assert.match(await n.locator('details').textContent(), /\/providers.*404/);
    status = 500; await t.page.getByRole('button', {name: 'Refresh'}).first().click(); const e = t.page.locator('[data-providers-error]'); await e.waitFor(); assert.equal(await e.getAttribute('role'), 'alert');
    assert.match(await e.innerText(), /Could not read the providers\. database is locked/); assert.equal(await e.getByRole('button', {name: 'Retry'}).count(), 1);
    await e.locator('summary').click(); assert.match(await e.locator('details').innerText(), /\/providers answered HTTP 500/);
  }},
  {name: 'm740 providers layout: the page lists only configured providers with their status; Add provider opens a searchable catalog with sign-in method and badges and a custom endpoint; a sign-in preset opens the sign-in, a key preset the key form; keyboard and Escape', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    if (BEFORE) return;
    const PRESETS = [
      {id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true},
      {id: 'openrouter', name: 'OpenRouter', kind: 'openai', base_url: 'https://openrouter.ai/api/v1', auth: {oauth_pkce: {}}, verified: true, sign_in: {unofficial: false}},
      {id: 'claude', name: 'Claude subscription', kind: 'anthropic', base_url: 'https://api.anthropic.com', auth: {oauth_pkce: {}}, verified: true, sign_in: {unofficial: true, paste_code: true}},
      {id: 'local', name: 'Local server (custom URL)', kind: 'openai', base_url: '', auth: 'local', verified: true}
    ];
    let list = [];
    fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'admin', name: 'admin', role: 'admin'}}));
    fake(t.page).route(['GET /api/providers'], r => json(r, list)); fake(t.page).route(['GET /api/providers/presets'], r => json(r, PRESETS)); fake(t.page).route(['GET /api/providers/presets/oauth'], r => json(r, PRESETS.filter(p => p.sign_in)));
    fake(t.page).route(['GET /api/providers/oauth/settings'], r => json(r, {apps: {}, allow_claude: false})); fake(t.page).route(['GET /api/providers/{id}/auth'], r => json(r, r.request().url().includes('prv-or') ? {status: 'present'} : {status: 'sign_in_expired'}));
    fake(t.page).route(['GET /api/concurrency', 'GET /api/queue'], r => json(r, {error: 'not found'}, 404), {url: /\/api\/(concurrency|queue)$/});
    await H.cc(t, 'Providers'); const empty = t.page.locator('[data-providers-empty]'); await empty.waitFor(); assert.match(await empty.innerText(), /No providers yet[\s\S]*Press Add provider/);
    assert.equal(await t.page.locator('[data-provider-picker], #provider-sign-in, #pv-form').count(), 0, 'catalog or setup clutter on the main page');
    if (process.env.SHOT_DIR) await t.page.screenshot({path: require('path').join(process.env.SHOT_DIR, `m740-providers-empty-${t.vpName}.png`), fullPage: true});
    const add = t.page.getByRole('button', {name: 'Add provider', exact: true}); await add.click(); const pk = t.page.locator('[data-provider-picker]'); await pk.locator('[data-preset-pick=openai]').waitFor();
    assert.equal(await add.getAttribute('aria-expanded'), 'true'); assert.ok(await pk.getByLabel('Search providers').evaluate(e => e === document.activeElement), 'focus did not move to the search');
    const row = id => pk.locator(`[data-preset-pick="${id}"]`).innerText().then(x => x.replace(/\s+/g, ' '));
    assert.match(await row('openai'), /API key official/); assert.match(await row('openrouter'), /Sign in official/); assert.match(await row('claude'), /Sign in unofficial/); assert.match(await row('local'), /Local server/); assert.doesNotMatch(await row('local'), /official/);
    await t.shot(`m740-providers-picker-${t.vpName}.png`);
    // Keyboard: type, ArrowDown to the first entry, Escape closes and returns focus.
    await t.page.keyboard.type('claude'); assert.deepEqual(await pk.locator('[data-preset-pick]').evaluateAll(es => es.map(e => e.dataset.presetPick)), ['claude', 'custom']);
    await t.page.keyboard.press('ArrowDown'); assert.equal(await t.page.evaluate(() => document.activeElement?.dataset.presetPick), 'claude');
    await t.page.keyboard.press('Escape'); await pk.waitFor({state: 'detached'}); assert.ok(await add.evaluate(e => e === document.activeElement), 'focus did not return to Add provider');
    // A sign-in preset opens the sign-in panel; a key preset opens the key form; only one setup is open.
    await H.addProvider(t, 'openrouter'); const sp = t.page.locator('#provider-sign-in'); await sp.getByRole('heading', {name: 'Sign in to OpenRouter'}).waitFor(); assert.equal(await t.page.locator('#pv-form').count(), 0);
    await t.shot(`m740-providers-signin-${t.vpName}.png`);
    await H.addProvider(t, 'openai'); const form = t.page.locator('#pv-form'); await form.getByRole('heading', {name: 'Add OpenAI'}).waitFor(); assert.equal(await sp.count(), 0, 'two setup panels are open');
    assert.equal(await form.getByLabel(/^Endpoint/).inputValue(), 'https://api.openai.com');
    await H.addProvider(t, 'custom'); await form.getByRole('heading', {name: 'Add a custom endpoint'}).waitFor(); assert.equal(await form.getByLabel(/^Endpoint/).inputValue(), '');
    // Configured providers show their status and every action, including sign-in actions for a signed-in provider.
    list = [{id: 'prv-or', name: 'My OpenRouter', kind: 'hosted', model: 'r-1', endpoint: 'https://openrouter.ai/api/v1', auth: {type: 'oauth', preset: 'openrouter'}, enabled: true, models: []},
      {id: 'prv-cl', name: 'Claude', kind: 'hosted', model: 'c-1', endpoint: 'https://api.anthropic.com', protocol: 'anthropic', auth: {type: 'oauth', preset: 'claude'}, enabled: false, models: []}];
    await form.getByRole('button', {name: 'Cancel'}).click(); await t.page.getByRole('button', {name: 'Refresh', exact: true}).first().click();
    const or = t.page.locator('[data-provider="prv-or"]'), cl = t.page.locator('[data-provider="prv-cl"]'); await or.waitFor();
    await or.locator('[data-auth]', {hasText: 'signed in'}).waitFor(); await cl.locator('[data-auth]', {hasText: 'sign-in expired'}).waitFor(); assert.match(await cl.innerText(), /disabled/);
    for (const name of ['Edit', 'Enable', 'Test', 'Refresh the models', 'Sign in to', 'Sign out', 'Delete']) assert.ok(await cl.getByRole('button', {name: new RegExp('^' + name)}).count() >= 1, `missing action ${name}`);
    await t.page.locator('[data-provider]').nth(1).scrollIntoViewIfNeeded(); await H.noOverflow(t);
    if (process.env.SHOT_DIR) await t.page.screenshot({path: require('path').join(process.env.SHOT_DIR, `m740-providers-configured-${t.vpName}.png`), fullPage: true});
  }}
]);
