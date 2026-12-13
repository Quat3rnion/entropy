import test from 'node:test';
import assert from 'node:assert/strict';
import {createDrafts} from '../src/lib/chatDraft.js';

test('an edit queued during a save compares against the acknowledged write', async () => {
  const writes = [];
  let finish;
  const draft = createDrafts(async (_, options) => {
    writes.push(JSON.parse(options.body));
    if (writes.length === 1) await new Promise(resolve => { finish = resolve; });
  }).forSession('op', 'project', 'session');
  draft.edit('first');
  const saving = draft.flush();
  draft.edit('first!');
  finish();
  await saving;
  assert.deepEqual(writes, [{text: 'first', expected: null}, {text: 'first!', expected: 'first'}]);
});

test('an older controller read cannot replace an edit; only draft text goes to the scoped route', async () => {
  const calls = [];
  let finishRead;
  const drafts = createDrafts(async (path, options = {}) => {
    calls.push([path, options]);
    if (!options.method) return new Promise(resolve => { finishRead = resolve; });
    return {text: JSON.parse(options.body).text};
  });
  const draft = drafts.forSession('account', 'project/a', 'session b');
  const read = draft.load();
  draft.edit('  work in progress\n');
  finishRead({text: 'older'});
  await read;
  await draft.flush();
  assert.equal(draft.text, '  work in progress\n');
  assert.deepEqual(calls.map(([path, o]) => [path, o.method ?? 'GET', o.body]), [
    ['/sessions/session%20b/draft?project=project%2Fa', 'GET', undefined],
    ['/sessions/session%20b/draft?project=project%2Fa', 'PUT', '{"text":"  work in progress\\n","expected":null}']
  ]);
});

test('a late accepted send clears only the submitted revision after its pending save', async () => {
  const calls = [];
  let saved;
  const drafts = createDrafts((path, opts) => {
    calls.push([opts.method, opts.body]);
    return opts.method === 'PUT' ? new Promise(resolve => { saved = resolve; }) : Promise.resolve({text: null});
  });
  const draft = drafts.forSession('operator', 'project', 'session');
  draft.edit('first');
  const accepted = draft.submitting();
  accepted(); // No wait for the draft route.
  assert.equal(draft.text, '');
  saved({text: 'first'});
  await draft.flush();
  assert.deepEqual(calls, [['PUT', '{"text":"first","expected":null}'], ['DELETE', '{"text":"first"}']]);
});

test('a refused save stays in this tab and cannot be restored by another account or session', async () => {
  const drafts = createDrafts(async () => { throw Error('offline'); });
  const draft = drafts.forSession('one', 'p', 's');
  draft.edit('unsent');
  await draft.flush();
  assert.equal(await drafts.forSession('one', 'p', 's').load(), 'unsent');
  assert.equal(await drafts.forSession('two', 'p', 's').load(), '');
  assert.equal(await drafts.forSession('one', 'p', 'other').load(), '');
});

test('a conflicting discard keeps the newer controller draft', async () => {
  let text = 'initial';
  const draft = createDrafts(async (path, opts) => {
    if (opts?.method === 'DELETE') {
      assert.deepEqual(JSON.parse(opts.body), {text: 'initial'});
      throw Object.assign(Error('changed'), {status: 409});
    }
    return {text};
  }).forSession('op', 'p', 's');
  await draft.load();
  text = 'changed in another tab';
  draft.discard();
  await draft.flush();
  assert.equal(draft.text, 'changed in another tab');
});

test('a discard during an older save does not bring the previous prompt back', async () => {
  let finish, stored;
  const draft = createDrafts(async (path, opts) => {
    if (!opts) return {text: stored ?? null};
    const {text} = JSON.parse(opts.body);
    if (opts.method === 'PUT') {
      if (text === 'first') await new Promise(resolve => { finish = resolve; });
      stored = text;
    } else if (text === stored) stored = null;
    else throw Object.assign(Error('conflict'), {status: 409});
    return {text: stored};
  }).forSession('operator', 'project', 'session');
  draft.edit('first'); void draft.flush(); draft.edit('second');
  draft.discard(); finish(); await draft.flush();
  assert.equal(stored, null);
  assert.equal(draft.text, '');
});

