import {test} from 'node:test';
import assert from 'node:assert/strict';
import {plainError, envNameProblem, credentialPathProblem, endpointProblem, providerPayload, authInfo, authRef, providerTestVerdict, testOutcome, isLiveTest, modelList, scopeKey, scopeLabel, splitExtensions, statusInfo, trustInfo, installProblem, extensionPayload, extensionFormProblem, listQuery, looksLikeSecret} from '../src/lib/management.js';

test('credential references refuse secret values and accept names and paths', () => {
  assert.equal(envNameProblem('MY_PROVIDER_KEY'), '');
  for (const bad of ['', 'sk-abcdefghijklmnop1234', 'KEY=abc', 'ghp_abcdefghijklmnop1234', '9LIVES', 'has space', 'AbCdEfGhIjKlMnOpQrStUvWxYz0123456789']) assert.notEqual(envNameProblem(bad), '', bad);
  assert.equal(credentialPathProblem('/etc/entropy/provider.key'), '');
  for (const bad of ['', 'relative/key', '/etc/../key', 'sk-abcdefghijklmnop1234', '/a\u0000b']) assert.notEqual(credentialPathProblem(bad), '', JSON.stringify(bad));
  assert.equal(looksLikeSecret('MY_PROVIDER_KEY'), false);
});

test('endpoint: http(s) only, no userinfo, no key in the query; hosted needs one, local may omit it', () => {
  assert.equal(endpointProblem('https://api.example/v1', 'hosted'), ''); assert.equal(endpointProblem('', 'local'), ''); assert.notEqual(endpointProblem('', 'hosted'), '');
  for (const bad of ['ftp://x.example', 'not a url', 'https://user:pw@x.example', 'https://x.example/v1?api_key=abc', 'https://x.example/?token=1']) assert.notEqual(endpointProblem(bad, 'hosted'), '', bad);
});

test('payload carries references only; there is no key for a credential value', () => {
  const p = providerPayload({name: ' A ', kind: 'hosted', model: ' m ', endpoint: ' https://x.example ', auth: 'env', envVar: ' VAR ', filePath: 'ignored', apiKey: 'ignored'});
  assert.deepEqual(p, {name: 'A', kind: 'hosted', model: 'm', endpoint: 'https://x.example', auth: {type: 'env', var: 'VAR'}});
  assert.deepEqual(providerPayload({name: 'a', kind: 'local', model: 'm', endpoint: '', auth: 'none', envVar: '', filePath: ''}).auth, {type: 'none'});
  assert.deepEqual(providerPayload({name: 'a', kind: 'local', model: 'm', endpoint: '', auth: 'file', envVar: '', filePath: '/k'}).auth, {type: 'file', path: '/k'});
  assert.equal(authRef({type: 'file', path: '/k'}), 'file /k'); assert.equal(authRef({type: 'none'}), 'none');
  assert.deepEqual(providerPayload({name: 'a', kind: 'hosted', model: 'm', endpoint: '', auth: 'inline', envVar: '', filePath: '', apiKey: 'sk-live-0123456789abcdef'}).auth, {type: 'inline', value: 'sk-live-0123456789abcdef'});
  assert.doesNotMatch(authRef({type: 'inline', secret: {algorithm: 'AES-256-GCM', nonce: 'aa', ciphertext: 'bb'}}), /aa|bb|AES/); assert.match(authRef({type: 'inline', secret: {}}), /never shown/);
});

