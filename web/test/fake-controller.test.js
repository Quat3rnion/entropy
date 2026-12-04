// The shared fake controller of the browser suites validates every fixture against the route catalogue (openapi.json).
import test from 'node:test';
import assert from 'node:assert/strict';
import {createRequire} from 'node:module';
import {readdirSync, readFileSync} from 'node:fs';
const require = createRequire(import.meta.url);
const {validateFixture, resolve} = require('./browser/fake-controller.cjs');

const project = {id: 'p1', name: 'Demo', created_at: '2026-12-01T10:00:00Z', directory: null, git_url: null, default_branch: null, instructions: []};

test('a fixture with the real shape passes', () => {
  assert.deepEqual(validateFixture('GET /api/projects', 200, [project], {suite: 'unit'}), []);
  assert.deepEqual(validateFixture('POST /api/projects', 201, project, {suite: 'unit'}), []);
});

test('an extra field fails and names the suite, the operation and the JSON path', () => {
  const errors = validateFixture('GET /api/projects', 200, [project, {...project, colour: 'red'}], {suite: 'unit'});
  assert.equal(errors.length, 1);
  assert.match(errors[0], /^fake controller \(unit\): GET \/api\/projects -> 200: \$\[1\]\.colour: extra field$/);
});

test('a missing required field fails', () => {
  const {name, ...noName} = project;
  const errors = validateFixture('GET /api/projects', 200, [noName], {suite: 'unit'});
  assert.deepEqual(errors, ['fake controller (unit): GET /api/projects -> 200: $[0].name: missing required field']);
});

test('a wrong type fails', () => {
  const errors = validateFixture('GET /api/projects', 200, [{...project, instructions: 'none'}], {suite: 'unit'});
  assert.deepEqual(errors, ['fake controller (unit): GET /api/projects -> 200: $[0].instructions: must be array']);
});

test('nested and composed shapes are closed too', () => {
  const state = {required: true, env_forced: false, has_users: true, principal: {id: 'u', name: 'Ada', role: 'owner', extra: 1}, route_hints: null};
  assert.match(validateFixture('GET /api/auth/state', 200, state, {suite: 'unit'}).join('\n'), /\$\.principal\.extra: extra field/);
  const interaction = {id: 'i1', kind: 'question', title: 'Pick', project_id: 'p1', state: 'pending'};
  const ok = validateFixture('GET /api/interactions/{id}', 200, interaction, {suite: 'unit'});
  // allOf members are open, the owner is closed: a field of either member passes, an unknown field fails.
  assert.ok(!ok.some(e => /\.(project_id|state): extra field/.test(e)), ok.join('\n'));
  assert.match(validateFixture('GET /api/interactions/{id}', 200, {...interaction, bogus: true}, {suite: 'unit'}).join('\n'), /\$\.bogus: extra field/);
});

test('error statuses use the Error shape, undeclared statuses and content types fail', () => {
  assert.deepEqual(validateFixture('GET /api/projects', 409, {error: 'conflict'}, {suite: 'unit'}), []);
  assert.match(validateFixture('GET /api/projects', 500, {message: 'x'}, {suite: 'unit'}).join('\n'), /\$\.error: missing required field/);
  assert.match(validateFixture('POST /api/projects', 200, project, {suite: 'unit'}).join('\n'), /status 200 is not declared/);
  assert.match(validateFixture('GET /api/projects', 200, 'hello', {suite: 'unit', contentType: 'text/plain'}).join('\n'), /content type "text\/plain" is not declared/);
});

test('an operation outside the route catalogue fails', () => {
  assert.throws(() => validateFixture('GET /api/no-such-thing', 200, {}, {suite: 'unit'}), /fake controller \(unit\): unknown operation GET \/api\/no-such-thing/);
  assert.throws(() => validateFixture('PATCH /api/projects', 200, {}, {suite: 'unit'}), /unknown operation/);
});

