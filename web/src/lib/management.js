// Pure helpers for the Providers and Extensions pages (M7.8). No network, no DOM.
import {REDACTION_RULES, shortId} from './format.js';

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

export function endpointProblem(text, kind) {
  const s = String(text ?? '').trim();
  if (!s) return kind === 'hosted' ? 'A hosted provider needs an endpoint.' : '';
  let u;
  try { u = new URL(s); } catch { return 'The endpoint is not a valid URL.'; }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') return 'Use an http or https endpoint.';
  if (u.username || u.password) return 'The endpoint must not contain a user name or password. Credentials go in a reference below.';
  if ([...u.searchParams.keys()].some(k => /key|token|secret|passw|auth|credential/i.test(k)) || looksLikeSecret(s)) return 'The endpoint must not carry a credential in its address.';
  return '';
}

// The request body for POST and PUT /api/providers. Only references are sent.
export function providerPayload(f) {
  const auth = f.auth === 'env' ? {type: 'env', var: f.envVar.trim()} : f.auth === 'file' ? {type: 'file', path: f.filePath.trim()} : {type: 'none'};
  return {name: f.name.trim(), kind: f.kind, model: f.model.trim(), endpoint: f.endpoint.trim() ? f.endpoint.trim() : null, auth};
}

export const authRef = auth => (!auth || auth.type === 'none' ? 'none' : auth.type === 'env' ? `env ${auth.var}` : auth.type === 'file' ? `file ${auth.path}` : 'unknown');

// GET /api/providers/:id/auth -> label and tone. Anything not reported stays "unknown", never "ok".
export function authInfo(s) {
  switch (s?.status) {
    case 'present': return {label: 'credential present', tone: 'ok'};
    case 'not_required': return {label: 'no credential needed', tone: 'info'};
    case 'missing': return {label: `credential missing (${s.source ?? 'reference'})`, tone: 'bad'};
    case 'invalid': return {label: `credential invalid (${s.source ?? 'reference'}${s.reason ? ': ' + s.reason : ''})`, tone: 'bad'};
    default: return {label: 'not checked', tone: 'unknown'};
  }
}

// POST /api/providers/:id/test answers {ok, auth}. ok only says "enabled", so the verdict also needs the credential state.
export function providerTestVerdict(r) {
  if (!r || typeof r !== 'object') return {tone: 'unknown', text: 'No result.'};
  const a = authInfo(r.auth), usable = r.auth?.status === 'present' || r.auth?.status === 'not_required';
  if (!r.ok) return {tone: 'warn', text: `The provider is disabled. Credential: ${a.label}. Nothing was called.`};
  if (!usable) return {tone: 'bad', text: `Enabled, but the credential check failed: ${a.label}. Nothing was called.`};
  return {tone: 'ok', text: `Enabled and ${a.label}. This is a configuration check; no request was sent to the model.`};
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
