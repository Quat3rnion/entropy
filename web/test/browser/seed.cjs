#!/usr/bin/env node
// Seed a SCRATCH controller through its public API. Never point this at a controller whose data you keep.
//   SEED_API=http://127.0.0.1:18091/api node test/browser/seed.cjs
// Creates one project with cards in every workflow state (triage, todo, ready, running, blocked, review, done, archived; a
// completion contract with unrecorded checks),
// two agents, two sessions with queued injections, a note, a plan with todos and a proposed second plan.
const API = (process.env.SEED_API || 'http://127.0.0.1:18091/api').replace(/\/$/, '');
const call = async (method, path, body) => {
  const r = await fetch(API + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text(); let json; try { json = JSON.parse(text); } catch { json = text; }
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return json;
};
const stamp = '2026-11-29T08:00:00Z';
(async () => {
  const existing = await call('GET', '/projects'); if (existing.length && process.env.SEED_FORCE !== '1') { console.log(`controller already has ${existing.length} project(s); not seeding (SEED_FORCE=1 to add anyway)`); return; }
  const P = (await call('POST', '/projects', {name: 'Scheduler hardening'})).id;
  if (process.env.SEED_DIRECTORY) await call('POST', `/projects/${P}/location`, {directory: process.env.SEED_DIRECTORY}); // enroll a checkout so the Files view has data
  // The seeded cards are fixtures. Without a model they would fail if auto-dispatch started them.
  await call('PATCH', `/projects/${P}/settings`, {auto_dispatch: false});
  const card = async (title, body, priority, deps = []) => (await call('POST', `/projects/${P}/cards`, {title, body, priority, dependencies: deps})).id;
  // Hold deterministic workflow fixtures; the normal tick starts a controller agent.
  const tick = () => call('POST', '/tick', {project_id: P, external_worker: true});
  const dispatch = async (id, title) => {
    await call('POST', `/cards/${id}/ready`);
    const report = await tick();
    if (!report.reserved.includes(id)) throw new Error(`could not reserve "${title}": ${report.waiting[id] ?? 'no reservation'}`);
  };
  // Finish the workflow fixtures before reserving long-lived runs. The tick
  // respects capacity, even when the scratch controller has only one slot.
  const c3 = await card('Document dispatch capacity limits', '', 0);
  await dispatch(c3, 'Document dispatch capacity limits');
  await call('POST', `/cards/${c3}/review`);
  const d1 = await card('Write release notes', 'Summarize the scheduler changes.', 1);
  await dispatch(d1, 'Write release notes');
  await call('POST', `/cards/${d1}/complete`, {summary: 'Release notes drafted.', metadata: {changed_files: ['docs/release.md'], checks_passed: []}});
  const a1 = await card('Remove the legacy worktree flag', 'Obsolete after the fenced reserve.', -5);
  await dispatch(a1, 'Remove the legacy worktree flag');
  await call('POST', `/cards/${a1}/cancel`); await call('POST', `/cards/${a1}/archive`);

  const c1 = await card('Fix lease expiry race in dispatcher', 'The dispatcher reserves a card twice when two ticks overlap. Add a fenced reserve.', 3);
  const c2 = await card('Add regression test for overlapping ticks', 'Cover the race with a deterministic test.', 2, [c1]);
  await card('Rotate scratch worktrees after cancel', 'Cleanup follow-up.', -1);
  const c5 = await card('Review scheduler evidence bundle with a deliberately long title that must truncate in rows and strips', 'Check red/green evidence before merge.', 1);
  for (const c of [c1, c2, c5]) await call('POST', `/cards/${c}/ready`);
  await tick(); // c1 runs; c5 can remain Ready if c1 uses the only slot.
  // Add these after the last tick, so it cannot promote or reserve them.
  await call('POST', '/cards/triage', {project_id: P, title: 'Idea: rate-limit the tick endpoint', body: 'Operators can overload the controller with repeated ticks.', priority: 4});
  await call('POST', '/cards/triage', {project_id: P, title: 'Idea: show queue wait reason on every card', body: '', priority: 0});
  const sp = (await call('POST', '/cards/triage', {project_id: P, title: 'Idea: document the four block kinds', body: 'Operators confuse needs_input and capability.', priority: 0})).id;
  await call('POST', `/cards/${sp}/specify`, {goal: 'Document block kinds', approach: 'Add a table to the operator guide.', acceptance: 'Each kind has one example.'}); // triage -> todo, no parent
  const w = await card('Wire the fenced reserve into the worker', 'Depends on the dispatcher fix.', 2);
  await call('POST', `/cards/${w}/ready`); await call('POST', `/cards/${c1}/link`, {child_id: w}); // ready -> todo while c1 is open
  const k = await card('Provision the release signing key', 'The release job needs a signing key.', 2);
  await call('POST', `/cards/${k}/ready`); await call('POST', `/cards/${k}/block`, {kind: 'needs_input', reason: 'Need the signing key from the release owner'}); // ready -> blocked
  const rel = await card('Ship the release (waits for two parents)', 'Fan-in: needs the regression test and the worker wiring.', 1);
  await call('POST', `/cards/${rel}/ready`); await call('POST', `/cards/${c2}/link`, {child_id: rel}); await call('POST', `/cards/${w}/link`, {child_id: rel});
  await call('POST', `/cards/${c5}/contract`, {checks: ['unit-tests', 'lint']}); // required checks that are not recorded: not_run
  for (const a of ['reviewer', 'builder']) await call('POST', '/agents', {name: a, soul_md: `# ${a}`, system_prompt: `You are ${a}.`, model: '', tool_allow: [], scope: 'global'});
  const s1 = (await call('POST', '/sessions', {agent: 'worker', project: P, goal: 'Fix lease expiry race'})).id;
  await call('POST', '/sessions', {agent: 'reviewer', project: P, goal: 'Review scheduler evidence'});
  await call('POST', `/sessions/${s1}/inject`, {kind: 'steer', text: 'Prefer a fenced reserve over a mutex.'});
  await call('POST', `/sessions/${s1}/inject`, {kind: 'queue', text: 'After that, add the regression test.'});
  await call('POST', '/knowledge/notes', {id: '', project_id: P, title: 'Dispatcher invariants', body: 'A card has at most one open attempt.\nLeases are fenced by generation.', source: 'human', chat_ref: null, revision: '', created_at: stamp, updated_at: stamp});
  const plan = (await call('POST', '/knowledge/plans', {project_id: P, title: 'Fence the dispatcher reserve', markdown: '# Fence the dispatcher reserve\n\n## Steps\n- [x] Reproduce the double reserve\n- [ ] Add regression test\n'})).id;
  const todo = async (text, done, plan_id, dependencies = []) => (await call('POST', '/knowledge/todos', {id: '', project_id: P, text, done, plan_id, dependencies, created_at: stamp, updated_at: stamp})).id;
  const t1 = await todo('Reproduce the double reserve', true, plan); await todo('Add regression test', false, plan, [t1]); await todo('Ask ops about worktree retention', false, null);
  await call('POST', `/knowledge/plans/${plan}/review`, {status: 'proposed'});
  const revision = (await call('GET', `/knowledge/plans?project=${P}`))[0].revision;
  await call('POST', `/knowledge/plans/${plan}/review`, {status: 'approved', rationale: 'Scope is small and the invariant is testable.', revision});
  const plan2 = (await call('POST', '/knowledge/plans', {project_id: P, title: 'Retire shared-tree workspace mode', markdown: '## Steps\n- [ ] Inventory callers\n'})).id;
  await call('POST', `/knowledge/plans/${plan2}/review`, {status: 'proposed'});
  // M7.9 data: inheritable global agents, a project override and a project-only agent, a tool policy and pending approvals. Needs a controller from 991fd79.
  const def = (name, scope = 'global') => ({name, soul_md: `# ${name}`, system_prompt: `You are ${name}.`, model: name === 'auditor' ? 'audit-model' : '', tool_allow: ['read'], scope});
  try {
    await call('POST', '/agents/definitions/global', def('auditor')); await call('POST', '/agents/definitions/global', def('planner'));
    await call('POST', `/projects/${P}/agents`, {...def('auditor'), model: 'project-audit-model'}); await call('POST', `/projects/${P}/agents`, def('local-helper'));
    await call('PUT', '/permissions/reviewer', {default: 'ask', rules: [{pattern: 'read*', permission: 'allow'}, {pattern: 'read_file', permission: 'deny'}, {pattern: 'bash*', permission: 'deny'}]});
    await call('POST', '/permissions/reviewer/request', {tool: 'bash', arguments_hash: 'sha256:aaaa1111'}); await call('POST', '/permissions/reviewer/request', {tool: 'write_file', arguments_hash: 'sha256:bbbb2222'});
    await call('POST', '/permissions/builder/request', {tool: 'bash', arguments_hash: 'sha256:cccc3333'});
  } catch (e) { console.log('# M7.9 seed skipped: ' + e.message); }
  console.log(`seeded project ${P}`);
})().catch(e => { console.error('seed failed:', e.message); process.exit(1); });
