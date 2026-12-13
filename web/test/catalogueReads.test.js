import test from 'node:test';
import assert from 'node:assert/strict';
import {readCatalogue, watchCatalogue, invalidateCatalogue} from '../src/lib/catalogueReads.js';

test('refresh project profiles, leave another project cached, and coalesce simultaneous picker reads', async t => {
  const requests = [];
  t.mock.method(globalThis, 'fetch', async url => { requests.push(url); return Response.json([]); });
  const paths = ['project=A', 'project=A&profile=restricted', 'project=B'].map(q => `/tools/catalogue?${q}`);
  await Promise.all(paths.map(readCatalogue));
  const notify = paths.map(path => t.mock.fn(() => readCatalogue(path)));
  const stop = paths.map((path, i) => watchCatalogue(path, notify[i]));
  try {
    invalidateCatalogue('A');
    await Promise.all(paths.map(readCatalogue));
    assert.deepEqual(requests, [...paths, ...paths.slice(0, 2)].map(path => `/api${path}`));
    assert.deepEqual(notify.map(fn => fn.mock.callCount()), [1, 1, 0]);
    invalidateCatalogue('');
    await Promise.all(paths.map(readCatalogue));
    assert.deepEqual(notify.map(fn => fn.mock.callCount()), [2, 2, 1]);
  } finally { stop.forEach(fn => fn()); invalidateCatalogue(''); }
});