test('auth state and test verdict never read as success without evidence', () => {
  assert.equal(authInfo({status: 'present'}).tone, 'ok'); assert.equal(authInfo({status: 'missing', source: 'env:X'}).tone, 'bad'); assert.equal(authInfo(null).label, 'not checked'); assert.equal(authInfo({status: 'weird'}).tone, 'unknown');
  assert.equal(providerTestVerdict({ok: true, auth: {status: 'missing', source: 'env:X'}}, true).tone, 'bad');
  assert.equal(providerTestVerdict({ok: false, auth: {status: 'present'}}, false).tone, 'warn'); assert.match(providerTestVerdict({ok: false, auth: {status: 'present'}}, false).text, /disabled/);
  assert.equal(providerTestVerdict({ok: false, auth: {status: 'missing', source: 'env:X'}}, true).tone, 'bad', 'new controller: ok false for a missing credential');
  assert.equal(providerTestVerdict({ok: false, auth: {status: 'present'}}).tone, 'warn');
  const ok = providerTestVerdict({ok: true, auth: {status: 'present'}}); assert.equal(ok.tone, 'ok'); assert.match(ok.text, /no request was sent to the model/);
  assert.equal(providerTestVerdict(null).tone, 'unknown');
});

test('extension scope, grouping, status and trust', () => {
  assert.equal(scopeKey('user'), 'user'); assert.equal(scopeKey({project: 'prj-1'}), 'project:prj-1'); assert.equal(scopeLabel({project: 'prj-12345678-x'}, () => 'Alpha'), 'project Alpha'); assert.equal(scopeLabel({project: 'prj-12345678-x'}), 'project 12345678');
  const rows = [{id: 'a', status: 'available', trusted: false, installed_at: null}, {id: 'b', status: 'enabled', trusted: true, installed_at: '2026-01-01T00:00:00Z'}, {id: 'c', status: 'installed', trusted: false, installed_at: '2026-01-01T00:00:00Z'}];
  const g = splitExtensions(rows); assert.deepEqual(g.installed.map(r => r.id), ['b']); assert.deepEqual(g.catalog.map(r => r.id), ['a', 'c']); assert.deepEqual(splitExtensions(null), {installed: [], catalog: []});
  assert.equal(statusInfo(rows[0]).label, 'available, not installed'); assert.equal(statusInfo({}).tone, 'unknown'); assert.equal(trustInfo(rows[1]).label, 'trusted'); assert.equal(trustInfo(rows[0]).label, 'not trusted');
});

test('install needs the trust box and a nonblank note', () => {
  assert.notEqual(installProblem(false, 'why'), ''); assert.notEqual(installProblem(true, '   '), ''); assert.equal(installProblem(true, 'reviewed the source'), '');
});

test('extension form and payload mirror the controller checks', () => {
  const base = {kind: 'mcp', name: 'fs', source: 'npm:x', scope: 'user', instructions: '', transport: 'command', command: 'fs-server', url: '', args: ''};
  assert.equal(extensionFormProblem(base), '');
  for (const cmd of ['two words', 'a|b', 'a;b', '$(x)', 'a\tb', '']) assert.notEqual(extensionFormProblem({...base, command: cmd}), '', JSON.stringify(cmd));
  assert.notEqual(extensionFormProblem({...base, transport: 'url', url: 'https://u:p@x.example'}), ''); assert.equal(extensionFormProblem({...base, transport: 'url', url: 'https://x.example/mcp'}), '');
  assert.notEqual(extensionFormProblem({...base, args: 'sk-abcdefghijklmnop1234'}), '');
  assert.notEqual(extensionFormProblem({...base, kind: 'skill', instructions: '  '}), ''); assert.equal(extensionFormProblem({...base, kind: 'skill', instructions: 'Do x'}), '');
  assert.deepEqual(extensionPayload({...base, args: '--stdio\n\n-v'}, 'user'), {kind: 'mcp', name: 'fs', source: 'npm:x', scope: 'user', config: {command: 'fs-server', args: ['--stdio', '-v']}});
  assert.deepEqual(extensionPayload({...base, kind: 'skill', instructions: 'Do x'}, 'project:p1').config, {instructions: 'Do x'});
  assert.deepEqual(extensionPayload({...base, transport: 'url', url: ' https://x.example '}, 'user').config, {url: 'https://x.example'});
});

