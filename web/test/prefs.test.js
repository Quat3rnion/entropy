import assert from 'node:assert/strict';
import test from 'node:test';
import {load, save, sanitize, remember, DEFAULTS} from '../src/lib/prefs.js';

const memory = (seed = {}) => { const m = {...seed}; return {getItem: k => m[k] ?? null, setItem: (k, v) => { m[k] = v; }, m}; };

test('saved view state round-trips', () => {
  const s = memory();
  const prefs = {...DEFAULTS, project: 'p1', view: 'queue', theme: 'light', filters: {status: ['ready'], owner: 'ann', priority: 'high', search: 'x', showArchived: true}};
  assert.equal(save(s, prefs), true);
  const back = load(s);
  assert.equal(back.project, 'p1'); assert.equal(back.view, 'queue'); assert.equal(back.theme, 'light');
  assert.deepEqual(back.filters, prefs.filters);
});

test('corrupt or hostile storage falls back to defaults', () => {
  assert.deepEqual(load(memory({'entropy.operator.v2': '{not json'})), sanitize(null));
  const bad = sanitize({view: 'nope', theme: 'pink', density: 5, filters: {priority: 'zzz', status: 'ready'}, recents: [{id: 5}, {id: 'ok', name: 7}]});
  assert.equal(bad.view, 'board'); assert.equal(bad.theme, 'dark'); assert.equal(bad.density, 'compact');
  assert.equal(bad.filters.priority, 'all'); assert.deepEqual(bad.filters.status, []);
  assert.deepEqual(bad.recents, [{id: 'ok', name: ''}]);
  assert.equal(load(null).view, 'board');
});

test('recent projects are unique, newest first and bounded', () => {
  let r = [];
  for (let i = 0; i < 15; i++) r = remember(r, 'p' + i, 'n' + i);
  assert.equal(r.length, 12); assert.equal(r[0].id, 'p14');
  r = remember(r, 'p5');
  assert.equal(r[0].id, 'p5'); assert.equal(r[0].name, 'n5'); assert.equal(r.filter(x => x.id === 'p5').length, 1);
});

import {projectList, projectName} from '../src/lib/prefs.js';
test('controller projects win; browser recents are a fallback only when the read failed', () => {
  const recents = [{id: 'local', name: 'Local only'}];
  const fetched = [{id: 'a', name: 'Alpha', created_at: '2026-01-01T00:00:00Z'}, {id: 'b', name: 'Beta', created_at: '2026-02-01T00:00:00Z'}, {id: 5}, null];
  const ok = projectList(fetched, recents);
  assert.equal(ok.source, 'controller'); assert.deepEqual(ok.rows.map(r => r.id), ['b', 'a']);
  assert.equal(projectList([], recents).source, 'controller');
  assert.deepEqual(projectList([], recents).rows, []);
  const fb = projectList(null, recents);
  assert.equal(fb.source, 'browser'); assert.deepEqual(fb.rows.map(r => r.id), ['local']);
});
test('project name prefers the controller name', () => {
  const recents = [{id: 'a', name: 'Old'}, {id: 'c', name: 'Cee'}];
  assert.equal(projectName('a', [{id: 'a', name: 'Alpha'}], recents), 'Alpha');
  assert.equal(projectName('c', [{id: 'a', name: 'Alpha'}], recents), 'Cee');
  assert.equal(projectName('zz', null, recents), '');
});
