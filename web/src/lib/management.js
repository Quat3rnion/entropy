// Pure helpers for the Providers and Extensions pages (M7.8). No network, no DOM.
import {REDACTION_RULES, shortId} from './format.js';
import {errorDetail} from './api.js';

// ---- Providers: credential REFERENCES only ----
// A value that looks like a secret is refused in every reference field, so a pasted key never leaves the browser.
export function looksLikeSecret(text) {
  const s = String(text ?? '');
  if (REDACTION_RULES.some(r => { r.pattern.lastIndex = 0; return r.pattern.test(s); })) return true;
  return /^[A-Za-z0-9+/_-]{32,}={0,2}$/.test(s.trim()) && /\d/.test(s) && /[A-Za-z]/.test(s);
}

// The NAME of an environment variable on the controller host, never its value.
export function envNameProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return 'Enter the name of the environment variable.';
  const upperName = /^[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+$/.test(s); // MY_PROVIDER_KEY: a conventional variable name, whatever its length
  if (REDACTION_RULES.some(r => { r.pattern.lastIndex = 0; return r.pattern.test(s); }) || (!upperName && looksLikeSecret(s))) return 'That looks like a secret value. Enter only the variable NAME, for example MY_PROVIDER_KEY.';
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(s)) return 'A variable name has letters, digits and underscores, and does not start with a digit. Do not enter a value or an equals sign.';
  if (s.length > 128) return 'The name is too long.';
  return '';
}

// An absolute path on the controller host. The page never reads the file; the controller reports only whether it exists.
export function credentialPathProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return 'Enter the path of the credential file on the controller host.';
  if (looksLikeSecret(s)) return 'That looks like a secret value. Enter the path of a file that holds it.';
  if (!s.startsWith('/') && !/^[A-Za-z]:[\\/]/.test(s)) return 'Use an absolute path.';
  if (/[\u0000-\u001f\u007f]/.test(s)) return 'The path has control characters.';
  if (s.split(/[\\/]/).includes('..')) return 'The path must not contain "..".';
  return '';
}

export function endpointProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return 'Enter the provider endpoint URL.';
  let u;
  try { u = new URL(s); } catch { return 'The endpoint is not a valid URL.'; }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') return 'Use an http or https endpoint.';
  if (u.username || u.password) return 'The endpoint must not contain a user name or password. Credentials go in a reference below.';
  if ([...u.searchParams.keys()].some(k => /key|token|secret|passw|auth|credential/i.test(k)) || looksLikeSecret(s)) return 'The endpoint must not carry a credential in its address.';
  return '';
}

// The request body for POST /api/providers. A typed key goes out once as auth.inline.value (the controller encrypts it and never returns it);
// everything else is a reference. PUT /api/providers/:id takes the stored auth object back as the controller returned it (see keepAuth), and also
// accepts a new auth.inline.value to replace a stored key in place without changing the provider id.
export function providerPayload(f) {
  const auth = f.auth === 'inline' ? {type: 'inline', value: f.apiKey} : f.auth === 'env' ? {type: 'env', var: f.envVar.trim()} : f.auth === 'file' ? {type: 'file', path: f.filePath.trim()} : {type: 'none'};
  return {name: f.name.trim(), kind: f.kind, model: f.model.trim(), endpoint: f.endpoint.trim() ? f.endpoint.trim() : null, auth, ...(f.protocol ? {protocol: f.protocol} : {})};
}

// An auth object that PUT may send: references and the encrypted blob the controller handed out. Never a plaintext value.
// The controller keeps both OAuth and legacy Antigravity sign-ins by type.
export const keepAuth = a => (a?.type === 'inline' && a.secret ? {type: 'inline', secret: a.secret} : a?.type === 'oauth' ? {type: 'oauth'} : a?.type === 'antigravity' ? {type: 'antigravity'} : a?.type === 'env' ? {type: 'env', var: a.var} : a?.type === 'file' ? {type: 'file', path: a.path} : {type: 'none'});

