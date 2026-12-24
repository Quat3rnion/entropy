// The save of a record that other forms also write (lib/editConflict.js), and the words for a save that got no answer.
import test from 'node:test';
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';
import * as conflicts from '../src/lib/editConflict.js';
import {pushClient} from '../src/lib/push.js';

const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    return next(url, context);
  }
});
globalThis.$state = value => value;
globalThis.location = new URL('https://fixture.invalid/'); globalThis.history = {replaceState() {}};
const {ui, submit, createAndLocate} = await import('../src/lib/store.svelte.js');
hooks.deregister();

// A stored record with a version. write() refuses an old version, as the controller does.
function record(row) {
  const st = {row, writes: 0, reads: 0, lost: ''};
  st.save = (form, original, version, more = {}) => conflicts.saveOver({what: 'thing', form, original, version, ...more,
    read: async () => { st.reads++; if (st.unread) throw new Error('busy'); return st.row && {form: st.row.form, version: st.row.version}; },
    write: async () => {
      st.writes++;
      if (st.lost === 'before') throw Object.assign(new Error('no answer'), {unknown: true});
      if (version !== undefined && version !== st.row.version) throw Object.assign(new Error('stale'), {status: st.status ?? 409});
      st.row = {form, version: st.row.version + 1};
      if (st.lost) throw Object.assign(new Error('no answer'), {unknown: true});
      return 'written';
    }});
  return st;
}

for (const status of [400, 409]) test(`a refused old version (${status}) takes the newer record, keeps the typed fields and writes on the next press`, async () => {
  const st = record({form: {a: 'new', b: 2, c: 3}, version: 5}); st.status = status;
  const error = await st.save({a: 'mine', b: 1, c: 3}, {a: 'old', b: 1, c: 3}, 4).catch(e => e);
  assert.equal(st.writes, 1); assert.equal(error.conflict, true); assert.deepEqual(error.newer.form, {a: 'mine', b: 2, c: 3});
  assert.deepEqual(error.newer.changes.map(c => [c.field, c.value, c.kept]), [['a', 'new', true], ['b', 2, false]]);
  assert.deepEqual(await st.save(error.newer.form, error.newer.original, error.newer.version), {result: 'written'}); assert.deepEqual(st.row.form, {a: 'mine', b: 2, c: 3});
});
test('a refusal for another reason keeps its own error', async () => {
  const st = record({form: {a: 1}, version: 4});
  const refused = Object.assign(new Error('invalid'), {status: 400});
  await assert.rejects(conflicts.saveOver({what: 'thing', form: {a: 2}, original: {a: 1}, version: 4, read: async () => st.row, write: async () => { throw refused; }}), refused);
});
test('a record without a version is read before the write', async () => {
  const st = record({form: {a: 1, b: 1}, version: 1});
  assert.deepEqual(await st.save({a: 2, b: 1}, {a: 1, b: 1}), {result: 'written'});
  st.row = {form: {a: 2, b: 9}, version: 2}; const error = await st.save({a: 3, b: 1}, {a: 2, b: 1}).catch(e => e);
  assert.equal(st.writes, 1, 'the old copy was written'); assert.deepEqual(error.newer.form, {a: 3, b: 9});
  st.unread = true; await assert.rejects(st.save({a: 3, b: 1}, {a: 2, b: 1}), /could not be read, so nothing was sent/); assert.equal(st.writes, 1);
  st.unread = false; st.row = null; const gone = await st.save({a: 3, b: 1}, {a: 2, b: 1}).catch(e => e); assert.ok(gone.gone); assert.equal(st.writes, 1);
});
test('a save without an answer is complete when the record has its values, and unknown when nothing changed', async () => {
  for (const version of [1, undefined]) {
    const st = record({form: {a: 1}, version: 1}); st.lost = 'before'; const error = await st.save({a: 2}, {a: 1}, version).catch(e => e); assert.equal(error.unknown, true); assert.ok(!error.conflict);
    st.lost = 'after'; assert.ok((await st.save({a: 2}, {a: 1}, version)).stored); assert.equal(st.writes, 2);
  }
});
test('submit shows no second message for a conflict that the form explains', async () => {
  ui.failure = ''; assert.equal(await submit(async () => { throw conflicts.conflictError('It changed.'); }), false); assert.equal(ui.failure, '');
  await submit(async () => { throw new Error('refused'); }); assert.equal(ui.failure, 'refused');
});
test('an import without an answer after the project was created does not say that it failed', async () => {
  globalThis.fetch = async (url, o = {}) => {
    if (String(url).endsWith('/location')) throw new TypeError('network error');
    return Response.json(o.method === 'POST' ? {id: 'prj-1', name: 'One'} : [{id: 'prj-1', name: 'One', directory: null}]);
  };
  await createAndLocate('One', '/srv/one'); assert.doesNotMatch(ui.failure, /failed/); assert.match(ui.failure, /was created, but the result of the directory import is not known/);
});
test('a push setting without an answer is marked as unknown, a refusal is not', async () => {
  const pin = 'https://relay.invalid', row = {base: 'https://c.invalid/api', sender: '1', relay_origin: pin, controller_id: 'c', registration_id: 'reg', active: true, expires_at: 4102444800};
  for (const [answer, unknown] of [[() => { throw new TypeError('network error'); }, true], [() => new Response(null, {status: 504}), true], [() => new Response(null, {status: 403}), undefined]]) {
    const client = pushClient({base: row.base, pin, sender: '1', read: async () => row, readPending: async () => [], request: async () => answer()});
    assert.equal((await client.mute(['a']).catch(e => e)).unknown, unknown);
  }
});

