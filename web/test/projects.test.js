import {test} from 'node:test';
import assert from 'node:assert/strict';
import {summaryRow, summaryRows, viewRows, costOf, costPath, weekStart, sandboxText, sandboxPosture, effectiveSandbox, SANDBOX_MODES, SANDBOX_NETWORKS, toggleArchived, costLoader} from '../src/lib/projects.js';
import {nestSessions, groupSessions, sessionCounts, projectFilterOptions} from '../src/lib/sessions.js';
import {sanitize} from '../src/lib/prefs.js';

const full = {
  id: 'prj-a', name: 'Alpha', directory: '/srv/alpha', git_url: 'git@host:o/alpha.git',
  repo: {branch: 'main', dirty: true, changed_files: 3}, cards: {by_status: {done: 4, running: 1, ready: 2, zero: 0}},
  running: 1, stalled: 0, sessions_active: 2, interactions_pending: 1, last_activity_at: '2026-12-01T10:00:00Z',
  sandbox: {mode: 'best_effort', network: 'host', offline: false, local_only: false}, errors: {}
};

test('m736 summary mapping keeps known values and orders statuses like the board', () => {
  const r = summaryRow(full);
  assert.equal(r.name, 'Alpha'); assert.equal(r.gitUrl, 'git@host:o/alpha.git');
  assert.deepEqual(r.repo, {branch: 'main', dirty: true, changed: 3});
  assert.deepEqual(r.counts.map(c => c.status), ['ready', 'running', 'done']);
  assert.equal(r.total, 7);
  assert.equal(r.stalled, 0, 'a real zero stays zero');
  assert.deepEqual([r.running, r.sessionsActive, r.interactionsPending], [1, 2, 1]);
  assert.deepEqual(r.sandbox, {mode: 'best_effort', network: 'host', offline: false, localOnly: false});
});

test('m736 summary mapping: unread parts are unknown (null), never 0', () => {
  const r = summaryRow({id: 'prj-b', name: 'Beta', repo: null, cards: {by_status: null}, running: null, stalled: null, sessions_active: null,
    interactions_pending: null, last_activity_at: null, sandbox: null, errors: {cards: 'disk', repo: 'not a git checkout', n: 3}});
  assert.equal(r.counts, null); assert.equal(r.total, null);
  for (const k of ['running', 'stalled', 'sessionsActive', 'interactionsPending', 'lastActivity', 'repo', 'sandbox']) assert.equal(r[k], null, k);
  assert.deepEqual(r.errors, {cards: 'disk', repo: 'not a git checkout'});
  assert.equal(r.repoError, 'not a git checkout');
});

test('m736 fallback rows from GET /api/projects when the summary is absent', () => {
  const rows = summaryRows(null, [{id: 'prj-x', name: 'X', directory: '/x'}, {name: 'no id'}]);
  assert.equal(rows.length, 1); assert.equal(rows[0].fallback, true); assert.equal(rows[0].running, null); assert.equal(rows[0].counts, null);
  assert.deepEqual(summaryRows(null, null), []);
  assert.equal(summaryRows([full, {id: ''}]).length, 1);
});

test('m736 search, archived filter and sort; unknown sorts last', () => {
  const rows = [
    summaryRow({...full, id: 'a', name: 'Alpha', last_activity_at: '2026-12-01T10:00:00Z'}),
    summaryRow({...full, id: 'b', name: 'beta', last_activity_at: null, repo: {branch: 'feature/x', dirty: false}}),
    summaryRow({...full, id: 'c', name: 'Gamma', last_activity_at: '2026-12-02T10:00:00Z'})
  ];
  assert.deepEqual(viewRows(rows).map(r => r.id), ['c', 'a', 'b']);
  assert.deepEqual(viewRows(rows, {sort: 'name'}).map(r => r.id), ['a', 'b', 'c']);
  assert.deepEqual(viewRows(rows, {q: 'feature'}).map(r => r.id), ['b']);
  assert.deepEqual(viewRows(rows, {archived: ['c']}).map(r => r.id), ['a', 'b']);
  assert.deepEqual(viewRows(rows, {archived: ['c'], show: 'archived'}).map(r => [r.id, r.archived]), [['c', true]]);
  assert.equal(viewRows(rows, {archived: ['c'], show: 'all'}).length, 3);
  const costs = {a: {stats: {totals: {cost: 1.5, requests: 3, unpriced_requests: 0}}}, b: {error: 'boom'}, c: {stats: {totals: {cost: 9, requests: 1, unpriced_requests: 0}}}};
  assert.deepEqual(viewRows(rows, {sort: 'cost', costs}).map(r => r.id), ['c', 'a', 'b']);
});

