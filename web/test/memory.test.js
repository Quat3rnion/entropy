import {test} from 'node:test';
import assert from 'node:assert/strict';
import {scopeKey, scopeFromKey, scopeLabel, graphQuery, recallTokens, recallQuery, chainQuery, applyFilters, tagPool, tagSafe, entryOptions, scopeOptions, sourceOptions, tagsOf, blankEntry, entryToForm, entryProblem, formToEntry, tagWarning, blankLink, linkProblem, linkPayload, existingLink, layoutGraph, edgeCurves, edgeGeometry, nearestInDirection, chainView, percent, entryLabel, LINK_KINDS, LINK_INFO, linkCounts, BOX_X, BOX_Y} from '../src/lib/memory.js';

const E = (id, o = {}) => ({id, title: 'T ' + id, body: 'b', kind: 'fact', scope: {type: 'global'}, tags: [], source: '', evidence: [], salience: 0.5, confidence: 0.5, status: 'active', superseded_by: null, pinned: false, access_count: 0, created_at: 'x', updated_at: 'x', last_accessed: null, ...o});
const L = (from, to, kind = 'relates_to', weight = 0.5) => ({from, to, kind, weight, note: '', created_at: 'x'});

test('scope keys round trip and a scope label never guesses an id', () => {
  assert.equal(scopeKey({type: 'global'}), 'global'); assert.equal(scopeKey({type: 'project', id: 'prj-1'}), 'project:prj-1'); assert.deepEqual(scopeFromKey('agent:worker'), {type: 'agent', id: 'worker'}); assert.deepEqual(scopeFromKey('global'), {type: 'global'});
  assert.equal(scopeFromKey('project:'), null); assert.equal(scopeFromKey('nope:x'), null); assert.equal(scopeFromKey('x'), null); assert.deepEqual(scopeFromKey('session:ses-a:b'), {type: 'session', id: 'ses-a:b'});
  const ctx = {projects: [{id: 'prj-1', name: 'Core'}], sessions: [{id: 'ses-1', goal: 'Fix it'}]};
  assert.equal(scopeLabel({type: 'project', id: 'prj-1'}, ctx), 'project Core'); assert.equal(scopeLabel({type: 'project', id: 'prj-12345678-zz'}, ctx), 'project prj-1234'); assert.equal(scopeLabel({type: 'session', id: 'ses-1'}, ctx), 'session Fix it'); assert.equal(scopeLabel({type: 'agent', id: 'worker'}, ctx), 'agent worker');
});
test('graph query: an empty scope is never sent (the controller reads it as global); inactive only for non-active statuses; a tag the controller cannot decode is not sent', () => {
  assert.equal(graphQuery({}), ''); assert.equal(graphQuery({scope: '', kind: '', tag: ''}), ''); assert.equal(graphQuery({scope: 'project:prj-1', kind: 'fact', tag: 'infra', status: 'all', limit: 100}), '?scope=project:prj-1&kind=fact&tag=infra&inactive=1&limit=100');
  assert.equal(graphQuery({tag: 'two words'}), ''); assert.equal(graphQuery({scope: 'bad'}), ''); assert.equal(graphQuery({kind: 'weird'}), ''); assert.equal(graphQuery({status: 'retracted'}), '?inactive=1'); assert.ok(tagSafe('a-b_c.d:e') && !tagSafe('a b') && !tagSafe('é'));
});
test('recall sends the ASCII tokens the controller ranks by, joined by +, never percent-encoded text', () => {
  assert.deepEqual(recallTokens('Why did we pick SQLite? (v3)'), ['why', 'did', 'we', 'pick', 'sqlite', 'v3']); assert.equal(recallQuery('Deploy  window', {scope: 'global', limit: 5}), '?q=deploy+window&scope=global&limit=5'); assert.equal(recallQuery('? !'), ''); assert.equal(recallQuery('a'), ''); assert.ok(!recallQuery('é cafe latte').includes('%'));
});
test('chain query bounds depth and nodes', () => { assert.equal(chainQuery({}), '?depth=4&nodes=16'); assert.equal(chainQuery({to: 'mem-2', depth: 99, nodes: 999}), '?to=mem-2&depth=8&nodes=64'); assert.equal(chainQuery({depth: 0, nodes: 1}), '?depth=4&nodes=2'); });
test('client filters: status and tag; edges keep only endpoints that remain', () => {
  const g = {nodes: [E('a', {status: 'retracted', tags: ['x']}), E('b', {status: 'superseded', tags: ['x', 'y']}), E('c', {tags: ['y']})], edges: [L('a', 'b'), L('b', 'c')]};
  assert.deepEqual(applyFilters(g, {status: 'retracted'}).nodes.map(n => n.id), ['a']); assert.deepEqual(applyFilters(g, {status: 'retracted'}).edges, []); assert.deepEqual(applyFilters(g, {status: 'all', tag: 'y'}).nodes.map(n => n.id), ['b', 'c']); assert.equal(applyFilters(g, {status: 'all', tag: 'y'}).edges.length, 1);
  assert.deepEqual(tagPool(g.nodes), ['x', 'y']); assert.deepEqual(applyFilters(null), {nodes: [], edges: []}); assert.equal(linkCounts(g.edges).get('b'), 2);
});
test('options come from loaded data only', () => {
  assert.deepEqual(entryOptions([E('mem-1'), E('mem-2')], {skip: 'mem-1'}).map(o => o.value), ['mem-2']);
  assert.deepEqual(scopeOptions({projects: [{id: 'p1', name: 'P'}], agents: [{name: 'w'}, {name: 'w'}], sessions: [{id: 's1', goal: 'G'}]}).map(o => o.value), ['global', 'project:p1', 'agent:w', 'session:s1']);
  assert.deepEqual(sourceOptions({sessions: [{id: 's1', goal: 'G'}], cards: [{id: 'c1', title: 'Card'}]}).map(o => o.value), ['session:s1', 'card:c1']);
});
test('entry form: limits mirror the controller; the payload keeps status, counters and creation time when editing', () => {
  const f = {...blankEntry(), title: 'ok', body: 'text'}; assert.equal(entryProblem(f), '');
  assert.match(entryProblem({...f, title: ' '}), /title/); assert.match(entryProblem({...f, title: 'x'.repeat(61)}), /61 characters\. The limit is 60/); assert.match(entryProblem({...f, body: 'x'.repeat(2001)}), /2001/); assert.match(entryProblem({...f, scopeType: 'agent'}), /Choose the agent/);
  assert.match(entryProblem({...f, tags: Array.from({length: 17}, (_, i) => 't' + i).join(',')}), /At most 16/); assert.match(entryProblem({...f, tags: 'x'.repeat(33)}), /longer than 32/); assert.match(entryProblem({...f, evidence: [{quote: ' ', source: ''}]}), /Evidence 1 needs a quote/); assert.match(entryProblem({...f, salience: 2}), /salience/);
  assert.deepEqual(tagsOf('a, b  a,c'), ['a', 'b', 'c']); assert.match(tagWarning({tags: 'ok, two:x, é'}), /é cannot be used as a server-side filter/); assert.equal(tagWarning({tags: 'ok'}), '');
  const base = E('mem-1', {status: 'superseded', superseded_by: 'mem-2', access_count: 7, created_at: '2026-01-01T00:00:00Z', last_accessed: '2026-02-01T00:00:00Z'}); const out = formToEntry({...entryToForm(base), title: ' New '}, base);
  assert.equal(out.id, 'mem-1'); assert.equal(out.title, 'New'); assert.equal(out.status, 'superseded'); assert.equal(out.superseded_by, 'mem-2'); assert.equal(out.access_count, 7); assert.equal(out.created_at, '2026-01-01T00:00:00Z'); const fresh = formToEntry({...f, scopeType: 'project', scopeId: 'prj-1'}); assert.equal(fresh.id, ''); assert.deepEqual(fresh.scope, {type: 'project', id: 'prj-1'}); assert.equal(fresh.status, 'active');
});
test('link form: direction decides from and to; self links and bad weights are refused; adding an existing link is detected', () => {
  const f = {...blankLink(), other: 'mem-2', kind: 'supports', weight: 0.8, note: 'n'}; assert.equal(linkProblem(f, 'mem-1'), ''); assert.match(linkProblem({...f, other: ''}, 'mem-1'), /other entry/); assert.match(linkProblem({...f, other: 'mem-1'}, 'mem-1'), /itself/); assert.match(linkProblem({...f, weight: 2}, 'mem-1'), /weight/);
  assert.deepEqual(linkPayload(f, 'mem-1', 'T'), {from: 'mem-1', to: 'mem-2', kind: 'supports', weight: 0.8, note: 'n', created_at: 'T'}); const r = linkPayload({...f, direction: 'in'}, 'mem-1', 'T'); assert.equal(r.from, 'mem-2'); assert.equal(r.to, 'mem-1');
  assert.ok(existingLink([L('mem-1', 'mem-2', 'supports')], r) === null); assert.ok(existingLink([L('mem-2', 'mem-1', 'supports')], r)); assert.equal(LINK_KINDS.length, 8); assert.ok(LINK_KINDS.every(k => LINK_INFO[k].label));
});
test('layout is deterministic, independent of input order, inside the canvas, and keeps nodes apart', () => {
  const nodes = Array.from({length: 30}, (_, i) => E('mem-' + String(i).padStart(2, '0'), {salience: (i % 5) / 4})), edges = nodes.slice(1).map((n, i) => L(nodes[Math.floor(i / 2)].id, n.id, LINK_KINDS[i % 8]));
  const a = layoutGraph(nodes, edges), b = layoutGraph([...nodes].reverse(), [...edges].reverse()); assert.deepEqual(a.pos, b.pos); assert.deepEqual(layoutGraph(nodes, edges).pos, a.pos);
  for (const p of Object.values(a.pos)) assert.ok(p.x >= 0 && p.x <= a.width && p.y >= 0 && p.y <= a.height);
  const ps = Object.values(a.pos); for (let i = 0; i < ps.length; i++) for (let j = i + 1; j < ps.length; j++) assert.ok(Math.abs(ps[i].x - ps[j].x) >= BOX_X - 1 || Math.abs(ps[i].y - ps[j].y) >= BOX_Y - 1, `labels overlap: ${i} ${j}`);
  assert.deepEqual(layoutGraph([], []).pos, {}); const one = layoutGraph([E('x')], []); assert.equal(Object.keys(one.pos).length, 1); assert.ok(a.width >= 480 && a.height >= 320);
});
test('parallel edges are spread as arcs on both sides; a single edge is straight; the line stops at the node edge', () => {
  const c = edgeCurves([L('a', 'b', 'supports'), L('b', 'a', 'contradicts'), L('a', 'b', 'precedes'), L('a', 'c')]); assert.equal(c.get('a\u0000c\u0000relates_to'), 0); const A = {x: 0, y: 0}, B = {x: 100, y: 0}, mids = [['a', 'b', 'supports'], ['b', 'a', 'contradicts'], ['a', 'b', 'precedes']].map(([f, t, k]) => { const g = f === 'a' ? edgeGeometry(A, B, 10, 10, c.get(`${f}\u0000${t}\u0000${k}`)) : edgeGeometry(B, A, 10, 10, c.get(`${f}\u0000${t}\u0000${k}`)); return g.mid.y; }); assert.equal(new Set(mids).size, 3, 'edges share a path: ' + mids);
  const straight = edgeGeometry({x: 0, y: 0}, {x: 100, y: 0}, 10, 10, 0); assert.equal(straight.d, 'M10 0 L85 0'); assert.match(edgeGeometry({x: 0, y: 0}, {x: 100, y: 0}, 10, 10, 1).d, /^M10 0 Q50 52 85 0$/);
});
test('keyboard moves to the nearest node in the arrow direction', () => {
  const pos = {a: {x: 0, y: 0}, b: {x: 100, y: 5}, c: {x: 200, y: 0}, d: {x: 5, y: 100}}; assert.equal(nearestInDirection(pos, 'a', 'right'), 'b'); assert.equal(nearestInDirection(pos, 'a', 'down'), 'd'); assert.equal(nearestInDirection(pos, 'a', 'left'), null); assert.equal(nearestInDirection(pos, 'c', 'left'), 'b'); assert.equal(nearestInDirection(pos, 'zz', 'left'), null);
});
test('chain view: a path keeps order and marks a link followed backwards; no target is a reach list; a target not reached says so instead of showing a path', () => {
  const es = [E('a'), E('b'), E('c')], path = chainView({entries: es, links: [L('a', 'b', 'supports'), L('c', 'b', 'derives_from')]}, 'a', 'c');
  assert.equal(path.mode, 'path'); assert.deepEqual(path.steps.map(s => s.entry.id), ['a', 'b', 'c']); assert.equal(path.steps[1].via.backwards, false); assert.equal(path.steps[2].via.backwards, true);
  assert.equal(chainView({entries: es, links: [L('a', 'b'), L('a', 'c')]}, 'a', '').mode, 'reach'); assert.equal(chainView({entries: es, links: [L('a', 'b'), L('a', 'c')]}, 'a', 'zzz').mode, 'no_path'); assert.equal(chainView({entries: [E('a')], links: []}, 'a', 'a').mode, 'no_path'); assert.equal(chainView(null, 'a').steps.length, 0);
});
test('display helpers', () => { assert.equal(percent(0.456), '46%'); assert.equal(percent(5), '100%'); assert.equal(percent(undefined), '0%'); assert.equal(entryLabel({title: 'x'.repeat(40)}, 10), 'xxxxxxxxx\u2026'); assert.equal(entryLabel({title: 'short'}), 'short'); });

