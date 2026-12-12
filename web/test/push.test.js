import test from 'node:test';
import assert from 'node:assert/strict';
import {pushClient, receivePush} from '../src/lib/push.js';

const pin = 'https://relay.invalid';
const base = 'https://panel.invalid/team/api';
const path = `${base}/push/registrations`;
const meta = {controller_id:'controller', registration_id:'reg', relay_origin:pin, active:false, muted_projects:[], expires_at:4102444800};
const issued = {binding_id:'pending', send_capability:'send', revoke_capability:'remove', expires_at:meta.expires_at};
function fixture(options = {}) {
  const calls = [];
  let local, pending = [], listener;
  // The real controller 404s a repeated DELETE and the relay 409s a repeated revoke; repeat both honestly.
  const deleted = new Set(), revoked = new Set();
  const sameIds = (a, b) => a?.registration_id === b.registration_id && a?.binding_id === b.binding_id;
  const env = {
    base, pin, sender:'123', read: async () => local, write: async value => { local = value; },
    readPending: async () => pending,
    markPending: async (entry, field) => { pending = pending.map(x => sameIds(x, entry) ? {...x, [field]: true} : x); },
    dropPending: async entry => { pending = pending.filter(x => !sameIds(x, entry)); },
    deactivate: async row => {
      pending = [...pending.filter(x => !sameIds(x, row)), row];
      if (!local || sameIds(local, row)) local = null;
    },
    listen(fn) { listener = fn; return () => { listener = null; }; },
    async token() { calls.push('token'); return 'instance'; },
    async request(url, init) {
      const body = init.body && JSON.parse(init.body);
      calls.push({url, ...init, body});
      if (url === path) return Response.json({...meta, ...options.metadata});
      if (url === pin + '/v1/enroll') {
        listener({kind:'challenge', pending_id:'pending', nonce:body.client_nonce, challenge:'proof', ...options.proof});
        return Response.json({pending_id:'pending'});
      }
      if (url === pin + '/v1/enroll/complete') return Response.json({...issued, ...options.issued});
      if (url === pin + '/v1/revoke') {
        if ((options.revokeFail ?? 0) > 0) { options.revokeFail--; return new Response(null, {status:503}); }
        if ((options.revokeDeny ?? 0) > 0) { options.revokeDeny--; return Response.json({error:'invalid_capability'}, {status:403}); }
        if (revoked.has(body.binding_id)) return Response.json({error:'already_revoked'}, {status:409});
        revoked.add(body.binding_id);
        return Response.json({revoked:true});
      }
      if (url === path + '/reg/notifications') return Response.json([{id:'notice', read:false, body:'private'}]);
      if (init.method === 'DELETE') {
        if ((options.deleteFail ?? 0) > 0) { options.deleteFail--; return new Response(null, {status:502}); }
        if ((options.deleteFalse ?? 0) > 0) { options.deleteFalse--; return Response.json({revoked:false}); }
        const id = url.slice(path.length + 1);
        if (deleted.has(id)) return Response.json({error:'Registration not found.'}, {status:404});
        deleted.add(id);
        return Response.json({revoked:true});
      }
      return Response.json({...meta, active:true, muted_projects:body?.muted_projects ?? []});
    },
    ...options
  };
  return {env, calls, client:pushClient(env)};
}

test('an absent, insecure or mismatched pinned origin never gets an installation token', async () => {
  for (const config of [{pin:''}, {pin:'http://relay.invalid'}, {metadata:{relay_origin:pin+'.evil'}}]) {
    const {client,calls} = fixture(config);
    await assert.rejects(client.enable());
    assert.ok(calls.every(call => call.url?.startsWith(path)));
  }
});

test('a challenge may precede the enroll reply; only the controller gets the send capability', async () => {
  const {client, calls, env} = fixture();
  const active = await client.enable();
  assert.equal(active.active, true);
  assert.equal(active.revoke_capability, undefined);
  const [, , enroll, complete, binding] = calls;
  assert.equal(enroll.body.token, 'instance');
  assert.notEqual(enroll.body.client_nonce, enroll.body.initiation_secret);
  assert.deepEqual(complete.body, {pending_id:'pending', challenge:'proof', initiation_secret:enroll.body.initiation_secret});
  assert.deepEqual(binding.body, {send_capability:'send', expires_at:meta.expires_at});
  assert.equal(binding.credentials, 'same-origin');
  assert.equal((await env.read()).send_capability, undefined);
  assert.deepEqual((await client.mute(['project'])).muted_projects, ['project']);
  assert.equal(calls.at(-1).url, path + '/reg/mutes');
  await client.disable();
  assert.equal(await env.read(), null);
  assert.ok(calls.some(c => c.method === 'DELETE' && c.url === path + '/reg'));
  const remote = calls.filter(c => c.url?.startsWith(pin));
  assert.deepEqual(remote.at(-1).body, {binding_id:'pending', capability:'remove'});
  for (const req of remote) {
    assert.equal(req.credentials, 'omit');
    assert.equal(req.referrerPolicy, 'no-referrer');
    assert.equal(req.redirect, 'error');
    assert.deepEqual(req.headers, {'Content-Type':'application/json'});
  }
});