test('m736 7-day cost is honest: loading, error, no requests, unpriced and unknown', () => {
  assert.equal(costOf(undefined).state, 'loading');
  assert.equal(costOf({error: 'x (500)'}).text, 'unavailable');
  assert.equal(costOf({stats: {totals: {requests: 0, cost: 0, unpriced_requests: 0}}}).text, 'no requests');
  assert.equal(costOf({stats: {totals: {requests: 4, cost: 1.234, unpriced_requests: 0}}}).text, '$1.23');
  assert.equal(costOf({stats: {totals: {requests: 4, cost: 1.234, unpriced_requests: 2}}}).text, '$1.23 + 2 unpriced');
  assert.equal(costOf({stats: {totals: {requests: 4, cost: null, unpriced_requests: 4}}}).text, 'unknown (4 unpriced)');
  const now = Date.parse('2026-12-02T12:00:00Z');
  assert.equal(weekStart(now), '2026-11-26');
  assert.equal(costPath('prj-a', now), '/stats?project=prj-a&from=2026-11-26');
});

// What GET /api/stats answers (crates/harness/src/stats.rs: totals.cost is a Cost object; total is null when nothing was priced).
const nested = (total, requests, unpriced_requests) => ({stats: {totals: {requests, unpriced_requests, priced_requests: requests - unpriced_requests,
  cost: {input: null, output: null, cache_read: null, cache_write: null, reasoning: null, total}, api_equivalent_cost: null}}});

test('t_38e39d45 7-day cost reads the controller shape totals.cost.total', () => {
  assert.deepEqual(costOf(nested(12.34, 7, 0)), {state: 'ok', cost: 12.34, unpriced: 0, requests: 7, text: '$12.34'});
  assert.equal(costOf(nested(1.5, 10, 2)).text, '$1.50 + 2 unpriced', 'partial stays partial');
  assert.equal(costOf(nested(null, 4, 4)).text, 'unknown (4 unpriced)', 'nothing priced stays unknown');
  assert.equal(costOf(nested(0, 0, 0)).text, 'no requests');
  assert.equal(costOf(nested(0, 3, 0)).text, '$0.00', 'a priced zero is a real zero');
  assert.equal(costOf({stats: {totals: {requests: 2, unpriced_requests: 0, cost: {}}}}).cost, null, 'a cost object without total is unknown');
  assert.equal(costOf({stats: {totals: {requests: 2, unpriced_requests: 0, cost: 'x'}}}).cost, null);
  assert.equal(costOf({stats: {totals: {requests: 7, unpriced_requests: 0, cost: 12.34}}}).text, '$12.34', 'legacy scalar still reads');
  assert.equal(costOf({error: 'x (503)'}).state, 'error');
});

test('t_38e39d45 cost sort uses the nested total; unknown and unavailable sort last', () => {
  const rows = ['a', 'b', 'c', 'd'].map(id => summaryRow({...full, id, name: id.toUpperCase()}));
  const costs = {a: nested(1.5, 10, 2), b: nested(12.34, 7, 0), c: nested(null, 3, 3), d: {error: 'boom'}};
  assert.deepEqual(viewRows(rows, {sort: 'cost', costs}).map(r => r.id), ['b', 'a', 'c', 'd']);
});

