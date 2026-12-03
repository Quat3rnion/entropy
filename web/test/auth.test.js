// M7.30: the role table (mirrors minimum_role in crates/harness/src/server.rs at f64de38), the sign-in gate reducer and the 401 handling.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {canDo, minimumRole, needOf, needText, authReduce, initialAuth, gateOf, roleOf, principalOf, isSignInRoute, signInProblem, setupProblem, credentials, ADMIN_AREAS} from '../src/lib/auth.js';
import {api, post, probe, onUnauthorized} from '../src/lib/api.js';

// [method, path, least role] straight from the backend table.
const TABLE = [
  ['GET', '/api/board?project=p', 'viewer'], ['GET', '/api/providers', 'viewer'], ['HEAD', '/api/health', 'viewer'], ['GET', '/api/schedules', 'viewer'],
  ['GET', '/api/auth/state', 'viewer'], ['POST', '/api/auth/login', 'viewer'], ['POST', '/api/auth/logout', 'viewer'], ['POST', '/api/auth/setup', 'viewer'],
  ['POST', '/api/auth/password', 'owner'], ['PUT', '/api/auth/settings', 'owner'], ['GET', '/api/auth/users', 'owner'], ['DELETE', '/api/auth/users/ana', 'owner'],
  ['POST', '/api/cards', 'operator'], ['POST', '/api/cards/c1/complete', 'operator'], ['POST', '/api/chat', 'operator'], ['POST', '/api/chat/stream', 'operator'],
  ['POST', '/api/runs/r1/stop', 'operator'], ['DELETE', '/api/queue/q1', 'operator'], ['POST', '/api/projects', 'operator'], ['PUT', '/api/projects/p/settings', 'admin'],
  ['PATCH', '/api/projects/p/settings', 'admin'], ['GET', '/api/cards/c1/review/comments', 'viewer'],
  ['POST', '/api/cards/c1/review/approve', 'operator'], ['PATCH', '/api/cards/c1/review/comments/a', 'operator'],
  ['POST', '/api/permissions/approvals/a1/approve', 'operator'], ['PUT', '/api/permissions/policy', 'admin'],
  ['POST', '/api/providers/oauth/start', 'operator'], ['GET', '/api/providers/oauth/attempts/a', 'operator'],
  ['POST', '/api/providers/oauth/attempts/a/paste', 'operator'], ['PUT', '/api/providers/oauth/apps/entra', 'operator'],
  ['PUT', '/api/providers/oauth/settings/claude', 'operator'], ['DELETE', '/api/providers/p/oauth', 'operator'],
  ...ADMIN_AREAS.map(a => ['POST', `/api/${a}`, 'admin']), ['DELETE', '/api/providers/x', 'admin'], ['PUT', '/api/lsp/rust', 'admin'], ['PUT', '/api/model-routes/r', 'admin']
];

test('minimumRole mirrors the controller table for /api paths, short paths and bare areas', () => {
  for (const [m, p, role] of TABLE) {
    assert.equal(minimumRole(m, p), role, `${m} ${p}`);
    assert.equal(minimumRole(m, p.replace(/^\/api/, '')), role, `${m} ${p} without /api`);
  }
  assert.equal(minimumRole('post', 'providers'), 'admin');
  assert.equal(minimumRole('POST', 'cards'), 'operator');
  assert.equal(minimumRole(undefined, '/providers'), 'viewer');
  assert.equal(ADMIN_AREAS.length, 18);
});

test('canDo: each role against every row; no role (sign-in off) allows everything; an unknown role allows nothing above viewer', () => {
  const ranks = {viewer: 0, operator: 1, admin: 2, owner: 3};
  for (const role of Object.keys(ranks)) for (const [m, p, least] of TABLE) assert.equal(canDo(role, m, p), ranks[role] >= ranks[least], `${role} ${m} ${p}`);
  for (const [m, p] of TABLE) { assert.equal(canDo(null, m, p), true); assert.equal(canDo(undefined, m, p), true); assert.equal(canDo('', m, p), true); }
  assert.equal(canDo('guest', 'GET', '/board'), false);
  assert.equal(needOf('viewer', 'POST', '/providers'), 'admin');
  assert.equal(needOf('admin', 'POST', '/providers'), '');
  assert.equal(needOf(null, 'PUT', '/auth/settings'), '');
  assert.equal(needText('admin'), 'Needs the admin role');
  assert.equal(needText(''), '');
});

test('gate: loading first; sign-in off opens the app; sign-in on without a principal shows the sign-in screen', () => {
  let s = initialAuth();
  assert.equal(gateOf(s), 'loading');
  s = authReduce(s, {type: 'state', data: {required: false, env_forced: false, has_users: false, principal: null}});
  assert.equal(gateOf(s), 'app'); assert.equal(roleOf(s), null);
  s = authReduce(s, {type: 'state', data: {required: true, env_forced: true, has_users: true, principal: null}});
  assert.equal(gateOf(s), 'signin'); assert.equal(s.env_forced, true); assert.equal(s.expired, false);
  s = authReduce(s, {type: 'signed-in', principal: {id: 'p1', name: 'ana', role: 'viewer'}});
  assert.equal(gateOf(s), 'app'); assert.equal(roleOf(s), 'viewer');
});

