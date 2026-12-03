// Optional panel sign-in (M7.30). Pure helpers: the role table, the sign-in gate and the form checks. No network, no DOM.
// The controller (f64de38) decides every request; this file only mirrors its table so the page can disable what a role cannot use.

export const ROLE_ORDER = ['viewer', 'operator', 'admin', 'owner'];
export const rank = role => ROLE_ORDER.indexOf(role);

// Areas that need the admin role for a write (crates/harness/src/server.rs, minimum_role).
export const ADMIN_AREAS = ['providers', 'permissions', 'plugins', 'mcp', 'extensions', 'registry', 'skills', 'schedules', 'model-routes', 'concurrency', 'lsp', 'agents', 'otlp', 'maintenance', 'settings', 'sections', 'pricing', 'workstations'];

// The path may be '/api/providers/x', '/providers/x?y=1' or a bare area such as 'providers'.
function segments(path) {
  let p = String(path ?? '').split('?')[0].replace(/^\/+/, '');
  if (p.startsWith('api/')) p = p.slice(4); else if (p === 'api') p = '';
  return p.split('/').filter(Boolean);
}

// Least role a request needs when sign-in is on.
export function minimumRole(method, path) {
  const m = String(method ?? 'GET').toUpperCase(), s = segments(path), area = s[0] ?? '';
  if (area === 'auth') return ['password', 'settings', 'users'].includes(s[1]) ? 'owner' : 'viewer';
  if (area === 'checkpoints' || area === 'messaging') return 'operator';
  if (area === 'projects' && (s[2] === 'skills-hub' || (s[2] === 'profiles' && s[4] === 'user-model'))) return 'operator';
  if (area === 'providers' && ((s[1] === 'oauth' && s[2] !== 'settings')
      || (m === 'PUT' && s[1] === 'oauth' && s[3] === 'claude')
      || (m === 'DELETE' && s[2] === 'oauth'))) return 'operator';
  if (area === 'plugins' && s[2] === 'storage') return 'admin';
  if (area === 'hosts' && s[1] === 'keys') return 'operator';
  if (m === 'GET' && area === 'projects' && s[2] === 'recipes' && s[3] === 'references') return 'operator';
  if (m === 'GET' || m === 'HEAD') return 'viewer';
  if (area === 'permissions' && s[1] === 'approvals') return 'operator';
  if (m === 'PATCH' && area === 'agents' && s[1] === 'phase-models' && s.length === 2) return 'operator';
  if (area === 'projects' && s[2] === 'settings') return 'admin';
  return ADMIN_AREAS.includes(area) ? 'admin' : 'operator';
}

// role: the signed-in role while sign-in is on, or null when roles are not enforced (sign-in off): then everything is allowed.
export function canDo(role, method, path) {
  if (!role) return true;
  const have = rank(role);
  return have >= 0 && have >= rank(minimumRole(method, path));
}
// The role a request needs that `role` lacks, or '' when allowed.
export const needOf = (role, method, path) => (canDo(role, method, path) ? '' : minimumRole(method, path));
export const needText = need => (need ? `Needs the ${need} role` : '');

// ---- gate state ----
// GET /api/auth/state answers {required, env_forced, has_users, principal: {id, name, role} | null}.
export const initialAuth = () => ({status: 'loading', required: false, env_forced: false, has_users: false, principal: null, expired: false, error: '', absent: false});

export function principalOf(p) {
  if (!p || typeof p !== 'object' || typeof p.name !== 'string' || !p.name) return null;
  return {id: String(p.id ?? ''), name: p.name, role: ROLE_ORDER.includes(p.role) ? p.role : 'viewer'};
}

export function authReduce(s, ev) {
  switch (ev?.type) {
    case 'state': {
      const d = ev.data ?? {};
      return {...s, status: 'ready', required: d.required === true, env_forced: d.env_forced === true, has_users: d.has_users === true, principal: principalOf(d.principal), error: '', absent: false,
        expired: s.expired && d.required === true && !principalOf(d.principal)};
    }
    // The state read failed. 404: an older controller without panel sign-in; anything else: unknown. The app still opens, and the controller still decides.
    case 'error': return {...s, status: 'ready', error: String(ev.message ?? ''), absent: !!ev.absent};
    // Any 401 while the app runs: the session expired or was revoked, and sign-in is on.
    case 'unauthorized': return {...s, status: 'ready', required: true, expired: !!s.principal || s.expired, principal: null};
    case 'signed-in': return {...s, status: 'ready', principal: principalOf(ev.principal), has_users: true, expired: false, error: ''};
    case 'signed-out': return {...s, principal: null, expired: false};
    case 'required': return {...s, required: !!ev.required};
    default: return s;
  }
}

// What the page shows: 'loading' until the first state read ends, 'signin' when sign-in is on and nobody is signed in, else 'app'.
export function gateOf(s) {
  if (!s || s.status === 'loading') return 'loading';
  return s.required && !s.principal ? 'signin' : 'app';
}
// The role the page enforces: only while sign-in is on. With sign-in off every action is enabled, whoever is signed in.
export const roleOf = s => (s?.required && s.principal ? s.principal.role : null);

// A 401 from these routes is a wrong password, not an expired session.
export const isSignInRoute = path => /^\/?(api\/)?auth\/(login|setup)(\?|$)/.test(String(path ?? '').replace(/^\//, ''));

// ---- forms ----
export function signInProblem(f) {
  if (!String(f?.name ?? '').trim()) return 'Enter your user name.';
  if (!f?.password) return 'Enter your password.';
  return '';
}
export function setupProblem(f) {
  if (!String(f?.name ?? '').trim()) return 'Enter the owner name.';
  if (!f?.password) return 'Enter a password.';
  if (f.password !== f.confirm) return 'The two passwords differ.';
  return '';
}
export const credentials = f => ({name: String(f.name).trim(), password: f.password});
