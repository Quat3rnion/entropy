// Never accept a relay URL, request path or message text from a push.
export function trusted(origin) {
  try { return new URL(origin).origin === origin && origin.startsWith('https://'); }
  catch { return false; }
}
const validId = id => typeof id === 'string' && /^[\w-]+$/.test(id);
const live = row => row?.active === true && Number.isSafeInteger(row.expires_at) && row.expires_at > Date.now() / 1000;
const secret = () => btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(32))));
const requireMatch = ok => { if (!ok) throw new Error('Push verification failed.'); };

function transport({base, pin, request}) {
  const root = `${base}/push/registrations`;
  async function send(url, credentials, method, payload) {
    const response = await request(url, {
      method, credentials, mode: credentials === 'omit' ? 'cors' : 'same-origin',
      redirect:'error', referrerPolicy:'no-referrer', cache:'no-store', signal:AbortSignal.timeout(12000),
      ...(payload && {headers:{'Content-Type':'application/json'}, body:JSON.stringify(payload)})
    });
    if (!response.ok) throw new Error('Push request failed.');
    return method === 'DELETE' ? null : response.json();
  }
  return {
    create: () => send(root, 'same-origin', 'POST', {}),
    controller(row, suffix = '', method = 'GET', payload) {
      requireMatch(row.base === base && validId(row.registration_id));
      return send(`${root}/${row.registration_id}${suffix}`, 'same-origin', method, payload);
    },
    relay(row, endpoint, payload) {
      requireMatch(trusted(pin) && row.relay_origin === pin);
      return send(`${pin}/v1/${endpoint}`, 'omit', 'POST', payload);
    }
  };
}

function verify(row, metadata, pin) {
  requireMatch(trusted(pin) && row.relay_origin === pin && metadata.relay_origin === pin &&
    row.registration_id === metadata.registration_id && row.controller_id === metadata.controller_id &&
    live(metadata) && Array.isArray(metadata.muted_projects));
  return metadata;
}

async function prove(env, relay, row, token) {
  const client_nonce = secret(), initiation_secret = secret();
  let stop, timer;
  const challenge = new Promise(resolve => {
    stop = env.listen(data => {
      if (data?.kind === 'challenge' && data.nonce === client_nonce) resolve(data);
    });
    timer = setTimeout(() => resolve(null), env.timeout ?? 60000);
  });
  try {
    const {pending_id} = await relay(row, 'enroll', {
      controller_id:row.controller_id, registration_id:row.registration_id, token, client_nonce, initiation_secret
    });
    const proof = await challenge;
    requireMatch(validId(pending_id) && proof?.pending_id === pending_id && proof.challenge);
    const result = await relay(row, 'enroll/complete', {pending_id, challenge:proof.challenge, initiation_secret});
    requireMatch(result.binding_id === pending_id && result.send_capability && result.revoke_capability);
    return result;
  } finally { clearTimeout(timer); stop(); }
}

export function pushClient(env) {
  const {create, controller, relay} = transport(env);
  async function remove(row) {
    const jobs = [controller(row, '', 'DELETE')];
    if (row.binding_id) jobs.push(relay(row, 'revoke', {binding_id:row.binding_id, capability:row.revoke_capability})
      .then(result => requireMatch(result.revoked === true)));
    const results = await Promise.allSettled(jobs);
    requireMatch(results.every(r => r.status === 'fulfilled'));
  }
  return {
    async enable() {
      requireMatch(trusted(env.pin) && !await env.read());
      const {controller_id, registration_id, relay_origin, active} = await create();
      const row = {controller_id, registration_id, relay_origin, base:env.base, sender:env.sender};
      requireMatch(validId(controller_id) && validId(registration_id) && active === false);
      try {
        requireMatch(row.relay_origin === env.pin);
        const token = await env.token();
        requireMatch(!!token);
        const {binding_id, revoke_capability, send_capability, expires_at} = await prove(env, relay, row, token);
        Object.assign(row, {binding_id, revoke_capability});
        requireMatch(live({active:true, expires_at}));
        const result = await controller(row, '/binding', 'PUT', {send_capability, expires_at});
        const confirmed = verify(row, result, env.pin);
        await env.write({...row, active:true, expires_at:Math.min(expires_at, result.expires_at)});
        return confirmed;
      } catch (error) {
        await remove(row).catch(() => {});
        throw error;
      }
    },
    async status() {
      const row = await env.read();
      if (!row) return null;
      requireMatch(live(row) && row.sender === env.sender);
      return verify(row, await controller(row), env.pin);
    },
    async mute(muted_projects) {
      const row = await env.read();
      requireMatch(live(row) && row.sender === env.sender && row.relay_origin === env.pin);
      return verify(row, await controller(row, '/mutes', 'PUT', {muted_projects}), env.pin);
    },
    async disable() {
      const row = await env.read();
      if (!row) return;
      await env.write(null);
      await remove(row);
    }
  };
}

export async function receivePush(env, message) {
  if (!env.sender || message?.from !== env.sender || message.notification ||
      message.data?.kind !== 'wake' || !validId(message.data.binding_id) || !trusted(env.pin)) return false;
  const row = await env.read();
  if (!live(row) || row.sender !== env.sender || row.base !== env.base || row.relay_origin !== env.pin ||
      row.binding_id !== message.data.binding_id) return false;
  const {controller} = transport(env);
  verify(row, await controller(row), env.pin);
  const notices = await controller(row, '/notifications');
  if (!Array.isArray(notices) || !notices.some(n => n?.id && n.read === false)) return false;
  const current = await env.read();
  return live(current) && current.binding_id === row.binding_id;
}