test('a save carries the last confirmed draft; a conflicting save is refused and the controller draft shows', async () => {
  const calls = [];
  let stored = 'theirs';
  const draft = createDrafts(async (path, opts) => {
    calls.push([opts?.method ?? 'GET', opts?.body]);
    if (!opts) return {text: stored};
    const body = JSON.parse(opts.body);
    if (opts.method === 'PUT') {
      if (stored !== null && body.expected !== stored) throw Object.assign(Error('changed'), {status: 409});
      stored = body.text;
      return {text: stored};
    }
    stored = null;
    return {text: null};
  }).forSession('op', 'p', 's');
  await draft.load();
  stored = 'newer in another tab';
  draft.edit('mine');
  await draft.flush();
  assert.equal(draft.text, 'newer in another tab');
  assert.deepEqual(calls, [
    ['GET', undefined],
    ['PUT', '{"text":"mine","expected":"theirs"}'],
    ['GET', undefined],
  ]);
});

test('a save that matches the confirmed draft is accepted and advances the version it carries', async () => {
  const calls = [];
  let stored = 'theirs';
  const draft = createDrafts(async (path, opts) => {
    calls.push([opts?.method ?? 'GET', opts?.body]);
    if (!opts) return {text: stored};
    const body = JSON.parse(opts.body);
    if (opts.method === 'PUT') {
      if (stored !== null && body.expected !== stored) throw Object.assign(Error('changed'), {status: 409});
      stored = body.text;
      return {text: stored};
    }
    stored = null;
    return {text: null};
  }).forSession('op', 'p', 's');
  await draft.load();
  draft.edit('mine');
  await draft.flush();
  draft.edit('mine, edited again');
  await draft.flush();
  assert.equal(stored, 'mine, edited again');
  assert.deepEqual(calls.map(c => c[1]), [undefined, '{"text":"mine","expected":"theirs"}', '{"text":"mine, edited again","expected":"mine"}']);
});

test('the first save of a session expects no draft; one that appeared meanwhile is refused and wins', async () => {
  const calls = [];
  let stored = null;
  const draft = createDrafts(async (path, opts) => {
    calls.push([opts?.method ?? 'GET', opts?.body]);
    if (!opts) return {text: stored};
    const body = JSON.parse(opts.body);
    if (opts.method === 'PUT') {
      if (stored !== null && (body.expected ?? null) !== stored) throw Object.assign(Error('changed'), {status: 409});
      stored = body.text;
      return {text: stored};
    }
    return {text: null};
  }).forSession('op', 'p', 's');
  await draft.load();
  stored = 'written in another tab';
  draft.edit('mine');
  await draft.flush();
  assert.equal(draft.text, 'written in another tab');
  assert.deepEqual(calls.map(c => c[0]), ['GET', 'PUT', 'GET']);
  assert.equal(JSON.parse(calls[1][1]).expected, null);
});

test('a discard during the unresolved initial read never deletes blindly', async () => {
  const calls = [];
  let resolveRead;
  const draft = createDrafts(async (path, opts) => {
    calls.push([opts?.method ?? 'GET', opts?.body]);
    if (!opts) return new Promise(resolve => { resolveRead = resolve; });
    return {text: null};
  }).forSession('op', 'p', 's');
  const read = draft.load();
  draft.discard();
  await draft.flush();
  assert.deepEqual(calls, [['GET', undefined]]);
  resolveRead({text: 'server draft'});
  await read;
  await draft.flush();
  assert.deepEqual(calls, [['GET', undefined], ['DELETE', '{"text":"server draft"}']]);
  assert.equal(draft.text, '');
});

test('a discard with no draft on the controller sends nothing at all', async () => {
  const calls = [];
  let resolveRead;
  const draft = createDrafts(async (path, opts) => {
    calls.push([opts?.method ?? 'GET', opts?.body]);
    if (!opts) return new Promise(resolve => { resolveRead = resolve; });
    return {text: null};
  }).forSession('op', 'p', 's');
  const read = draft.load();
  draft.discard();
  resolveRead({text: null});
  await read;
  await draft.flush();
  assert.deepEqual(calls, [['GET', undefined]]);
  assert.equal(draft.text, '');
});