const defer = () => { let res, rej; const p = new Promise((a, b) => { res = a; rej = b; }); return {p, res, rej}; };
const tick = () => new Promise(r => setImmediate(r));
function loaderHarness(limit) {
  const calls = [], got = {};
  const l = costLoader({fetch: id => { const d = defer(); calls.push({id, d}); return d.p; }, set: (id, v) => { got[id] = v; }, limit});
  return {l, calls, got};
}

test('t_38e39d45 cost loader: on-screen rows load, at most `limit` at a time, once each', async () => {
  const {l, calls, got} = loaderHarness(2);
  l.show('a'); l.show('b'); l.show('c'); l.show('a'); await tick();
  assert.deepEqual(calls.map(c => c.id), ['a', 'b']);
  calls[0].d.res({totals: {}}); await tick();
  assert.deepEqual(calls.map(c => c.id), ['a', 'b', 'c']);
  assert.deepEqual(got.a, {stats: {totals: {}}});
  calls[1].d.rej(new Error('stats (500)')); await tick();
  assert.deepEqual(got.b, {error: 'stats (500)'});
  l.hide('a'); l.show('a'); await tick();
  assert.equal(calls.length, 3, 'a loaded row is not read again until Refresh');
});

test('t_38e39d45 cost loader: Refresh reloads every row still on screen, including one in flight', async () => {
  const {l, calls, got} = loaderHarness(3);
  l.show('a'); l.show('b'); l.show('off'); await tick();
  calls[0].d.res({totals: {n: 1}}); calls[2].d.res({totals: {n: 1}}); await tick();
  l.hide('off');
  l.refresh(); await tick();
  assert.deepEqual(calls.map(c => c.id), ['a', 'b', 'off', 'a'], 'visible a reloads; off-screen row waits; b is still in flight');
  calls[1].d.res({totals: {old: true}}); await tick();
  assert.equal(got.b, undefined, 'the answer from before Refresh is dropped');
  assert.deepEqual(calls.map(c => c.id), ['a', 'b', 'off', 'a', 'b'], 'the in-flight visible row is read again');
  calls[3].d.res({totals: {n: 2}}); calls[4].d.res({totals: {n: 2}}); await tick();
  assert.deepEqual([got.a, got.b], [{stats: {totals: {n: 2}}}, {stats: {totals: {n: 2}}}]);
  l.show('off'); await tick();
  assert.equal(calls.at(-1).id, 'off', 'an off-screen row loads again when it scrolls back');
});

test('m736 sandbox words and archive toggle', () => {
  assert.equal(sandboxText(null), null);
  const trusted = sandboxText({mode: 'off', network: 'none'});
  assert.equal(trusted.mode, 'Off (trusted local)');
  assert.equal(trusted.net, 'network setting: none');
  assert.match(trusted.detail, /If the controller allows an unconfined run, it has no filesystem isolation/);
  assert.match(sandboxText({mode: 'best_effort'}).detail, /may allow an unconfined run/i);
  assert.match(sandboxText({mode: 'required'}).detail, /no unconfined fallback/i);
  assert.equal(sandboxText({mode: 'off', network: 'host', offline: true}).net, 'offline');
  assert.equal(sandboxText({mode: 'off', network: 'host', localOnly: true}).net, 'local only');
  assert.deepEqual(sandboxText({}), {mode: 'unknown', net: 'network unknown', detail: null});
  assert.deepEqual(sandboxText({mode: 'other', network: 'custom'}), {mode: 'other', net: 'network setting: custom', detail: null});
  assert.deepEqual(toggleArchived(['a'], 'b'), ['a', 'b']); assert.deepEqual(toggleArchived(['a', 'b'], 'a'), ['b']);
});

test('t_cec49131 sandbox words: the display and the control share one vocabulary', () => {
  // The option list is the single source: every mode it names renders the same words in the
  // read-only display (sandboxText) and in the control's picker (ProjectSandbox.svelte).
  assert.deepEqual(SANDBOX_MODES.map(m => m.value), ['required', 'best_effort', 'off'], 'the order follows the controller Mode enum');
  assert.deepEqual(SANDBOX_NETWORKS.map(n => n.value), ['none', 'host']);
  for (const m of SANDBOX_MODES) {
    const text = sandboxText({mode: m.value, network: 'none'});
    assert.equal(text.mode, m.label);
    assert.equal(text.detail, m.detail);
  }
});

