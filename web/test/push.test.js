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
  let local, listener;
  const env = {
    base, pin, sender:'123', read: async () => local, write: async value => { local = value; },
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
      if (url === pin + '/v1/revoke') return Response.json({revoked:true});
      if (url === path + '/reg/notifications') return Response.json([{id:'notice', read:false, body:'private'}]);
      if (init.method === 'DELETE') return Response.json({});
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
