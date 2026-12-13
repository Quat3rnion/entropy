import test from 'node:test';
import assert from 'node:assert/strict';
import {sharedRead, accountKey, inflightCount, JOIN_MS} from '../src/lib/sharedRead.js';

function reader() {
  const calls = [];
  const read = path => new Promise((resolve, reject) => calls.push({path, resolve, reject}));
  return {calls, read};
}
const tick = () => new Promise(resolve => setTimeout(resolve, 0));

test('two reads of one path in flight for one account share one request and get separate copies', async () => {
  const r = reader();
  const a = sharedRead('/providers', {account: 'u1', read: r.read});
  const b = sharedRead('/providers', {account: 'u1', read: r.read});
  await tick();
  assert.equal(r.calls.length, 1);
  r.calls[0].resolve([{id: 'p1'}]);
  const [x, y] = await Promise.all([a, b]);
  assert.deepEqual(x, [{id: 'p1'}]);
  assert.notEqual(x, y, 'each caller gets its own copy');
  assert.equal(inflightCount(), 0, 'nothing is kept after the answer');
});

test('a read after the answer asks the controller again', async () => {
  const r = reader();
  const a = sharedRead('/providers', {account: 'u1', read: r.read});
  await tick(); r.calls[0].resolve([]); await a;
  const b = sharedRead('/providers', {account: 'u1', read: r.read});
  await tick();
  assert.equal(r.calls.length, 2);
  r.calls[1].resolve([]); await b;
});

test('another account, fresh and a late caller never join', async () => {
  const r = reader();
  let now = 1000;
  const first = sharedRead('/providers', {account: 'u1', read: r.read, now: () => now});
  const other = sharedRead('/providers', {account: 'u2', read: r.read, now: () => now});
  const fresh = sharedRead('/providers', {account: 'u1', fresh: true, read: r.read, now: () => now});
  now += JOIN_MS + 1;
  const late = sharedRead('/providers', {account: 'u1', read: r.read, now: () => now});
  await tick();
  assert.equal(r.calls.length, 4);
  r.calls.forEach((c, i) => c.resolve(i));
  assert.deepEqual(await Promise.all([first, other, fresh, late]), [0, 1, 2, 3]);
});

test('a failed read fails every caller that joined it and is not kept', async () => {
  const r = reader();
  const a = sharedRead('/providers', {account: 'u1', read: r.read});
  const b = sharedRead('/providers', {account: 'u1', read: r.read});
  await tick();
  r.calls[0].reject(new Error('refused (403)'));
  await assert.rejects(a, /refused/); await assert.rejects(b, /refused/);
  assert.equal(inflightCount(), 0);
});

test('accountKey separates principal, role and sign-in mode', () => {
  const k = (id, role, required) => accountKey({principal: id ? {id, role} : null, required});
  assert.notEqual(k('a', 'admin', true), k('a', 'viewer', true));
  assert.notEqual(k('a', 'admin', true), k('b', 'admin', true));
  assert.notEqual(k(null, null, false), k(null, null, true));
  assert.equal(k('a', 'admin', true), k('a', 'admin', true));
});