test('a newer version: untouched fields follow it, typed fields stay, and the change list says which is which', async () => {
  const {mergeEdit} = await import('../src/lib/editConflict.js');
  const {entryToForm, newerRows, entryText} = await import('../src/lib/memory.js');
  const e = {id: 'm', title: 'T', body: 'B', kind: 'fact', scope: {type: 'global'}, tags: ['a'], source: '', evidence: [], salience: 0.5, confidence: 0.5, pinned: false, status: 'active'};
  const n = {...e, title: 'T2', body: 'B2', scope: {type: 'project', id: 'p1'}, status: 'retracted'};
  const joined = [['scopeType', 'scopeId']];
  const m = mergeEdit({...entryToForm(e), body: 'mine'}, entryToForm(e), entryToForm(n), joined);
  assert.equal(m.form.title, 'T2'); assert.equal(m.form.body, 'mine'); assert.equal(m.form.scopeId, 'p1');
  const rows = newerRows(m.changes, e, n, s => s.id);
  assert.deepEqual(rows, [{label: 'Status', value: 'retracted', kept: false, note: 'a save keeps it'}, {label: 'Title', value: 'T2', kept: false}, {label: 'Memory', value: 'B2', kept: true}, {label: 'Belongs to', value: 'p1', kept: false}]);
  // Fields that belong together stay together: an own scope type is not mixed with the newer scope id.
  const s = mergeEdit({...entryToForm(e), scopeType: 'agent', scopeId: ''}, entryToForm(e), entryToForm(n), joined);
  assert.deepEqual([s.form.scopeType, s.form.scopeId], ['agent', '']);
  // No own edit: the form equals the newer version, so it is not dirty. An absent field is absent.
  assert.equal(JSON.stringify(mergeEdit(entryToForm(e), entryToForm(e), entryToForm(n)).form), JSON.stringify(entryToForm(n)));
  assert.deepEqual(Object.keys(mergeEdit({a: 1}, {a: 1, planner: 'x'}, {a: 1, planner: 'x'}).form), ['a']);
  assert.equal(entryText({...e, tags: 'a', evidence: [{quote: 'q', source: 's'}]}), 'T\n\nB\n\na\n\nEvidence: q (s)');
});
