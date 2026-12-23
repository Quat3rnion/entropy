import test from 'node:test';
import assert from 'node:assert/strict';
import {api, post, errorDetail, httpMessage, keepDetail} from '../src/lib/api.js';
import {plainError} from '../src/lib/management.js';

// AI-10, BD-4, CD-4, CH-16: an API error shows the controller's reason, not the request path, the IDs in it, or the HTTP status.
async function withFetch(fn, impl) {
  const real = globalThis.fetch; globalThis.fetch = impl;
  try { await fn(); } finally { globalThis.fetch = real; }
}
const reply = (status, body) => async () => new Response(JSON.stringify(body), {status, headers: {'Content-Type': 'application/json'}});

test('a refused request carries the reason as the message and the path and status as detail', async () => {
  await withFetch(async () => {
    await assert.rejects(post('/cards/card-a023101c-003d/move', {to: 'done'}), e => {
      assert.equal(e.message, 'invalid transition Ready -> Done');
      assert.equal(e.status, 400); assert.equal(e.path, '/cards/card-a023101c-003d/move');
      assert.equal(e.technical, '/cards/card-a023101c-003d/move answered HTTP 400');
      assert.equal(errorDetail(e), e.technical);
      assert.equal(errorDetail(e.message), e.technical, 'a view that kept only the text finds the detail again');
      assert.equal(errorDetail(`Could not move: ${e.message}`), e.technical);
      assert.deepEqual(plainError(e.message), {text: 'invalid transition Ready -> Done', detail: e.technical, status: 400});
      return true;
    });
  }, reply(400, {error: 'invalid transition Ready -> Done'}));
});

test('404, 401 and 409 keep the status code that views test for, without the path', async () => {
  await withFetch(async () => {
    await assert.rejects(api('/fs/read?project=prj-1&path=a'), e => e.message === 'not found: a (404)' && /\(404\)/.test(e.message) && !e.message.includes('/fs/read'));
  }, reply(404, {error: 'not found: a'}));
  assert.equal(httpMessage(409, {error: 'already answered'}), 'already answered (409)');
  assert.equal(httpMessage(500, {}), 'the controller had an internal error');
  assert.equal(httpMessage(400, {}, 'Bad Request'), 'bad request');
  assert.deepEqual(plainError('not found (404)').text, 'not found');
});

test('a network failure or a timeout gets a plain sentence; the browser text goes to the detail', async () => {
  await withFetch(async () => {
    await assert.rejects(api('/sessions/s1/inject'), e => {
      assert.equal(e.message, 'The controller could not be reached. Check the connection and try again.');
      assert.equal(e.status, 0); assert.equal(errorDetail(e), '/sessions/s1/inject: Failed to fetch');
      return true;
    });
  }, async () => { throw new TypeError('Failed to fetch'); });
  await withFetch(async () => {
    await assert.rejects(api('/slow', {timeout: 3000}), e => e.name === 'TimeoutError' && e.message === 'The controller did not answer within 3 seconds.');
  }, async () => { throw new DOMException('signal timed out', 'TimeoutError'); });
  const ac = new AbortController(); ac.abort();
  await withFetch(async () => {
    await assert.rejects(api('/x', {signal: ac.signal}), e => e.name === 'AbortError');
  }, async () => { throw new DOMException('aborted', 'AbortError'); });
});

test('a reworded error keeps the detail of its cause (board move refusal)', async () => {
  await withFetch(async () => {
    const e = await post('/cards/c9/move', {status: 'done'}).catch(x => x);
    const worded = Object.assign(new Error('The controller refused to move "A" from ready to done: nope.'), {cause: e});
    assert.equal(errorDetail(worded), '/cards/c9/move answered HTTP 400');
    keepDetail(worded); assert.equal(errorDetail(worded.message), '/cards/c9/move answered HTTP 400');
  }, reply(400, {error: 'nope'}));
});

test('a write without an answer has an unknown outcome, never a refusal; a read and a refusal are known', async () => {
  const {outcomeUnknown} = await import('../src/lib/api.js');
  const failed = async (fn, reply) => { let e; await withFetch(async () => { e = await fn().catch(x => x); }, reply); return e; };
  const late = await failed(() => post('/schedules/s1/run', {}, 600000), async () => { throw new DOMException('signal timed out', 'TimeoutError'); });
  assert.ok(outcomeUnknown(late) && outcomeUnknown(late.message)); assert.match(late.message, /600 seconds\. The controller can still be working on it\. Check the current state/);
  const cut = await failed(() => post('/x', {}), async () => { throw new TypeError('Failed to fetch'); });
  assert.ok(outcomeUnknown(cut)); assert.doesNotMatch(cut.message, /try again/i);
  assert.ok(outcomeUnknown(await failed(() => post('/x', {}), async () => new Response('<html>', {status: 504}))), 'a proxy timeout');
  assert.ok(!outcomeUnknown(await failed(() => post('/x', {}), async () => new Response('{"error":"The forge did not answer."}', {status: 502}))), 'an error of the controller');
  assert.ok(!outcomeUnknown(await failed(() => post('/x', {}), async () => new Response('{"error":"no"}', {status: 409}))));
  assert.ok(!outcomeUnknown(await failed(() => api('/x'), async () => { throw new TypeError('Failed to fetch'); })), 'a read changes nothing');
  assert.ok(!outcomeUnknown(null) && !outcomeUnknown(''));
});

test('controllerClock: the clock difference comes from the Date header and fails to zero', async () => {
  const {clockOffset} = await import('../src/lib/api.js');
  const now = Date.parse('2026-12-01T10:00:00Z');
  assert.equal(clockOffset('Tue, 01 Dec 2026 10:20:00 GMT', now), 20 * 60000);
  assert.equal(clockOffset(null, now), 0);
  assert.equal(clockOffset('not a date', now), 0);
});
