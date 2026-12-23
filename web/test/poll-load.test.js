// The board poll and the view polls give a busy controller time: no second poll while the first one reads, a wait that follows the last
// duration, a longer wait after a failure, and the Retry-After of a 503. An action of the operator reads at once.
import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';

const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    return next(url, context);
  }
});
globalThis.$state = value => value;
globalThis.location = new URL('https://fixture.invalid/');
globalThis.history = {replaceState() {}, pushState() {}};
const store = await import('../src/lib/store.svelte.js');
const {api, post, readLoad} = await import('../src/lib/api.js');
hooks.deregister();
const {ui, openProject, closeProject, refreshBoard, submit} = store;

const settle = async () => { for (let i = 0; i < 12; i++) await new Promise(r => setImmediate(r)); };
const busy = seconds => Response.json({error: 'The controller is busy.'}, {status: 503, headers: {'Retry-After': String(seconds)}});
// `answer(path)` can replace one answer; it can also be a promise that the test settles.
function controller(answer = () => undefined) {
  const seen = [];
  globalThis.fetch = async path => {
    seen.push(path);
    const own = answer(path); if (own) return own;
    if (path.includes('/board?')) return Response.json({cards: []});
    if (path.includes('/board/meta')) return Response.json({project_id: 'P', cards: {}});
    return Response.json(/\/(settings|context|cards|health|usage)(\?|$)/.test(path) ? {} : []);
  };
  seen.boards = () => seen.filter(p => p.startsWith('/api/board?')).length;
  return seen;
}
async function polling(t, answer) {
  controller(); openProject('P'); await settle();
  const doc = new EventTarget(); doc.hidden = false; globalThis.document = doc;
  t.mock.timers.enable({apis: ['Date', 'setTimeout', 'setInterval'], now: Date.now() + 3600000});
  t.after(() => { store.stopPolling(); delete globalThis.document; closeProject(); });
  const seen = controller(answer);
  if (readLoad) readLoad.retryAt = 0; // an earlier test ran on a later mocked clock
  store.startPolling(); await settle();
  assert.equal(seen.boards(), 1);
  // The poll starts after exactly `ms`, not before.
  seen.next = async (ms, label) => {
    const before = seen.boards();
    t.mock.timers.tick(ms - 1); await settle(); assert.equal(seen.boards(), before, `${label}: too early`);
    t.mock.timers.tick(1); await settle(); assert.equal(seen.boards(), before + 1, `${label}: not after ${ms} ms`);
  };
  return seen;
}

test('the board poll waits for its secondary reads, then three times its duration', async t => {
  const held = Promise.withResolvers(); let slow = true;
  const seen = await polling(t, path => (slow && path.endsWith('/stalled') ? held.promise : undefined));
  t.mock.timers.tick(8000); await settle();
  assert.equal(seen.boards(), 1, 'a new poll started while the last one still reads');
  slow = false; held.resolve(Response.json([])); await settle();
  await seen.next(24000, 'after a slow poll'); await seen.next(5000, 'after a fast poll');
});

test('the wait doubles after a failure up to 60 seconds and goes back after a success', async t => {
  let down = true;
  const seen = await polling(t, () => (down ? Promise.reject(new TypeError('Failed to fetch')) : undefined));
  for (const ms of [10000, 20000, 40000, 60000]) await seen.next(ms, `failure, ${ms}`);
  down = false; await seen.next(60000, 'the last failed wait'); await seen.next(5000, 'after a success');
});

test('the poll waits for the Retry-After of a 503, and an action reads at once', async t => {
  let full = true;
  const seen = await polling(t, path => (full && path === '/api/usage' ? busy(30) : undefined));
  t.mock.timers.tick(10000); await settle(); assert.equal(seen.boards(), 1);
  await refreshBoard(); assert.equal(seen.boards(), 2, 'the action waited');
  full = false; await seen.next(20000, 'Retry-After');
});

test('a 503 of one feature without Retry-After does not slow the board poll', async t => {
  const seen = await polling(t, path => (path === '/api/usage' ? Response.json({error: 'store busy'}, {status: 503}) : undefined));
  await seen.next(5000, 'after the error of one read');
});

test('a write that gets a 503 is sent one time and does not stop the polls', async () => {
  const seen = controller(() => busy(90000)), before = {...readLoad};
  await assert.rejects(post('/cards/c1/release'), e => e.status === 503);
  assert.equal(seen.length, 1); assert.deepEqual({...readLoad}, before);
  await assert.rejects(api('/runs'), e => e.status === 503); assert.equal(seen.length, 2, 'a read was sent again');
  assert.ok(readLoad.retryAt > Date.now() + 3500000 && readLoad.retryAt <= Date.now() + 3600000); readLoad.retryAt = 0;
});

test('a tick skips a read that still runs or that must wait; a direct call always reads', async () => {
  const {polledRead} = await import('../src/lib/poll.js');
  let calls = 0, held = Promise.withResolvers();
  const load = polledRead(async (...args) => { calls++; await held.promise; return args; });
  const first = load('a', 'b'); load.tick(); assert.equal(calls, 1, 'the tick joined a running read');
  load(); assert.equal(calls, 2); load.tick(); assert.equal(calls, 2);
  held.resolve(); assert.deepEqual(await first, ['a', 'b']); await settle();
  load.tick(); assert.equal(calls, 3); await settle();
  readLoad.retryAt = Date.now() + 5000; load.tick(); assert.equal(calls, 3); readLoad.retryAt = 0;
  held = Promise.withResolvers(); const failed = load(); held.reject(new Error('x')); await assert.rejects(failed);
  held = Promise.withResolvers(); load.tick(); assert.equal(calls, 5, 'a failed read stopped the ticks'); held.resolve();
});

test('the timers of the views use tick', () => {
  for (const [name, reads] of Object.entries({SessionsView: ['loadList', 'loadInj', 'loadTranscript', 'loadRuns'], ConversationsView: ['load', 'loadThread'], ProjectsView: ['load'], Goals: ['load'], PlansView: ['load'], KnowledgeView: ['load']})) {
    const text = readFileSync(new URL(`../src/components/${name}.svelte`, import.meta.url), 'utf8');
    const timers = [...text.matchAll(/setInterval\(([\s\S]*?), (?:\d+|POLL_MS)\);/g)].map(m => m[1]).join('\n');
    for (const read of reads) { assert.match(timers, new RegExp(`\\b${read}\\.tick\\(`), `${name}: ${read}`); assert.doesNotMatch(timers, new RegExp(`\\b${read}\\(`), `${name}: ${read}`); }
  }
});

test('card spending keeps the last data on a 503 and clears on another failure', async () => {
  let status = 200;
  controller(path => (path.endsWith('/spending/cards') ? (status === 200 ? Response.json({c1: {total: 4}}) : Response.json({error: 'no'}, {status})) : undefined));
  openProject('P'); await settle(); assert.deepEqual(ui.cardSpending, {c1: {total: 4}});
  status = 503; await refreshBoard(); await settle(); assert.deepEqual(ui.cardSpending, {c1: {total: 4}});
  status = 500; await refreshBoard(); await settle(); assert.equal(ui.cardSpending, null);
  closeProject();
});

test('an action with a key clears the error of an earlier action at its start', async () => {
  await submit(async () => { throw new Error('old error'); }); assert.equal(ui.failure, 'old error');
  const held = Promise.withResolvers(), done = submit(() => held.promise, 'Released.', '', {key: 'card:c1', label: 'Releasing card'});
  assert.equal(ui.failure, ''); held.resolve(); await done;
  assert.equal(ui.failure, ''); assert.equal(ui.notice, 'Released.');
});