export const authRef = auth => (!auth || auth.type === 'none' ? 'none' : auth.type === 'env' ? `env ${auth.var}` : auth.type === 'file' ? `file ${auth.path}` : auth.type === 'inline' ? 'key stored encrypted on the controller (never shown)' : auth.type === 'oauth' ? 'OAuth sign-in (tokens stay on the controller)' : auth.type === 'antigravity' ? 'Google sign-in (Antigravity), stored encrypted on the controller (never shown)' : 'unknown');

export const keyProblem = text => {
  const s = String(text ?? '');
  if (!s.trim()) return 'Enter the API key.';
  if (/[\u0000-\u001f\u007f]/.test(s)) return 'A key has no control characters or line breaks.';
  if (s !== s.trim()) return 'Remove the spaces before and after the key.';
  return '';
};

// ---- Provider presets (GET /api/providers/presets): inert catalog entries, not configured providers ----
export const presetFlow = a => (a === 'local' ? 'local server, no key' : a === 'service_account' ? 'service account' : a?.api_key ? `API key (${a.api_key.header} header)` : a?.oauth_device ? 'OAuth device code' : a?.oauth_pkce ? 'OAuth PKCE' : 'unknown');
export const presetIsOAuth = a => !!(a?.oauth_device || a?.oauth_pkce);
export const presetOptions = list => (Array.isArray(list) ? list : []).map(p => ({value: p.id, label: p.name,
  sub: `${p.kind}${p.base_url ? ' | ' + p.base_url : ' | custom URL'} | ${p.verified ? 'verified' : 'unverified'} | ${presetFlow(p.auth)}`, keywords: `${p.id} ${p.kind} ${p.base_url} ${presetFlow(p.auth)}`}));
// What choosing a preset fills in. It never overwrites a name the operator already typed.
export function presetDefaults(p, current = {}) {
  if (!p) return {};
  const local = p.auth === 'local';
  return {name: current.name?.trim() ? current.name : p.name, kind: local ? 'local' : 'hosted', endpoint: p.base_url || current.endpoint || '',
    auth: presetIsOAuth(p.auth) ? 'none' : local ? 'none' : p.auth === 'service_account' ? 'file' : 'inline'};
}
/** A provider form as the controller stores it. The key, the variable and the path count only for the kind of credential that is selected. */
export const providerNormal = f => ({...f, name: f.name.trim(), model: (f.model ?? '').trim(), endpoint: f.endpoint.trim(), apiKey: f.auth === 'inline' ? f.apiKey : '',
  envVar: f.auth === 'env' ? f.envVar.trim() : '', filePath: f.auth === 'file' ? f.filePath.trim() : ''});
// GET /api/providers/:id/auth -> label and tone. Anything not reported stays "unknown", never "ok".
export function authInfo(s) {
  switch (s?.status) {
    case 'present': return {label: 'credential present', tone: 'ok'};
    case 'not_required': return {label: 'no credential needed', tone: 'info'};
    case 'missing': return {label: `credential missing (${s.source ?? 'reference'})`, tone: 'bad'};
    case 'invalid': return {label: `credential invalid (${s.source ?? 'reference'}${s.reason ? ': ' + s.reason : ''})`, tone: 'bad'};
    case 'sign_in_expired': return {label: 'sign-in expired', tone: 'warn'};
    case 'signed_out': return {label: 'signed out', tone: 'warn'};
    default: return {label: 'not checked', tone: 'unknown'};
  }
}

// POST /api/providers/:id/test answers {ok, auth}. The verdict is derived from the credential state and the enabled flag, so it is right for older
// controllers (ok meant only "enabled") and newer ones (ok means enabled and credential usable).
export function providerTestVerdict(r, enabled) {
  if (!r || typeof r !== 'object') return {tone: 'unknown', text: 'No result.'};
  const a = authInfo(r.auth), usable = r.auth?.status === 'present' || r.auth?.status === 'not_required';
  if (enabled === false) return {tone: 'warn', text: `The provider is disabled. Credential: ${a.label}. Nothing was called.`};
  if (!usable) return {tone: 'bad', text: `The credential check failed: ${a.label}. Nothing was called.`};
  if (!r.ok) return {tone: 'warn', text: `The controller reports this provider as not ready (disabled or unusable). Credential: ${a.label}. Nothing was called.`};
  return {tone: 'ok', text: `Enabled and ${a.label}. This is a configuration check; no request was sent to the model.`};
}

