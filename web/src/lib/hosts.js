const label = s => typeof s === 'string' && s.trim() && [...s].length <= 80 && !/[\p{Cc}]/u.test(s);
const name = s => typeof s === 'string' && /^(?!-)[a-z0-9_-]{1,64}$/i.test(s);
const port = n => Number.isInteger(n) && n >= 1 && n <= 65535;
const address = s => typeof s === 'string' && s.length <= 253 &&
  (/^[a-f\d:]+$/i.test(s) && s.includes(':') || s.split('.').every(p => /^(?!-)[a-z\d-]{1,63}(?<!-)$/i.test(p)));
const fail = problem => ({problem, payload: null});
const ok = payload => ({problem: '', payload});

export function hostInput(project, fields, choices) {
  const tags = [...new Set(fields.tags.split(',').map(s => s.trim()).filter(Boolean))];
  if (!project) return fail('Choose a project.');
  if (!label(fields.name)) return fail('Enter a host name.');
  if (!address(fields.address) || !name(fields.user) || !port(fields.port)) return fail('Enter a valid SSH address, user and port.');
  if (!choices.keys.includes(fields.key)) return fail('Choose a registered SSH key.');
  if (tags.length > 12 || tags.some(s => !name(s))) return fail('Enter up to 12 tags, separated by commas.');
  if (fields.hypervisor && (!tags.includes('vm') || !choices.hosts.includes(fields.hypervisor))) {
    return fail('A hypervisor needs a host tagged vm in this project.');
  }
  if (fields.runbooks.some(n => !choices.recipes.includes(n))) return fail('Choose only controller runbooks.');
  if (!Number.isInteger(fields.age) || fields.age < 1 || fields.age > 1440) return fail('Enter a dry-run age from 1 to 1440 minutes.');
  return ok({project_id: project, name: fields.name.trim(), address: fields.address, user: fields.user,
    port: fields.port, tags, key_ref: fields.key, hypervisor_id: fields.hypervisor || null,
    max_dry_run_minutes: fields.age, runbooks: fields.runbooks});
}

export function probeInput(fields) {
  if (!label(fields.name)) return fail('Enter a probe name.');
  if (!Number.isSafeInteger(fields.seconds) || fields.seconds < 1) return fail('Enter a positive interval in seconds.');
  const probe = {type: fields.type};
  if (probe.type === 'tcp' || probe.type === 'http') {
    if (!port(fields.port)) return fail('Enter a valid probe port.');
    probe.port = fields.port;
  }
  if (probe.type === 'http') {
    if (!['http', 'https'].includes(fields.scheme) || !/^\/(?!\/)[\x21-\x7e]{0,511}$/.test(fields.path) || /[#\\?@]/.test(fields.path)) {
      return fail('Enter a path on the selected host, with no query or fragment.');
    }
    probe.scheme = fields.scheme;
    probe.path = fields.path;
  } else if (probe.type === 'systemd') {
    if (!/^[a-z\d][a-z\d_.@-]{0,119}\.service$/i.test(fields.unit)) return fail('Enter a systemd service unit.');
    probe.unit = fields.unit;
  } else if (probe.type === 'container') {
    if (!/^[a-z\d][a-z\d_.-]{0,127}$/i.test(fields.container)) return fail('Enter a valid container name.');
    probe.container = fields.container;
  } else if (probe.type !== 'tcp') return fail('Choose a probe type.');
  return ok({name: fields.name.trim(), kind: {type: 'interval', seconds: fields.seconds}, probe});
}

export function approvalFor(run, now) {
  const dry = run?.dry_run;
  const digest = s => typeof s === 'string' && /^[a-f\d]{64}$/.test(s);
  if (!['awaiting_approval', 'approved'].includes(run?.state) || !(Date.parse(dry?.expires_at) > now) ||
      !digest(dry?.hash) || !digest(dry?.fingerprint)) return null;
  return {hash: dry.hash, fingerprint: dry.fingerprint};
}

export function toneOf(status) {
  if (['healthy', 'passed', 'rolled_back'].includes(status)) return 'ok';
  if (['unhealthy', 'failed', 'rollback_offered', 'rollback_armed', 'rollback_failed', 'unknown'].includes(status)) return 'bad';
  if (['awaiting_approval', 'approved', 'stale', 'untrusted'].includes(status)) return 'warn';
  if (['planning', 'applying', 'rolling_back'].includes(status)) return 'info';
  return 'unknown';
}
