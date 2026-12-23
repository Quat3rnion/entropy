// Optional panel sign-in: role hints, the sign-in gate, and form checks.

export const ROLE_ORDER = ['viewer', 'operator', 'admin', 'owner'];

// The controller sends these hints in the router's match order. Find the
// first match: a literal path can take precedence over a template.
function segments(path) {
  let p = String(path ?? '').split('?')[0].replace(/^\/+|\/+$/g, '');
  if (p.startsWith('api/')) p = p.slice(4);
  return p.split('/');
}

export function needOf(auth, method, path, {signedIn = false} = {}) {
  if (!auth?.required && !signedIn) return '';
  const parts = segments(path);
  const hint = auth?.route_hints?.find(row => {
    if (row.method !== String(method ?? 'GET').toUpperCase()) return false;
    const template = segments(row.path);
    return template.length === parts.length && template.every((part, i) => part.startsWith('{') || part === parts[i]);
  });
  return hint?.allowed ? '' : (hint?.required ?? 'unknown');
}
// What blocks an action, by the controller's rule (server.rs authorize_route): with sign-in off, an ordinary route is open to everyone,
// and a route marked signed_in still needs a session and the role. Returns '', 'sign-in', a role name, or 'unknown'.
export function blockOf(auth, method, path, {signedIn = false} = {}) {
  if (!auth?.required && !signedIn) return '';
  if (!auth?.principal) return 'sign-in';
  return needOf(auth, method, path, {signedIn});
}
export const needText = need => need === 'unknown' ? 'The controller did not report access for this action.' : need ? `Needs the ${need} role` : '';

// ---- gate state ----
// GET /api/auth/state also returns the signed-in role's ordered route_hints.
export const initialAuth = () => ({status: 'loading', required: false, env_forced: false, has_users: false, principal: null, route_hints: null, expired: false, error: '', absent: false});

export function principalOf(p) {
  if (!p || typeof p !== 'object' || typeof p.name !== 'string' || !p.name) return null;
  return {id: String(p.id ?? ''), name: p.name, role: ROLE_ORDER.includes(p.role) ? p.role : 'viewer'};
}

export function authReduce(s, ev) {
  switch (ev?.type) {
    case 'state': {
      const d = ev.data ?? {};
      return {...s, status: 'ready', required: d.required === true, env_forced: d.env_forced === true, has_users: d.has_users === true, principal: principalOf(d.principal), route_hints: Array.isArray(d.route_hints) ? d.route_hints : null, error: '', absent: false,
        expired: s.expired && d.required === true && !principalOf(d.principal)};
    }
    // The state read failed. 404: an older controller without panel sign-in; anything else: unknown. The app still opens, and the controller still decides.
    case 'error': return {...s, status: 'ready', error: String(ev.message ?? ''), absent: !!ev.absent};
    // Any 401 while the app runs: the session expired or was revoked, and sign-in is on.
    case 'unauthorized': return {...s, status: 'ready', required: true, expired: !!s.principal || s.expired, principal: null, route_hints: null};
    case 'signed-in': return {...s, status: 'ready', principal: principalOf(ev.principal), route_hints: null, has_users: true, expired: false, error: ''};
    case 'signed-out': return {...s, principal: null, route_hints: null, expired: false};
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
// auth.rs check_new_password counts characters, not UTF-16 units. It applies to new passwords only: a stored shorter password still signs in.
export const PASSWORD_MIN = 12;
export const PASSWORD_HINT = `At least ${PASSWORD_MIN} characters.`;
export const shortPassword = password => ([...String(password ?? '')].length < PASSWORD_MIN ? `Use at least ${PASSWORD_MIN} characters for a new password.` : '');
/** A refused sign-in. busy: the controller did not check the password (429 or 503), so the form keeps it for the next try. */
export const signInFailure = e => ({text: e?.status === 401 ? 'The name or the password is wrong.' : String(e?.message ?? ''), busy: e?.status === 429 || e?.status === 503});
export function signInProblem(f) {
  if (!String(f?.name ?? '').trim()) return 'Enter your user name.';
  if (!f?.password) return 'Enter your password.';
  return '';
}
export function setupProblem(f) {
  if (!String(f?.name ?? '').trim()) return 'Enter the owner name.';
  if (!f?.password) return 'Enter a password.';
  if (shortPassword(f.password)) return shortPassword(f.password);
  if (!f.confirm) return 'Repeat the password.';
  if (f.password !== f.confirm) return 'The two passwords differ.';
  return '';
}
export const credentials = f => ({name: String(f.name).trim(), password: f.password});
