import {test} from 'node:test';
import assert from 'node:assert/strict';
import {scopeOf, scopeText, isTrusted, statusLabel, filterRecords, originText, installProblem, mcpView, toolAccess, callableTools, transportText, connectOutcome, manualProblem, manualPayload, blankSkill, blankMcp, rawSafe, searchPlan, searchQuery, narrow, keyQuery, indexStatus, syncBody, syncOutcome, syncText, mcpEntryView, previewState, mcpConsent, CAPABILITIES, slug, pluginProblem, blankPlugin, pluginPayload, pluginStatus, grantedCaps, grantProblem, receiptSummary, emitOutcome, eventOptions, dreamBadge, restorePlan, restoreResult, proposalView, splitFrontMatter, readinessView, readinessTarget, savedState, MCP_SOURCES, SKILL_WHAT} from '../src/lib/catalog.js';

const R = (o = {}) => ({id: 'e1', kind: 'skill', name: 'S', source: 'git:x', scope: 'user', status: 'available', trusted: false, config: {}, note: '', installed_at: null, ...o});

test('a record scope is read in all three shapes; trust needs the flag and an install time', () => {
  assert.deepEqual(scopeOf(R()), {type: 'user', id: ''}); assert.deepEqual(scopeOf(R({scope: {project: 'p1'}})), {type: 'project', id: 'p1'}); assert.deepEqual(scopeOf(R({scope: {type: 'project', id: 'p2'}})), {type: 'project', id: 'p2'}); assert.deepEqual(scopeOf(R({scope: {type: 'user'}})), {type: 'user', id: ''});
  assert.equal(scopeText(R({scope: {project: 'prj-12345678'}}), () => ''), 'project prj-1234'); assert.equal(scopeText(R({scope: {project: 'p'}}), () => 'Core'), 'project Core');
  assert.ok(!isTrusted(R({trusted: true}))); assert.ok(isTrusted(R({trusted: true, installed_at: 't'})));
  assert.equal(statusLabel(R()).label, 'proposal: untrusted'); assert.equal(statusLabel(R({trusted: true, installed_at: 't', status: 'enabled'})).tone, 'ok'); assert.equal(statusLabel(R({trusted: true, installed_at: 't', status: 'installed'})).label, 'approved, not enabled');
});
test('records filter by scope, trust and text; origin says where a record came from', () => {
  const l = [R({id: 'a', name: 'Alpha'}), R({id: 'b', name: 'Beta', scope: {project: 'p1'}, trusted: true, installed_at: 't'})];
  assert.deepEqual(filterRecords(l, {scope: 'user'}).map(r => r.id), ['a']); assert.deepEqual(filterRecords(l, {scope: 'p1'}).map(r => r.id), ['b']); assert.deepEqual(filterRecords(l, {show: 'proposals'}).map(r => r.id), ['a']); assert.deepEqual(filterRecords(l, {q: 'bet'}).map(r => r.id), ['b']);
  assert.equal(originText(R({source: 'skills.sh:o/r/s'})).kind, 'skills.sh'); assert.equal(originText(R({source: 'mcp-registry:x/y'})).kind, 'mcp-registry'); assert.equal(originText(R({source: 'path:/a'})).kind, 'manual'); assert.equal(originText(R({source: ''})).kind, 'unknown');
  assert.match(installProblem(false, 'n'), /Tick/); assert.match(installProblem(true, ' '), /note/); assert.equal(installProblem(true, 'ok'), '');
});
test('an MCP record is read for transport, env NAMES, tools and access; a tool is blocked unless classified read-only', () => {
  const v = mcpView(R({kind: 'mcp', config: {command: 'npx', args: ['-y', 'x@1'], env_names: ['API_KEY'], tools: [{name: 'a', description: 'A', inputSchema: {}}, {name: 'b'}], access: {a: 'read_only'}, server_name: 'srv', tested_at: 't'}}));
  assert.deepEqual(v.transport, {kind: 'command', command: 'npx', args: ['-y', 'x@1']}); assert.deepEqual(v.envNames, ['API_KEY']); assert.equal(toolAccess(v, 'a'), 'read_only'); assert.equal(toolAccess(v, 'b'), 'blocked'); assert.equal(toolAccess(v, 'zzz'), 'blocked'); assert.deepEqual(callableTools(v).map(t => t.name), ['a']); assert.equal(v.serverName, 'srv');
  assert.equal(mcpView(R({config: {url: 'https://h/mcp', transport: 'streamable-http'}})).transport.kind, 'url'); assert.equal(mcpView(R({config: {}})).transport, null); assert.equal(transportText(null), 'no transport in the configuration'); assert.match(transportText(v.transport), /process npx -y x@1/);
  assert.match(mcpConsent({kind: 'command'}), /runs a process on the controller host/); assert.match(mcpConsent({kind: 'url'}), /contacts a network endpoint/);
});
test('a connect answer is only claimed when ok is a boolean', () => {
  assert.deepEqual(connectOutcome({ok: true, protocol_version: '2025', server_name: 's', tools: [{name: 'x'}, 3], error: null}), {known: true, ok: true, protocol: '2025', server: 's', tools: [{name: 'x'}], error: ''}); assert.equal(connectOutcome({ok: false, error: 'boom'}).error, 'boom'); assert.equal(connectOutcome({id: 1}).known, false); assert.equal(connectOutcome(null).known, false);
});
test('manual add forms mirror the controller checks and never carry a secret', () => {
  const sk = {...blankSkill(), name: 'n', source: 'path:/x', instructions: 'do'}; assert.equal(manualProblem('skill', sk), ''); assert.match(manualProblem('skill', {...sk, instructions: ' '}), /instructions/); assert.deepEqual(manualPayload('skill', sk).config, {instructions: 'do'});
  const mc = {...blankMcp(), name: 'm', source: 'npm:m', command: 'm-mcp', args: '--a\n--b'}; assert.equal(manualProblem('mcp', mc), ''); assert.match(manualProblem('mcp', {...mc, command: 'a b'}), /one program/); assert.match(manualProblem('mcp', {...mc, transport: 'url', url: 'https://u:p@h'}), /user name/); assert.deepEqual(manualPayload('mcp', mc).config, {command: 'm-mcp', args: ['--a', '--b']});
  assert.match(manualProblem('mcp', {...mc, args: 'sk-abc'}, x => /sk-/.test(x)), /secret/);
});
test('registry queries go out raw and only when safe; multi-word search narrows in the browser', () => {
  assert.ok(rawSafe('owner/repo/skill') && rawSafe('academy.ase/periodic-system') && !rawSafe('a b') && !rawSafe('a&b') && !rawSafe('é')); assert.equal(keyQuery('o/r/s'), '?key=o/r/s'); assert.equal(keyQuery('a b'), null);
  assert.deepEqual(searchPlan('review ui accessibility'), {server: 'accessibility', rest: ['review', 'ui'], dropped: []}); assert.deepEqual(searchPlan('café x'), {server: 'x', rest: ['café'], dropped: ['café']}); assert.deepEqual(searchPlan(''), {server: '', rest: [], dropped: []});
  assert.equal(searchQuery({q: 'ui', source: 'skills.sh', kind: 'skill', limit: 20, offset: 40}), '?q=ui&source=skills.sh&kind=skill&limit=20&offset=40'); assert.equal(searchQuery({}), '?limit=30');
  assert.deepEqual(narrow([{name: 'UI review', key: 'a', description: ''}, {name: 'Docs', key: 'b', description: 'review'}], ['ui']).map(e => e.key), ['a']);
});
test('index status is honest: no row or zero entries is not indexed yet; sync bodies page with offset or cursor', () => {
  const st = [{source: 'skills.sh', kind: 'skill', entries: 10, last_fetched: 'T'}, {source: 'mcpmarket', kind: 'mcp', entries: 0, last_fetched: null}]; assert.deepEqual(indexStatus(st, 'skills.sh', 'skill'), {state: 'ready', entries: 10, last: 'T'}); assert.equal(indexStatus(st, 'mcpmarket', 'mcp').state, 'empty'); assert.equal(indexStatus(null, 'skills.sh').state, 'empty');
  assert.deepEqual(syncBody('skills.sh'), {source: 'skills.sh', files: 1, offset: 0}); assert.deepEqual(syncBody('skills.sh', {next: '2'}), {source: 'skills.sh', files: 1, offset: 2}); assert.deepEqual(syncBody('mcp-registry', {next: 'abc', search: 'git hub'}), {source: 'mcp-registry', limit: 50, cursor: 'abc'}); assert.deepEqual(syncBody('mcp-registry', {search: 'github'}), {source: 'mcp-registry', limit: 50, search: 'github'});
  const o = syncOutcome({source: 's', fetched: 5, stored: 4, next: '3', error: null}); assert.match(syncText(o), /Fetched 5, stored 4\. More is available/); assert.match(syncText(syncOutcome({fetched: 1, stored: 1, next: null})), /complete/); assert.match(syncText(syncOutcome({error: 'offline'})), /Sync stopped: offline/); assert.equal(syncOutcome('x').known, false);
});
test('an MCP registry entry shows description, packages and remotes; one with neither cannot be imported; MCP Market needs its detail', () => {
  const e = {source: 'mcp-registry', key: 'k', name: 'N', description: 'D', url: 'U', data: {packages: [{registryType: 'npm', identifier: 'x', version: '1', environmentVariables: [{name: 'TOKEN'}]}], remotes: []}}; const v = mcpEntryView(e); assert.ok(v.importable); assert.deepEqual(v.packages[0].env, ['TOKEN']); assert.equal(mcpEntryView({source: 'mcp-registry', key: 'k', data: {packages: [{registryType: 'oci', identifier: 'i'}]}}).importable, false);
  assert.ok(mcpEntryView({source: 'mcp-registry', data: {remotes: [{type: 'streamable-http', url: 'https://h'}]}}).importable); assert.ok(mcpEntryView({source: 'mcpmarket', key: 'm', data: {}}).needsDetail); assert.equal(MCP_SOURCES.length, 2); assert.match(MCP_SOURCES[1].note, /no public API/);
  assert.equal(previewState({content: 'x', sha256: 's', truncated: true, install_command: 'npx skills add a/b'}).ok, true); assert.equal(previewState(null).ok, false);
});
test('plugins: capabilities are explained one by one; the handle is derived from the name; checks and payload', () => {
  assert.deepEqual(CAPABILITIES.map(c => c.id), ['hooks:observe', 'hooks:control', 'storage', 'tools', 'commands', 'http:fetch', 'ui:panels']); assert.ok(CAPABILITIES.every(c => c.plain.length > 40 && c.risk)); assert.match(CAPABILITIES[1].plain, /block or change/);
  assert.equal(slug('Release Watch!'), 'release-watch'); assert.equal(slug('  --x--'), 'x'); assert.equal(slug('é'), 'e');
  const f = {...blankPlugin(), name: 'Release watch'}; assert.equal(pluginProblem(f), ''); assert.match(pluginProblem({...f, name: ' '}), /name/); assert.match(pluginProblem({...f, name: '!!!'}), /letter/); assert.match(pluginProblem({...f, source: 'x = 1'}), /setup/); assert.match(pluginProblem({...f, scope: 'project'}), /project/); assert.match(pluginProblem({...f, config: '{'}), /JSON/); assert.match(pluginProblem({...f, config: '[1]'}), /object/);
  assert.deepEqual(pluginPayload({...f, caps: ['storage'], scope: 'project', project: 'p1', config: '{"a":1}'}), {manifest: {id: 'release-watch', name: 'Release watch', version: '1.0.0', description: '', capabilities: ['storage'], scope: {type: 'project', id: 'p1'}}, source: f.source, config: {a: 1}});
  assert.equal(pluginStatus({status: 'proposed'}).tone, 'unknown'); assert.equal(pluginStatus({status: 'enabled', enabled: true, trusted: true}).tone, 'ok'); assert.equal(pluginStatus({status: 'disabled'}).label, 'disabled'); assert.equal(pluginStatus({status: 'enabled', error: 'x'}).tone, 'bad');
  assert.deepEqual(grantedCaps({enabled: true, trusted: true, manifest: {capabilities: ['storage']}}), ['storage']); assert.deepEqual(grantedCaps({enabled: false, trusted: false, manifest: {capabilities: ['storage']}}), []); assert.match(grantProblem([], true), /at least one/); assert.match(grantProblem(['storage'], false), /trust/); assert.equal(grantProblem(['storage'], true), '');
  assert.deepEqual(receiptSummary([{ok: true}, {ok: false}]), {n: 2, ok: 1, failed: 1}); assert.equal(emitOutcome({handled: 2, errors: ['e'], logs: ['l'], blocked: 'no', registrations: []}).blocked, 'no'); assert.equal(emitOutcome(null).known, false); assert.ok(eventOptions().some(o => o.value === 'permission_evaluate' && /control/.test(o.sub)));
});
test('dreams: a preview has nothing to restore; an applied run lists what is restored and retracted', () => {
  assert.equal(dreamBadge({applied: true}).label, 'applied'); assert.equal(dreamBadge({applied: false}).label, 'preview');
  const run = {applied: true, preimages: [{id: 'm1', title: 'Old', status: 'active'}], created: ['m2']}; const p = restorePlan(run, id => 'T-' + id); assert.deepEqual(p.restore, [{id: 'm1', title: 'Old', status: 'active'}]); assert.deepEqual(p.retract, [{id: 'm2', title: 'T-m2'}]); assert.ok(p.can);
  assert.equal(restorePlan({applied: false, preimages: [{id: 'x'}], created: []}).can, false); assert.ok(restorePlan({applied: false}).preview); assert.deepEqual(restoreResult({restored: 2, retracted: 1}), {known: true, restored: 2, retracted: 1}); assert.equal(restoreResult({}).known, false);
});
test('dream proposals read as link, consolidate or supersede', () => {
  assert.equal(proposalView({action: {action: 'link', from: 'a', to: 'b', kind: 'depends_on'}, score: 0.5, reason: 'r', sources: ['a']}, x => x.toUpperCase()).text, 'link A to B as depends on'); assert.equal(proposalView({action: {action: 'consolidate', sources: ['a', 'b'], title: 'T', body: 'x'}}).kind, 'consolidate'); assert.match(proposalView({action: {action: 'supersede', old: ['a'], by: 'b'}}).text, /supersede 1 entry by b/); assert.equal(proposalView(null).text, 'proposal');
});
test('SKILL.md front matter is split from the body', () => {
  assert.deepEqual(splitFrontMatter('---\nname: a\ndescription: b\n---\n\n# Body'), {front: 'name: a\ndescription: b', body: '\n# Body'}); assert.deepEqual(splitFrontMatter('# Plain'), {front: '', body: '# Plain'}); assert.equal(splitFrontMatter('---\nunclosed').front, '');
});
test('readiness: steps, optional ones, the next step and where each step leads; permissions saved state', () => {
  const v = readinessView({ready: true, steps: [{id: 'provider', title: 'Add a model provider', done: false, detail: 'd', view: 'settings:providers'}, {id: 'skills', title: 'Add a skill (optional)', done: false, view: 'skills'}]}); assert.equal(v.open, 1); assert.equal(v.next.id, 'provider'); assert.ok(v.steps[1].optional); assert.equal(readinessView(null).known, false); assert.equal(readinessView({steps: [{id: 'a', title: 'x', done: true}]}).open, 0);
  assert.deepEqual(readinessTarget('settings:providers'), {view: 'settings', cc: 'providers', label: 'Control Center, Providers'}); assert.equal(readinessTarget('projects').view, 'projects'); assert.equal(readinessTarget('nope'), null); assert.equal(readinessTarget('skills').view, 'skills');
  assert.equal(savedState({saved: true}), 'saved'); assert.equal(savedState({saved: false}), 'unsaved'); assert.equal(savedState({}), 'unknown'); assert.match(SKILL_WHAT, /never run as code/);
});

test('skill source: hidden and direction-changing characters become marks; normal text, tabs and line ends stay', async () => {
  const {sourceParts} = await import('../src/lib/catalog.js');
  assert.deepEqual(sourceParts('a\tb\r\nc'), [{text: 'a\tb\nc'}]);
  assert.deepEqual(sourceParts('x\u202Ey\u200B\u2066z'), [{text: 'x'}, {marks: 'U+202E', count: 1}, {text: 'y'}, {marks: 'U+200B U+2066', count: 2}, {text: 'z'}]);
  for (const c of ['\u0000', '\r', '\u001b', '\u00ad', '\u034f', '\u061c', '\u115f', '\u200d', '\u2028', '\u2060', '\u2800', '\u3164', '\ufe0f', '\ufeff', '\ud800', '\u{e0041}', '\u{e0100}'])
    assert.equal(sourceParts(`a${c}b`)[1]?.count, 1, c.codePointAt(0).toString(16));
  assert.deepEqual(sourceParts('\u00e9 \u4e2d \u05d0 \u{1f511}'), [{text: '\u00e9 \u4e2d \u05d0 \u{1f511}'}]); assert.deepEqual(sourceParts(null), []);
});