test('a wrong nonce or pending ID cannot complete enrollment', async () => {
  for (const proof of [{nonce:'other'}, {pending_id:'other'}]) {
    const {client, calls} = fixture({proof, timeout:10});
    await assert.rejects(client.enable());
    assert.ok(!calls.some(c => c.url?.endsWith('/complete')));
  }
});

test('only this installation and Firebase sender can wake the scoped inbox', async () => {
  const {client, env, calls} = fixture();
  await client.enable();
  calls.length = 0;
  const wake = {from:'123', data:{kind:'wake', binding_id:'pending'}};
  for (const event of [{...wake, from:'456'}, {...wake, data:{kind:'wake',binding_id:'other'}}, {...wake, notification:{title:'spoof'}}]) {
    assert.equal(await receivePush(env,event), false);
  }
  assert.equal(await receivePush({...env,pin:''},wake), false);
  assert.equal(await receivePush({...env,base:base+'2'},wake), false);
  assert.equal(calls.length, 0);
  assert.equal(await receivePush(env,wake), true);
  assert.deepEqual(calls.map(r => r.url), [path+'/reg', path+'/reg/notifications']);
  assert.ok(calls.every(r => r.method === 'GET' && r.credentials === 'same-origin'));
  const changed = {...env, request:async () => Response.json({...meta,active:true,controller_id:'other'})};
  await assert.rejects(receivePush(changed,wake));
  await client.disable();
  assert.equal(await receivePush(env,wake), false);
});

test('a stale Firebase configuration or expired relay binding is not active', async () => {
  const {client,env} = fixture();
  await client.enable();
  await assert.rejects(pushClient({...env, sender:'other'}).status());
  const other = fixture({issued:{expires_at:1}});
  await client.disable();
  await assert.rejects(other.client.enable());
});

test('an offline disable fails closed, retains the scoped cleanup and retries only outstanding operations', async () => {
  const {client, env, calls} = fixture({revokeFail:1});
  await client.enable();
  calls.length = 0;
  await assert.rejects(client.disable(), 'a partial remote answer must not report success');
  assert.equal(await env.read(), null, 'the local record must go at once');
  const kept = await env.readPending();
  assert.equal(kept.length, 1, 'the cleanup must be retained for a later retry');
  assert.equal(kept[0].binding_id, 'pending');
  assert.equal(kept[0].controller_done, true, 'the confirmed controller removal must be tracked independently');
  // Reload: a fresh client over the same storage retries only the outstanding relay operation.
  const reloaded = pushClient(env);
  assert.equal(await reloaded.pending(), true, 'pending cleanup is a boolean, never installation details');
  await reloaded.disable();
  assert.equal((await env.readPending()).length, 0, 'the pending cleanup clears only after every remote confirms');
  const deletes = calls.filter(c => c.method === 'DELETE');
  assert.equal(deletes.length, 1, 'a confirmed controller removal must not be repeated');
  const revoked = calls.filter(c => c.url === pin + '/v1/revoke');
  assert.equal(revoked.length, 2, 'the retry must contact the relay again');
  for (const req of revoked) {
    assert.equal(req.credentials, 'omit', 'controller auth must not go to the relay');
    assert.deepEqual(req.body, {binding_id:'pending', capability:'remove'});
  }
  assert.equal(await reloaded.status(), null, 'a disabled installation must not reactivate');
  assert.equal(await receivePush(env, {from:'123', data:{kind:'wake', binding_id:'pending'}}), false);
});

test('a repeated controller DELETE whose success flag was lost is verified terminal absence', async () => {
  const {client, env, calls} = fixture({revokeFail:1});
  await client.enable();
  await assert.rejects(client.disable()); // DELETE 200 (flag kept), revoke 503
  const kept = await env.readPending();
  kept[0].controller_done = false; // crash window: the persisted flag is lost
  calls.length = 0;
  await pushClient(env).disable(); // the repeated DELETE answers 404 Registration not found.
  assert.equal((await env.readPending()).length, 0, 'the exact 404 body completes the tracked removal');
  assert.equal(calls.filter(c => c.method === 'DELETE').length, 1);
  assert.ok(calls.some(c => c.url === pin + '/v1/revoke'), 'the outstanding revoke still runs');
});