// A controller that sends a real request answers {id, ok, status, auth, models, error}: status is the HTTP status (0 when no request was sent, for example
// because the credential is missing), models what /v1/models listed. An older controller answers {ok, auth} only; that is a configuration check.
export const isLiveTest = r => !!r && typeof r === 'object' && typeof r.status === 'number';
export const modelList = r => (Array.isArray(r?.models) ? r.models.filter(x => typeof x === 'string') : []);
export function testOutcome(r, enabled) {
  if (!isLiveTest(r)) return {live: false, ...providerTestVerdict(r, enabled), status: null, error: '', models: []};
  const a = authInfo(r.auth), models = modelList(r), error = typeof r.error === 'string' ? r.error : '';
  if (enabled === false && r.status === 0) return {live: true, tone: 'warn', text: `The provider is disabled, so no request was sent. Credential: ${a.label}.`, status: 0, error, models};
  if (r.status === 0) return {live: true, tone: 'bad', text: `No request was sent${error ? '' : ' (no reason given)'}. Credential: ${a.label}.`, status: 0, error, models};
  // The HTTP status is detail for the Details disclosure, not part of the sentence.
  if (r.ok) return {live: true, tone: 'ok', text: 'The model-list request succeeded. This does not test chat.', status: r.status, error, models};
  return {live: true, tone: 'bad', text: 'The endpoint answered, but the request failed.', status: r.status, error, models};
}

// ---- Extensions ----
export const scopeKey = s => (s === 'user' || s == null ? 'user' : typeof s === 'string' ? s : s.project ? `project:${s.project}` : 'unknown');
export function scopeLabel(s, projectName = () => '') {
  const k = scopeKey(s);
  if (k === 'user') return 'user';
  if (k.startsWith('project:')) { const id = k.slice(8); return `project ${projectName(id) || shortId(id)}`; }
  return 'scope unknown';
}
export const isInstalled = r => !!r && !!r.installed_at && r.trusted === true;

// Group for the Installed and Catalog tabs. An installed record is trusted and has an install time; the rest is catalog.
export function splitExtensions(list) {
  const rows = Array.isArray(list) ? list : [];
  return {installed: rows.filter(isInstalled), catalog: rows.filter(r => !isInstalled(r))};
}

export function statusInfo(r) {
  switch (r?.status) {
    case 'enabled': return {label: 'enabled', tone: 'ok'};
    case 'disabled': return {label: 'disabled', tone: 'warn'};
    case 'installed': return {label: 'installed, not enabled', tone: 'info'};
    case 'available': return {label: 'available, not installed', tone: 'unknown'};
    case 'failed': return {label: 'failed', tone: 'bad'};
    default: return {label: 'status unknown', tone: 'unknown'};
  }
}

export const trustInfo = r => (isInstalled(r) ? {label: 'trusted', tone: 'ok'} : {label: 'not trusted', tone: 'unknown'});

export const installProblem = (trusted, note) => (!trusted ? 'Tick the trust box to install.' : !String(note ?? '').trim() ? 'Write a note that says why this source is trusted.' : '');

// Body for POST /api/extensions from the form. Secrets are never entered: an MCP entry holds a command or a url and plain arguments.
export function extensionPayload(f, scope) {
  const config = f.kind === 'mcp'
    ? {...(f.transport === 'url' ? {url: f.url.trim()} : {command: f.command.trim()}), ...(f.args.trim() ? {args: f.args.split('\n').map(x => x.trim()).filter(Boolean)} : {})}
    : {instructions: f.instructions};
  return {kind: f.kind, name: f.name.trim(), source: f.source.trim(), scope, config};
}