test('a card without saved settings has the defaults of the controller', async () => {
  const {saveExecution, executionRows} = await import('../src/lib/git.js');
  const empty = {card_id: 'c', revision: 0, unlimited_run_budget: null}, full = {card_id: 'c', revision: 1, model: null, provider: null, skills: [], tool_allow: null, credential_scope: null, worktree: false, auto_run: false, plan_mode: null,
    auto_max_attempts: 3, base_branch: null, unlimited_run_budget: null};
  const unknown = async () => { throw Object.assign(new Error('no answer'), {unknown: true}); };
  assert.equal((await saveExecution({row: empty, changes: {unlimited_run_budget: true}, read: async () => ({...full, unlimited_run_budget: true}), write: unknown})).revision, 1);
  const error = await saveExecution({row: empty, changes: {unlimited_run_budget: true}, read: async () => ({...full, revision: 2, base_branch: 'main'}), write: unknown}).catch(e => e);
  assert.deepEqual(executionRows(error.newer.changes, ['unlimited_run_budget']).map(r => [r.label, r.value]), [['Base branch', 'main']]);
  assert.equal(conflicts.conflictRows([{field: 'skills', value: [], kept: false}])[0].value, 'none');
});
// What the controller stores for each form. sent is the form of the user, stored the record after the save.
test('a complete save is recognized in the form that the controller stores', async () => {
  const {canonical, settingsDraft} = await import('../src/lib/provider-settings.js'), {environmentForm, environmentNormal} = await import('../src/lib/environments.js'), {userForm} = await import('../src/lib/messagingGateway.js');
  const {providerNormal} = await import('../src/lib/management.js'), {profileNormal} = await import('../src/lib/profiles.js'), {factNormal, storedFactText} = await import('../src/lib/eventMemory.js');
  const profile = {name: 'a', agent: '', skill_ids: [], secret_refs: [], assignmentText: '', rules: []}, provider = {name: 'a', model: 'm', endpoint: 'http://x', auth: 'none', apiKey: '', envVar: '', filePath: ''};
  const cases = {
    provider_settings: [canonical, settingsDraft({headers: {Z: '1', A: '2'}, request_timeout_secs: '5'}), settingsDraft({headers: {A: '2', Z: '1'}, request_timeout_secs: 5}), settingsDraft({})],
    environment: [environmentNormal, {...environmentForm({name: ' e ', image: 'i', caches: ['pip', 'cargo'], variables: {Z: '1', A: '2'}}), base: 'i '}, environmentForm({name: 'e', image: 'i', caches: ['cargo', 'pip'], variables: {A: '2', Z: '1'}}), environmentForm({name: 'e', image: 'i'})],
    provider: [providerNormal, {...provider, name: ' b ', endpoint: ' http://y ', envVar: 'LEFT_OVER'}, {...provider, name: 'b', endpoint: 'http://y'}, provider],
    profile: [profileNormal, {...profile, name: 'b ', skill_ids: ['2', '1'], assignmentText: ' x \n\ny', rules: [{tool: 'read', permission: 'ask', literal: false}]}, {...profile, name: 'b', skill_ids: ['1', '2'], assignmentText: 'x\ny', rules: [{tool: 'read', permission: 'ask'}]}, profile],
    fact: [factNormal, {text: 'a', citations: ['10', '9']}, {text: 'a', citations: ['9', '10']}, {text: 'b', citations: ['9']}],
    messaging: [undefined, userForm({role: 'viewer', allowed: true, preferences: {cards: true}}), userForm({role: 'viewer', allowed: true, preferences: {cards: true, forge: false, spending: false, hosts: false, chat: false, requests: false}}), userForm({role: 'viewer', allowed: false, preferences: {}})],
  };
  for (const [name, [normal, form, stored, original]] of Object.entries(cases)) {
    let now = original;
    const write = async () => { now = stored; throw Object.assign(new Error('no answer'), {unknown: true}); };
    assert.ok((await conflicts.saveOver({what: name, form, original, normal, read: async () => ({form: now}), write})).stored, name);
    // The record that the form started from is unchanged, only in another form: the save goes on.
    now = stored; assert.deepEqual(await conflicts.saveOver({what: name, form: original, original: form, normal, read: async () => ({form: now}), write: async () => 1}), {result: 1}, name);
  }
  assert.equal(storedFactText('key [redacted] end', 'key abc end'), 'key abc end'); assert.equal(storedFactText('key [redacted] end', 'other'), 'key [redacted] end');
});
test('the part of a save that the record never shows does not prove the save', async () => {
  const {storedConfig, sendsSecret, settingsDraft} = await import('../src/lib/catalog.js'), fields = [{key: 'token', kind: 'secret'}, {key: 'label', kind: 'text', default: 'd'}];
  assert.deepEqual(storedConfig(fields, {token: '[configured]', label: 'a', old: 1}, {label: null}), {token: '[configured]', old: 1}); assert.equal(settingsDraft(fields, storedConfig(fields, {label: 'a'}, {label: null})).values.label, 'd');
  assert.deepEqual([sendsSecret(fields, {token: 'x'}), sendsSecret(fields, {token: '[configured]'}), sendsSecret(fields, {label: 'x'})], [true, false, false]);
  const form = {token: 'x', label: 'b'}, sent = {token: '', label: 'b'}; let now = {token: '', label: 'a'}, writes = 0;
  const save = lost => conflicts.saveOver({what: 'c', form, original: {token: '', label: 'a'}, sent, unsure: true, read: async () => ({form: now}), write: async () => { writes++; now = sent; if (lost) throw Object.assign(new Error('no answer'), {unknown: true}); return 1; }});
  const error = await save(true).catch(e => e); assert.equal(error.unknown, true); assert.ok(!error.conflict); assert.deepEqual(await save(false), {result: 1}); assert.equal(writes, 2);
});
test('a kept policy keeps its default, its rules and their order', async () => {
  const {adoptPolicy} = await import('../src/lib/orchestrator.js'), rules = [{pattern: 'bash', permission: 'deny'}, {pattern: 'b*', permission: 'allow'}], theirs = [{pattern: 'read', permission: 'allow'}];
  for (const [mine, other] of [['legacy', 'last_match'], ['last_match', 'legacy']]) {
    const saved = {default: 'deny', rules, order: mine}, raw = {default: 'allow', rules: theirs, order: other}, edited = {...saved, rules: [rules[1], rules[0]]};
    assert.deepEqual(adoptPolicy(edited, saved, raw).policy, edited); assert.deepEqual(adoptPolicy({...saved, default: 'ask'}, saved, raw).policy, {...saved, default: 'ask'});
    assert.deepEqual(adoptPolicy(saved, saved, raw).policy, raw);
  }
  // Without an order the rules decide it, as in the controller.
  assert.equal(adoptPolicy({default: 'deny', rules, order: 'legacy'}, {default: 'deny', rules}, {default: 'deny', rules: theirs, order: 'last_match'}).policy.order, 'last_match');
});