test('t_cec49131 sandbox posture: a half-reported or unknown posture is null, never a guess', () => {
  assert.deepEqual(sandboxPosture({sandbox: {mode: 'off', network: 'host', browser_allowlist: []}}), {mode: 'off', network: 'host'});
  assert.equal(sandboxPosture(null), null);
  assert.equal(sandboxPosture(undefined), null);
  assert.equal(sandboxPosture({}), null);
  assert.equal(sandboxPosture({sandbox: null}), null);
  assert.equal(sandboxPosture({sandbox: {mode: 'required'}}), null, 'a network-less answer is unknown');
  assert.equal(sandboxPosture({sandbox: {mode: 'off', network: 'mesh'}}), null);
  assert.equal(sandboxPosture({sandbox: {mode: 'whatever', network: 'host'}}), null);
});

const S = (id, project, status = 'completed', updated = '2026-12-01T00:00:00Z', parent_id = null) => ({s: {id, project, status, updated_at: updated, parent_id, agent: 'a', goal: id}, pinned: false, archived: false});

test('m736 nesting: children follow their parent with depth; an orphan child stays at the top', () => {
  const rows = [S('p1', 'A'), S('c1', 'A', 'running', undefined, 'p1'), S('g1', 'A', 'completed', undefined, 'c1'), S('p2', 'A'), S('o1', 'A', 'completed', undefined, 'gone')];
  const out = nestSessions([rows[2], rows[1], rows[0], rows[3], rows[4]]);
  assert.deepEqual(out.map(r => [r.s.id, r.depth, r.subagent]), [['p1', 0, false], ['c1', 1, true], ['g1', 2, true], ['p2', 0, false], ['o1', 0, true]]);
  assert.equal(out[0].children, 1);
  // A parent cycle never loses a row.
  const cyc = nestSessions([S('x', 'A', 'completed', undefined, 'y'), S('y', 'A', 'completed', undefined, 'x')]);
  assert.deepEqual(cyc.map(r => r.s.id).sort(), ['x', 'y']);
});

test('m736 grouping: counts, running groups first, then most recent', () => {
  const rows = [S('a1', 'A', 'completed', '2026-12-02T00:00:00Z'), S('b1', 'B', 'running', '2026-11-01T00:00:00Z'), S('b2', 'B', 'unknown'),
    S('c1', 'C', 'unknown', '2026-11-30T00:00:00Z'), S('n1', '', 'completed', '2026-01-01T00:00:00Z'), S('b3', 'B', 'completed', undefined, 'b1')];
  const g = groupSessions(rows, id => ({A: 'Alpha', B: 'Beta'})[id] ?? '');
  assert.deepEqual(g.map(x => x.project), ['B', 'A', 'C', '']);
  assert.deepEqual(g[0].counts, {running: 1, unknown: 1, total: 3});
  assert.equal(g[0].name, 'Beta'); assert.equal(g[2].name, '');
  assert.deepEqual(g[0].rows.map(r => [r.s.id, r.depth]).slice(0, 2), [['b1', 0], ['b3', 1]]);
  assert.deepEqual(sessionCounts([]), {running: 0, unknown: 0, total: 0});
});

test('m736 project filter options come from the controller list and the sessions', () => {
  const o = projectFilterOptions([{id: 'A', name: 'Alpha'}], [{project: 'A'}, {project: 'Z'}, {project: 'A'}], id => (id === 'Z' ? '' : id));
  assert.deepEqual(o.map(x => [x.value, x.label]), [['A', 'Alpha'], ['Z', 'Z']]);
  assert.match(o[0].sub, /2 sessions/);
  assert.deepEqual(projectFilterOptions(null, null), []);
});