test('a repeated relay revoke is the verified already_revoked terminal state', async () => {
  const {client, env, calls} = fixture({deleteFail:1});
  await client.enable();
  await assert.rejects(client.disable()); // DELETE 502: nothing tracked, the relay untouched
  // The relay revoked the binding out of band (a prior attempt got there), and this client lost its flag.
  await env.request(pin + '/v1/revoke', {method:'POST', body:JSON.stringify({binding_id:'pending', capability:'remove'})});
  const kept = await env.readPending();
  kept[0].relay_done = false;
  const mark = calls.length;
  await pushClient(env).disable(); // the repeated revoke answers 409 already_revoked
  assert.equal((await env.readPending()).length, 0, 'the exact 409 body completes the tracked removal');
  assert.equal(calls.slice(mark).filter(c => c.url === pin + '/v1/revoke').length, 1, 'the repeat was accepted exactly once, not retried forever');
});

test('a false DELETE body is not a confirmed removal and the relay outcome still persists', async () => {
  const {client, env, calls} = fixture({deleteFalse:1});
  await client.enable();
  await assert.rejects(client.disable(), 'a 200 {revoked:false} body must not confirm the removal');
  const kept = await env.readPending();
  assert.equal(kept.length, 1);
  assert.equal(kept[0].controller_done, undefined, 'the false body must not mark the controller removal');
  assert.equal(kept[0].relay_done, true, 'the reachable relay outcome persists even when the controller call fails');
  const mark = calls.length;
  await pushClient(env).disable(); // the DELETE now succeeds; the confirmed revoke is not repeated
  assert.equal((await env.readPending()).length, 0);
  assert.equal(calls.slice(mark).filter(c => c.method === 'DELETE').length, 1, 'the retry runs the outstanding controller call');
  assert.equal(calls.slice(mark).filter(c => c.url === pin + '/v1/revoke').length, 0, 'a persisted relay outcome must not be repeated');
});

test('an offline controller with a reachable relay still revokes, and the retry runs only the outstanding call', async () => {
  const {client, env, calls} = fixture({deleteFail:1});
  await client.enable();
  await assert.rejects(client.disable()); // controller 502; the reachable relay must still revoke
  const kept = await env.readPending();
  assert.equal(kept[0].controller_done, undefined);
  assert.equal(kept[0].relay_done, true, 'the reachable relay outcome persists independently of the controller failure');
  assert.equal(calls.filter(c => c.url === pin + '/v1/revoke').length, 1);
  const mark = calls.length;
  await pushClient(env).disable();
  assert.equal((await env.readPending()).length, 0);
  assert.equal(calls.slice(mark).filter(c => c.method === 'DELETE').length, 1, 'the retry runs the outstanding controller call');
  assert.equal(calls.slice(mark).filter(c => c.url === pin + '/v1/revoke').length, 0, 'a confirmed revoke is not repeated');
});

test('deactivate leaves a primary that another installation replaced', async () => {
  const {client, env} = fixture();
  await client.enable();
  const row = await env.read();
  await env.write({...row, registration_id:'replaced'});
  await env.deactivate(row);
  assert.equal((await env.read()).registration_id, 'replaced', 'a replaced primary must survive');
  assert.equal((await env.readPending()).length, 1, 'the queued cleanup is kept');
});

test('a non-terminal relay refusal keeps the cleanup pending', async () => {
  const {client, env} = fixture({revokeDeny:1});
  await client.enable();
  await assert.rejects(client.disable(), 'invalid_capability is not a confirmed removal');
  assert.equal((await env.readPending()).length, 1, 'a 403 must not complete the cleanup');
  assert.equal(await client.pending(), true);
  await pushClient(env).disable(); // the knob is spent: the revoke now succeeds
  assert.equal((await env.readPending()).length, 0);
});

test('a retained cleanup never blocks or leaks into another installation', async () => {
  const {client, env} = fixture({revokeFail:1});
  await client.enable();
  await assert.rejects(client.disable());
  assert.equal(await client.pending(), true, 'pending cleanup is a boolean and hides installation details');
  assert.equal(await client.status(), null, 'a pending cleanup is not an installation');
  const next = pushClient(env);
  const active = await next.enable();
  assert.equal(active.active, true, 'a pending cleanup must not block another account from enrolling');
  assert.equal((await next.status()).active, true);
  assert.equal((await env.readPending()).length, 1, 'the other account must not consume or see this cleanup');
  const replacement = {...await env.read(), registration_id:'new-reg', binding_id:'new-binding'};
  await env.write(replacement);
  await client.retryPending();
  assert.deepEqual(await env.read(), replacement, 'a stale retry must not disable the replacement');
  assert.equal((await env.readPending()).length, 0);
});