test('gate: a signed-in user with sign-in off has no enforced role', () => {
  const s = authReduce(initialAuth(), {type: 'state', data: {required: false, has_users: true, principal: {id: 'o', name: 'own', role: 'owner'}}});
  assert.equal(gateOf(s), 'app'); assert.equal(s.principal.name, 'own'); assert.equal(roleOf(s), null);
});

test('gate: a 401 while the app runs returns to sign-in and marks the session expired; a fresh state keeps that until sign-in', () => {
  let s = authReduce(initialAuth(), {type: 'state', data: {required: true, has_users: true, principal: {id: 'a', name: 'ana', role: 'admin'}}});
  s = authReduce(s, {type: 'unauthorized'});
  assert.equal(gateOf(s), 'signin'); assert.equal(s.expired, true); assert.equal(s.principal, null);
  s = authReduce(s, {type: 'state', data: {required: true, has_users: true, principal: null}});
  assert.equal(s.expired, true);
  s = authReduce(s, {type: 'signed-in', principal: {id: 'a', name: 'ana', role: 'admin'}});
  assert.equal(s.expired, false); assert.equal(gateOf(s), 'app');
  // A 401 with nobody signed in (sign-in turned on elsewhere) is not an expiry.
  const t = authReduce(authReduce(initialAuth(), {type: 'state', data: {required: false}}), {type: 'unauthorized'});
  assert.equal(gateOf(t), 'signin'); assert.equal(t.expired, false);
});

test('gate: a failed state read opens the app and keeps the error; 404 marks an older controller', () => {
  const s = authReduce(initialAuth(), {type: 'error', message: '/auth/state: not found (404)', absent: true});
  assert.equal(gateOf(s), 'app'); assert.equal(s.absent, true);
  const u = authReduce(initialAuth(), {type: 'error', message: 'timeout'});
  assert.equal(gateOf(u), 'app'); assert.equal(u.absent, false); assert.equal(u.error, 'timeout');
});

test('gate: sign-out and the switch', () => {
  let s = authReduce(initialAuth(), {type: 'state', data: {required: false, has_users: true, principal: {name: 'o', role: 'owner'}}});
  s = authReduce(s, {type: 'required', required: true}); assert.equal(roleOf(s), 'owner');
  s = authReduce(s, {type: 'signed-out'}); assert.equal(gateOf(s), 'signin');
  assert.equal(authReduce(s, {type: 'nope'}), s);
});

test('principalOf accepts only a named principal and keeps the role in the known set', () => {
  assert.equal(principalOf(null), null); assert.equal(principalOf({}), null); assert.equal(principalOf({name: ''}), null);
  assert.deepEqual(principalOf({id: 7, name: 'x', role: 'admin', extra: 1}), {id: '7', name: 'x', role: 'admin'});
  assert.equal(principalOf({name: 'x', role: 'root'}).role, 'viewer');
});

test('forms: sign-in and first owner checks; credentials trim the name only', () => {
  assert.match(signInProblem({name: '', password: 'x'}), /user name/); assert.match(signInProblem({name: 'a', password: ''}), /password/); assert.equal(signInProblem({name: 'a', password: 'x'}), '');
  assert.match(setupProblem({name: 'a', password: 'x', confirm: 'y'}), /differ/); assert.equal(setupProblem({name: 'a', password: 'x', confirm: 'x'}), '');
  assert.deepEqual(credentials({name: ' ana ', password: ' p '}), {name: 'ana', password: ' p '});
  assert.equal(isSignInRoute('/auth/login'), true); assert.equal(isSignInRoute('/api/auth/setup'), true); assert.equal(isSignInRoute('/auth/logout'), false);
});

test('401 handling: any API 401 notifies the listener, except sign-in and setup; 403 keeps the controller message', async () => {
  const real = globalThis.fetch, seen = [];
  const answers = {'/api/board': [401, {error: 'sign in required'}], '/api/auth/login': [401, {error: 'invalid credentials'}], '/api/auth/setup': [401, {error: 'x'}],
    '/api/providers': [403, {error: 'the admin role is required', required: 'admin', role: 'viewer'}], '/api/probe': [401, {error: 'sign in required'}], '/api/ok': [200, {fine: true}]};
  globalThis.fetch = async url => { const [status, body] = answers[url] ?? [404, {}]; return new Response(JSON.stringify(body), {status, headers: {'Content-Type': 'application/json'}}); };
  const stop = onUnauthorized(path => seen.push(path));
  try {
    await assert.rejects(api('/board'), e => e.status === 401 && /sign in required \(401\)/.test(e.message));
    assert.deepEqual(seen, ['/board']);
    await assert.rejects(post('/auth/login', {name: 'a', password: 'b'}), e => e.status === 401 && /invalid credentials/.test(e.message));
    await assert.rejects(post('/auth/setup', {}), /\(401\)/);
    assert.deepEqual(seen, ['/board'], 'a wrong password is not an expired session');
    await assert.rejects(post('/providers', {}), e => e.status === 403 && e.message === '/providers: the admin role is required (403)' && e.detail.required === 'admin');
    assert.deepEqual(seen, ['/board']);
    const r = await probe('/probe'); assert.equal(r.status, 401); assert.deepEqual(seen, ['/board', '/probe']);
    assert.deepEqual(await api('/ok'), {fine: true});
  } finally { stop(); globalThis.fetch = real; }
  assert.equal(seen.length, 2);
});