test('list query uses the controller parameters and does not encode the colon in scope', () => {
  assert.equal(listQuery('mcp', 'all', 'p'), '/extensions?kind=mcp'); assert.equal(listQuery('skill', 'user', 'p'), '/extensions?kind=skill&scope=user'); assert.equal(listQuery('skill', 'project', 'prj-1'), '/extensions?kind=skill&scope=project:prj-1'); assert.equal(listQuery('skill', 'project', ''), '/extensions?kind=skill');
});

import {redactText} from '../src/lib/format.js';
test('prefixed variable assignments are redacted; plain counters are not', () => {
  assert.equal(redactText('API_TOKEN=hunter2hunter2 and MY_DB_PASSWORD: abc'), 'API_TOKEN=[redacted] and MY_DB_PASSWORD: [redacted]');
  assert.equal(redactText('input_tokens=1200 REGION=eu'), 'input_tokens=1200 REGION=eu');
  assert.equal(envNameProblem('ENTROPY_UI_TEST_MISSING_MOHW3K9Q'), '');
});

import {keyProblem, keepAuth, presetOptions, presetDefaults, presetFlow, presetIsOAuth} from '../src/lib/management.js';
test('inline key: any non-blank key without control characters or edge spaces is accepted; it is never echoed into a payload for PUT', () => {
  assert.equal(keyProblem('sk-live-0123456789abcdef'), ''); for (const bad of ['', '   ', ' key', 'key ', 'a\nb']) assert.notEqual(keyProblem(bad), '', JSON.stringify(bad));
  assert.deepEqual(keepAuth({type: 'inline', secret: {algorithm: 'AES-256-GCM', nonce: 'n', ciphertext: 'c'}, value: 'leak'}), {type: 'inline', secret: {algorithm: 'AES-256-GCM', nonce: 'n', ciphertext: 'c'}});
  assert.deepEqual(keepAuth({type: 'env', var: 'X', value: 'leak'}), {type: 'env', var: 'X'}); assert.deepEqual(keepAuth(undefined), {type: 'none'});
});
test('presets: options show kind, base URL, verified flag and sign-in; defaults never overwrite a typed name', () => {
  const list = [{id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true}, {id: 'local', name: 'Local server', kind: 'openai', base_url: '', auth: 'local', verified: true},
    {id: 'cli', name: 'CLI', kind: 'gemini', base_url: 'https://x', auth: {oauth_pkce: {authorize: 'a', token: 't', scope: 's'}}, verified: false}, {id: 'azure', name: 'Azure', kind: 'openai', base_url: 'https://<resource>.openai.azure.com/openai/v1', auth: {api_key: {header: 'api-key'}}, verified: true}];
  const o = presetOptions(list); assert.match(o[0].sub, /openai \| https:\/\/api\.openai\.com \| verified \| API key \(bearer header\)/); assert.match(o[1].sub, /custom URL/); assert.match(o[2].sub, /unverified \| OAuth PKCE/);
  assert.deepEqual(presetDefaults(list[0], {name: ''}), {name: 'OpenAI', kind: 'hosted', endpoint: 'https://api.openai.com', auth: 'inline'}); assert.equal(presetDefaults(list[0], {name: 'Mine'}).name, 'Mine');
  assert.deepEqual(presetDefaults(list[1], {name: '', endpoint: ''}), {name: 'Local server', kind: 'local', endpoint: '', auth: 'none'}); assert.equal(presetDefaults(list[2], {}).auth, 'none'); assert.deepEqual(presetDefaults(null), {});
  assert.equal(presetIsOAuth(list[2].auth), true); assert.equal(presetIsOAuth(list[0].auth), false); assert.equal(presetFlow('service_account'), 'service account');
});

