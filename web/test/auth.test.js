// Panel sign-in, controller role hints and the 401 handling.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {needOf, needText, authReduce, initialAuth, gateOf, roleOf, principalOf, isSignInRoute, signInProblem, setupProblem, credentials} from '../src/lib/auth.js';
import {api, post, probe, onUnauthorized} from '../src/lib/api.js';

const {roles} = JSON.parse(readFileSync(new URL('../../target/entropy-contracts/controller-route-hints.json', import.meta.url)));

test('first matching route hint agrees with the controller for each role and concrete path', () => {
  for (const [role, {hints, cases}] of Object.entries(roles)) {
    const auth = {required: true, route_hints: hints};
    for (const [method, path, required] of cases) {
      assert.equal(needOf(auth, method, path), required ?? '', `${role} ${method} ${path}`);
      assert.equal(needOf(auth, method.toLowerCase(), path.slice(4) + '?query=1'), required ?? '');
    }
  }
});

test('role hints distinguish sign-in off, missing access information, and provider sign-in', () => {
  assert.equal(needOf({required: false}, 'PUT', '/auth/settings'), '');
  assert.equal(needOf({required: true}, 'PUT', '/auth/settings'), 'unknown');
  assert.equal(needOf({required: false, route_hints: roles.viewer.hints}, 'POST', '/providers/oauth/start', {signedIn: true}), 'operator');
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

const PW = 'twelve chars';
test('forms: sign-in and first owner checks; credentials trim the name only', () => {
  assert.match(signInProblem({name: '', password: 'x'}), /user name/); assert.match(signInProblem({name: 'a', password: ''}), /password/); assert.equal(signInProblem({name: 'a', password: 'x'}), '');
  assert.match(setupProblem({name: 'a', password: PW, confirm: 'y'}), /differ/); assert.equal(setupProblem({name: 'a', password: PW, confirm: PW}), '');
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
    await assert.rejects(post('/providers', {}), e => e.status === 403 && e.message === 'the admin role is required' && e.path === '/providers' && e.technical === '/providers answered HTTP 403' && e.detail.required === 'admin');
    assert.deepEqual(seen, ['/board']);
    const r = await probe('/probe'); assert.equal(r.status, 401); assert.deepEqual(seen, ['/board', '/probe']);
    assert.deepEqual(await api('/ok'), {fine: true});
  } finally { stop(); globalThis.fetch = real; }
  assert.equal(seen.length, 2);
});

test('blockOf follows the controller: sign-in off opens ordinary routes; signed_in routes need a session and the role', async () => {
  const {blockOf} = await import('../src/lib/auth.js');
  const hints = [{method: 'PUT', path: '/api/messaging/{platform}/credentials/{field}', allowed: false, required: 'admin'}, {method: 'PUT', path: '/api/providers/{id}', allowed: true}];
  // Sign-in off, nobody signed in: an ordinary route is open, a signed_in route asks for a sign-in.
  assert.equal(blockOf({required: false}, 'PUT', '/providers/p1'), '');
  assert.equal(blockOf({required: false}, 'PUT', '/messaging/discord/credentials/bot_token', {signedIn: true}), 'sign-in');
  // Sign-in off, an Owner signed in: the role hints decide, not the switch (CC-2).
  const owner = {required: false, principal: {name: 'o', role: 'owner'}, route_hints: [{...hints[0], allowed: true, required: undefined}]};
  assert.equal(blockOf(owner, 'PUT', '/messaging/discord/credentials/bot_token', {signedIn: true}), '');
  const operator = {required: false, principal: {name: 'p', role: 'operator'}, route_hints: hints};
  assert.equal(blockOf(operator, 'PUT', '/messaging/discord/credentials/bot_token', {signedIn: true}), 'admin');
  // Sign-in on: the role hints decide every route.
  assert.equal(blockOf({required: true, principal: {name: 'p', role: 'operator'}, route_hints: hints}, 'PUT', '/providers/p1'), '');
  assert.equal(blockOf({required: true, principal: {name: 'p', role: 'viewer'}, route_hints: [{method: 'PUT', path: '/api/providers/{id}', allowed: false, required: 'admin'}]}, 'PUT', '/providers/p1'), 'admin');
});

test('setup form asks to repeat the password before it reports a mismatch (CC-12)', () => {
  assert.equal(setupProblem({name: 'a', password: PW, confirm: ''}), 'Repeat the password.');
  assert.match(setupProblem({name: 'a', password: PW, confirm: 'y'}), /differ/);
});

test('a new password has at least 12 characters; a sign-in has no minimum', async () => {
  const {passwordProblem} = await import('../src/lib/settings.js');
  const user = password => ({name: 'a', role: 'admin', password, confirm: password});
  assert.match(setupProblem(user('eleven char')), /at least 12 characters/); assert.match(passwordProblem(user('eleven char')), /at least 12 characters/);
  assert.equal(setupProblem(user(PW)), ''); assert.equal(passwordProblem(user(PW)), '');
  // The controller counts characters: six emoji are twelve UTF-16 units, but six characters.
  assert.match(setupProblem(user('\u{1F511}'.repeat(6))), /at least 12/); assert.equal(setupProblem(user('\u{1F511}'.repeat(12))), '');
  assert.equal(signInProblem({name: 'a', password: 'old'}), '');
});

test('a slowed or busy sign-in shows the controller text and is not a wrong password', async () => {
  const {signInFailure} = await import('../src/lib/auth.js');
  assert.deepEqual(signInFailure({status: 429, message: 'Too many sign-in attempts. Try again.'}), {text: 'Too many sign-in attempts. Try again.', busy: true});
  assert.equal(signInFailure({status: 503, message: 'Busy.'}).busy, true);
  assert.deepEqual(signInFailure({status: 401, message: 'invalid (401)'}), {text: 'The name or the password is wrong.', busy: false});
});
