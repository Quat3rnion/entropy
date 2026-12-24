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
    // A write without an answer can be complete: its error has unknown = true.
    const unanswered = error => { const e = error instanceof Error ? error : new Error('No answer.'); if (method === 'GET') return e; return Object.assign(new Error(e.message, {cause: e}), {unknown: true, response: e.response}); };
    let response;
    try { response = await request(url, {
      method, credentials, mode: credentials === 'omit' ? 'cors' : 'same-origin',
      redirect:'error', referrerPolicy:'no-referrer', cache:'no-store', signal:AbortSignal.timeout(12000),
      ...(payload && {headers:{'Content-Type':'application/json'}, body:JSON.stringify(payload)})
    }); }
    catch (error) { throw unanswered(error); }
    if (!response.ok) { const error = new Error('Push request failed.'); error.response = response; throw [502, 504, 524].includes(response.status) ? unanswered(error) : error; }
    const result = await response.json().catch(error => { throw unanswered(error); });
    // A confirmed removal always carries {"revoked":true}; any other 200 body fails closed.
    if (method === 'DELETE') requireMatch(result?.revoked === true);
    return method === 'DELETE' ? null : result;
  }
  // A removal repeats only after a crash lost its success flag. The controller then answers 404 and the
  // relay 409 already_revoked; those exact bodies are verified terminal absence, so the tracked removal
  // completes. Any other failure (403 invalid_capability, 5xx, network) stays a failure.
  const gone = async (error, status, code) => {
    const response = error?.response;
    if (response?.status !== status) return false;
    try { return (await response.json())?.error === code; } catch { return false; }
  };
  function controller(row, suffix = '', method = 'GET', payload) {
    requireMatch(row.base === base && validId(row.registration_id));
    return send(`${root}/${row.registration_id}${suffix}`, 'same-origin', method, payload);
  }
  function relay(row, endpoint, payload) {
    requireMatch(trusted(pin) && row.relay_origin === pin);
    return send(`${pin}/v1/${endpoint}`, 'omit', 'POST', payload);
  }
  async function removeController(row) {
    try { return await controller(row, '', 'DELETE'); }
    catch (error) { if (await gone(error, 404, 'Registration not found.')) return null; throw error; }
  }
  async function revokeBinding(row) {
    try { return await relay(row, 'revoke', {binding_id:row.binding_id, capability:row.revoke_capability})
      .then(result => requireMatch(result?.revoked === true)); }
    catch (error) { if (await gone(error, 409, 'already_revoked')) return null; throw error; }
  }
  return {create: () => send(root, 'same-origin', 'POST', {}), controller, relay, removeController, revokeBinding};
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
  const {create, controller, relay, removeController, revokeBinding} = transport(env);
  const queued = async () => (await env.readPending()) ?? [];
  // Each outcome is persisted in its own storage transaction: a retry runs only the operations still outstanding.
  async function mark(entry, field) {
    entry[field] = true;
    await env.markPending(entry, field);
  }
  async function finish(entry) {
    // Both remotes are attempted independently: a failed or timed-out controller call must not skip the revoke.
    const attempts = [entry.controller_done ? null : removeController(entry), entry.binding_id && !entry.relay_done ? revokeBinding(entry) : null];
    const results = await Promise.allSettled(attempts.map(a => a ?? Promise.resolve(null)));
    const marks = [];
    if (results[0].status === 'fulfilled' && attempts[0]) marks.push(mark(entry, 'controller_done'));
    if (results[1].status === 'fulfilled' && attempts[1]) marks.push(mark(entry, 'relay_done'));
    await Promise.allSettled(marks);
    if (entry.controller_done && (!entry.binding_id || entry.relay_done)) { await env.dropPending(entry); return; }
    // Fail closed: report the first failure; the entry stays queued with its confirmed outcomes for a retry.
    const failure = results.find(r => r.status === 'rejected');
    throw failure ? failure.reason : new Error('Push removal incomplete.');
  }
  async function retryPending() {
    for (const kept of await queued()) await finish(kept);
  }
  return {
    retryPending,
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
        await Promise.allSettled([removeController(row), ...(row.binding_id ? [revokeBinding(row)] : [])]);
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
      if (!row) return retryPending();
      await env.deactivate(row); // one transaction: queue the cleanup and clear the local record together
      await finish(row);
    },
    // Boolean only: the panel offers a retry without disclosing installation details.
    async pending() { return (await queued()).length > 0; }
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