test('literal paths resolve before templates, as in the controller', () => {
  assert.equal(resolve('GET', '/api/projects/summary').op.template, '/api/projects/summary');
  assert.equal(resolve('GET', '/api/projects/p1/cards').op.template, '/api/projects/{project}/cards');
  assert.equal(resolve('GET', '/api/nope'), null);
});

test('no browser suite mocks /api outside the shared fake controller', () => {
  const dir = new URL('./browser/suites/', import.meta.url);
  const offenders = [];
  for (const f of readdirSync(dir).filter(f => f.endsWith('.cjs'))) {
    readFileSync(new URL(f, dir), 'utf8').split('\n').forEach((line, i) => {
      if (/\.route\(\s*(['"`/]|new RegExp)[^)]*api/.test(line) && !/fake\w*\.route|\bF\.route/.test(line)) offenders.push(`${f}:${i + 1}`);
    });
  }
  assert.deepEqual(offenders, []);
});

test('every catalogue gap cites its source and names a property or media type the catalogue does not have yet', () => {
  const {raw, gaps} = require('./browser/fake-controller.cjs').catalogue();
  const {gapTarget} = require('./browser/fake-controller.cjs');
  const stale = [];
  for (const [where, props] of Object.entries(gaps.properties)) {
    const target = gapTarget(structuredClone(raw.components.schemas), where);
    for (const [prop, gap] of Object.entries(props)) {
      assert.match(gap.source ?? '', /^crates\/harness\/src\/\S+\.rs:\d+/, `${where}.${prop} has no Rust source`);
      if (target.properties && prop in target.properties) stale.push(`${where}.${prop}`);
    }
  }
  for (const [key, codes] of Object.entries(gaps.content)) {
    const [method, template] = key.split(' ');
    for (const [code, types] of Object.entries(codes)) for (const [ct, gap] of Object.entries(types)) {
      assert.match(gap.source ?? '', /^crates\/harness\/src\/\S+\.rs:\d+/, `${key} ${ct} has no Rust source`);
      if (raw.paths[template][method.toLowerCase()].responses[code]?.content?.[ct]) stale.push(`${key} ${code} ${ct}`);
    }
  }
  assert.deepEqual(stale, [], 'the route catalogue now declares these: remove them from catalogue-gaps.json');
});

test('a catalogue gap opens only its own property', () => {
  const card = {id: 'c', project_id: 'p', title: 't', body: '', status: 'ready', priority: 0, dependencies: [], created_at: '2026-12-01T10:00:00Z'};
  assert.deepEqual(validateFixture('GET /api/cards/{card}', 200, {...card, forge_unread: 2}, {suite: 'unit'}), []);
  assert.match(validateFixture('GET /api/cards/{card}', 200, {...card, forge_unread: 'two'}, {suite: 'unit'}).join('\n'), /\$\.forge_unread: must be integer/);
  assert.match(validateFixture('GET /api/cards/{card}', 200, {...card, forge_read: 2}, {suite: 'unit'}).join('\n'), /\$\.forge_read: extra field/);
  assert.match(validateFixture('GET /api/cards/{card}', 200, {...card, plan: null}, {suite: 'unit'}).join('\n'), /\$\.plan: must be object/);
});

test('every fake unroute names the exact operations of a fake route call', () => {
  const dir = new URL('./browser/suites/', import.meta.url);
  const ops = list => [...new Set([...list.matchAll(/'([^']+)'/g)].map(m => m[1]))].sort().join('|');
  const routes = new Set(), unroutes = [];
  for (const f of readdirSync(dir).filter(f => f.endsWith('.cjs'))) {
    const src = readFileSync(new URL(f, dir), 'utf8');
    for (const m of src.matchAll(/\.route\((\[[^\]]*\])/g)) routes.add(ops(m[1]));
    for (const m of src.matchAll(/\.route\(\{op: '([^']+)'/g)) routes.add(m[1]);
    for (const m of src.matchAll(/\.unroute\((\[[^\]]*\])/g)) unroutes.push([f, ops(m[1])]);
  }
  assert.deepEqual(unroutes.filter(([, k]) => !routes.has(k)), []);
});