test('m736 prefs: grouped sessions default on, flat persists, archived projects sanitised', () => {
  assert.equal(sanitize({}).sessionsGrouped, true);
  assert.equal(sanitize({sessionsGrouped: false}).sessionsGrouped, false);
  assert.deepEqual(sanitize({archivedProjects: ['a', 'a', 3, '']}).archivedProjects, ['a']);
  assert.equal(sanitize({view: 'projects'}).view, 'projects');
});

const EFF = (mode, network, reason = null, note = null) => ({effective_sandbox: {mode, network, reason, note}, sandbox: {mode: 'off', network: 'host'}});

test('effective sandbox: only a complete answer of the controller counts', () => {
  for (const s of [null, {}, {sandbox: {mode: 'off', network: 'host'}}, {effective_sandbox: null}, {effective_sandbox: {mode: 'off'}}, {effective_sandbox: {mode: 'x', network: 'host'}}, {effective_sandbox: {mode: 'off', network: 'mesh'}}])
    assert.equal(effectiveSandbox(s), null, JSON.stringify(s));
});

test('effective sandbox: the saved setting applies and gives one line', () => {
  const words = (mode, network) => { const e = effectiveSandbox(EFF(mode, network)); assert.equal(e.kind, 'saved'); assert.equal(e.why, ''); assert.equal(e.link, null); return e.text; };
  assert.equal(words('required', 'none'), 'Commands run in the sandbox without network.');
  assert.equal(words('required', 'host'), 'Commands run in the sandbox with the host network.');
  assert.match(words('best_effort', 'none'), /in the sandbox without network\. If the sandbox is not available/);
  const host = effectiveSandbox(EFF('off', 'host'));
  assert.equal(host.kind, 'host');
  assert.match(host.text, /on the host, without a sandbox/);
});

test('effective sandbox: each reason says what applies, why and what to do', () => {
  const view = (...a) => effectiveSandbox(EFF(...a));
  const specialists = view('required', 'none', 'specialists', 'note');
  assert.equal(specialists.kind, 'overruled');
  assert.equal(specialists.text, 'Commands run in the sandbox without network.');
  assert.match(specialists.why, /specialist profiles/); assert.match(specialists.fix, /project without specialist profiles/);
  assert.equal(specialists.link.cc, 'profiles');

  const unverified = view('required', 'none', 'unverified');
  assert.equal(unverified.kind, 'overruled'); assert.match(unverified.why, /cannot check/); assert.equal(unverified.link.cc, 'profiles');

  for (const [reason, word] of [['offline', /offline/], ['local_only', /local-only/]]) {
    const limited = view('required', 'none', reason), refused = view('off', 'none', reason);
    assert.equal(limited.kind, 'overruled'); assert.match(limited.why, word); assert.match(limited.link.href, /^https:/);
    assert.equal(refused.kind, 'refused'); assert.equal(refused.text, 'Commands are refused.'); assert.match(refused.why, word);
    assert.match(refused.fix, /Required/);
  }
  const keys = view('required', 'host', 'ssh_keys'), refused = view('off', 'host', 'ssh_keys');
  assert.equal(keys.kind, 'overruled'); assert.equal(keys.text, 'Commands run in the sandbox with the host network.'); assert.equal(keys.link.view, 'hosts');
  assert.equal(refused.kind, 'refused'); assert.match(refused.why, /SSH keys/);
  assert.equal(refused.fix, 'Set the sandbox mode to Required to run commands in the sandbox. To run them without the sandbox, remove the key files from ssh-keys/ in the controller state directory; the hosts that use them then stop working.');

  const open = view('off', 'host', 'unconfined');
  assert.equal(open.kind, 'host'); assert.match(open.why, /Network None has no effect/);
});

test('effective sandbox: a reason that this panel does not know shows the note of the controller', () => {
  const e = effectiveSandbox(EFF('off', 'none', 'quarantine', 'The project is in quarantine.'));
  assert.equal(e.kind, 'overruled'); assert.equal(e.why, 'The project is in quarantine.');
  assert.doesNotMatch(e.text, /run on the host|refused/, 'mode off with an unknown reason claims nothing');
});