test('a key that was typed and then abandoned is not part of a provider save', async () => {
  const {providerNormal} = await import('../src/lib/management.js'), joined = [['auth', 'apiKey', 'envVar', 'filePath']];
  const original = {name: 'a', model: 'm', endpoint: 'http://x', auth: 'keep', apiKey: '', envVar: '', filePath: ''}, form = {...original, name: 'b', apiKey: 'abandoned'}; let now = original;
  const save = (f, write) => conflicts.saveOver({what: 'provider', form: f, original, joined, normal: providerNormal, read: async () => ({form: now}), write});
  assert.ok((await save(form, async () => { now = {...original, name: 'b'}; throw Object.assign(new Error('no answer'), {unknown: true}); })).stored);
  // Another user changed the credential: the form takes it and does not keep the abandoned key.
  now = {...original, auth: 'env', envVar: 'KEY'}; const error = await save(form, async () => assert.fail('wrote over the newer record')).catch(e => e);
  assert.deepEqual(error.newer.form, {...now, name: 'b'}); assert.deepEqual(error.newer.changes.map(c => [c.field, c.kept]), [['auth', false], ['envVar', false]]);
  // A selected key still counts.
  const replaced = await save({...form, auth: 'inline'}, async () => 1).catch(e => e); assert.equal(replaced.newer.form.apiKey, 'abandoned');
});