test('a live provider test shows the HTTP status, ok or failure, the controller error and the models; an old answer stays a configuration check', () => {
  const ok = testOutcome({id: 'p', ok: true, status: 200, auth: {status: 'present'}, models: ['a', 'b'], error: null}, true); assert.equal(ok.live, true); assert.equal(ok.tone, 'ok'); assert.equal(ok.status, 200); assert.deepEqual(ok.models, ['a', 'b']); assert.equal(ok.text, 'The endpoint answered and the request worked.'); assert.doesNotMatch(ok.text, /HTTP|\d{3}/);
  const bad = testOutcome({ok: false, status: 401, auth: {status: 'present'}, models: [], error: 'unauthorized'}, true); assert.equal(bad.tone, 'bad'); assert.equal(bad.text, 'The endpoint answered, but the request failed.'); assert.equal(bad.status, 401); assert.equal(bad.error, 'unauthorized');
  const none = testOutcome({ok: false, status: 0, auth: {status: 'not_required'}, models: [], error: 'no credential available from X'}, true); assert.equal(none.tone, 'bad'); assert.match(none.text, /No request was sent/); assert.equal(testOutcome({ok: false, status: 0, auth: {status: 'present'}, models: []}, false).tone, 'warn');
  const old = testOutcome({ok: true, auth: {status: 'present'}}, true); assert.equal(old.live, false); assert.match(old.text, /configuration check/); assert.equal(isLiveTest({status: '200'}), false); assert.deepEqual(modelList({models: ['x', 3, null]}), ['x']); assert.deepEqual(modelList(null), []);
});

test('plainError: an API error becomes a plain sentence; the path and the HTTP status go to the detail (M7.40)', () => {
  assert.deepEqual(plainError(new Error('/providers/p1/auth: credential store is busy (503)')), {text: 'credential store is busy', detail: '/providers/p1/auth answered HTTP 503', status: 503});
  assert.deepEqual(plainError('/concurrency: not found (404)'), {text: 'not found', detail: '/concurrency answered HTTP 404', status: 404});
  assert.deepEqual(plainError('/x: a (b) c: d (400)'), {text: 'a (b) c: d', detail: '/x answered HTTP 400', status: 400});
  assert.deepEqual(plainError(new TypeError('Failed to fetch')), {text: 'Failed to fetch', detail: '', status: 0});
  assert.deepEqual(plainError(''), {text: '', detail: '', status: 0});
});

test('presetEntry: sign-in method, official and unofficial badges, and what choosing it opens (M7.40)', async () => {
  const {presetEntry, filterPresets} = await import('../src/lib/management.js');
  const key = presetEntry({id: 'openai', name: 'OpenAI', kind: 'openai', base_url: 'https://api.openai.com', auth: {api_key: {header: 'bearer'}}, verified: true});
  assert.deepEqual([key.method, key.setup, key.badges.map(b => b.text)], ['API key', 'key', ['official']]);
  const claude = presetEntry({id: 'claude', name: 'Claude subscription', kind: 'anthropic', auth: {oauth_pkce: {}}, sign_in: {unofficial: true}, verified: true});
  assert.deepEqual([claude.method, claude.setup, claude.badges.map(b => b.text)], ['Sign in', 'signin', ['unofficial']]);
  const old = presetEntry({id: 'codex', name: 'Codex', kind: 'openai', auth: {oauth_device: {}}, verified: false});
  assert.deepEqual([old.setup, old.badges.map(b => b.text)], ['oauth', ['no sign-in here', 'unverified']], 'an OAuth preset without sign_in is not called official');
  const local = presetEntry({id: 'local', name: 'Local server', kind: 'openai', auth: 'local', verified: true});
  assert.deepEqual([local.method, local.badges], ['Local server', []]);
  const list = [{id: 'azure', name: 'Azure OpenAI', kind: 'openai', base_url: '', auth: {api_key: {header: 'api-key'}}}, {id: 'openai', name: 'OpenAI', kind: 'openai', base_url: '', auth: {api_key: {header: 'bearer'}}}, {name: 'no id'}];
  assert.deepEqual(filterPresets(list, 'open').map(e => e.id), ['openai', 'azure'], 'names that start with the text first');
  assert.deepEqual(filterPresets(list, '').map(e => e.id), ['azure', 'openai']); assert.deepEqual(filterPresets(null, 'x'), []);
});