// Mirrors the controller's config check so an obvious mistake is shown before the request. The controller decides.
export function extensionFormProblem(f) {
  if (!f.name.trim()) return 'Enter a name.';
  if (!f.source.trim()) return 'Enter the source (a repository, package or path).';
  if (f.kind === 'skill') return f.instructions.trim() ? '' : 'A skill needs instructions text.';
  if (f.transport === 'url') {
    if (!f.url.trim()) return 'Enter the server url.';
    try { const u = new URL(f.url.trim()); if (u.username || u.password) return 'The url must not contain a user name or password.'; } catch { return 'The url is not valid.'; }
    return looksLikeSecret(f.url) ? 'The url looks like it carries a secret.' : '';
  }
  const c = f.command.trim();
  if (!c) return 'Enter the command name.';
  if ([...c].some(ch => /\s/.test(ch) || ch.charCodeAt(0) < 32 || '|&;<>()$`\\"\'*!?[]{}~#'.includes(ch))) return 'The command is one program name or path: no spaces or shell characters. Put arguments below.';
  if (f.args.split('\n').some(a => looksLikeSecret(a))) return 'An argument looks like a secret. Secrets stay on the controller host.';
  return '';
}

export function listQuery(kind, scope, project) {
  const q = [`kind=${kind === 'mcp' ? 'mcp' : 'skill'}`];
  if (scope === 'user') q.push('scope=user'); else if (scope === 'project' && project) q.push(`scope=project:${project}`);
  return '/extensions?' + q.join('&');
}

// For an operator the message is the sentence; the path and the status go to a Details disclosure.
// api() errors carry the path and status (err.technical, errorDetail()); the message can still end in " (404)" (see lib/api.js), which is removed here.
// The older "PATH: MESSAGE (STATUS)" shape is still read. Text in another shape (a network failure) is kept as it is.
export function plainError(error) {
  const raw = String(error?.message ?? error ?? '').trim();
  const m = /^(\/[^\s:]*): ([\s\S]*?) \((\d{3})\)$/.exec(raw);
  if (m) return {text: m[2].trim(), detail: `${m[1]} answered HTTP ${m[3]}`, status: Number(m[3])};
  const tail = /^([\s\S]*?) \((\d{3})\)$/.exec(raw);
  const detail = errorDetail(error);
  const status = Number(error?.status) || (tail ? Number(tail[2]) : 0) || Number(/HTTP (\d{3})$/.exec(detail)?.[1] ?? 0);
  return {text: tail ? tail[1].trim() : raw, detail, status};
}

// ---- Add provider picker (M7.40) ----
// One catalog entry as the picker shows it: how it connects and which badges it gets. `setup` says what choosing it opens:
//   signin  the controller can run this OAuth sign-in (the preset has `sign_in`)
//   oauth   an OAuth preset that this controller cannot sign in to: only a key or a credential reference is possible
//   key     the provider form with the preset filled in (API key, service account or local server)
// Official means the vendor's own API key or sign-in. A sign-in that borrows a vendor CLI client is unofficial. The catalog's
// own `verified` flag is a separate badge, shown only when it is false.
export function presetEntry(p) {
  const oauth = presetIsOAuth(p?.auth), signIn = oauth && !!p?.sign_in, local = p?.auth === 'local';
  const method = local ? 'Local server' : p?.auth === 'service_account' ? 'Service account' : p?.auth?.api_key ? 'API key' : signIn ? 'Sign in' : oauth ? 'OAuth sign-in' : 'Unknown';
  const badges = [];
  if (signIn && p.sign_in.unofficial) badges.push({text: 'unofficial', tone: 'warn'});
  else if (!local && method !== 'Unknown' && (!oauth || signIn)) badges.push({text: 'official', tone: 'ok'});
  if (oauth && !signIn) badges.push({text: 'no sign-in here', tone: 'unknown'});
  if (p?.verified === false) badges.push({text: 'unverified', tone: 'warn'});
  return {id: p?.id, name: p?.name ?? p?.id, kind: p?.kind ?? '', method, badges, setup: signIn ? 'signin' : oauth ? 'oauth' : 'key',
    keywords: `${p?.id ?? ''} ${p?.name ?? ''} ${p?.kind ?? ''} ${p?.base_url ?? ''} ${method}`.toLowerCase()};
}
export function filterPresets(list, q) {
  const entries = (Array.isArray(list) ? list : []).filter(p => p && typeof p.id === 'string').map(presetEntry);
  const s = String(q ?? '').trim().toLowerCase();
  if (!s) return entries;
  const starts = entries.filter(e => e.name.toLowerCase().startsWith(s));
  return [...starts, ...entries.filter(e => !starts.includes(e) && e.keywords.includes(s))];
}
