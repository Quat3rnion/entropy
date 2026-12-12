// GitLab forge helpers (M7.17). Pure functions: no fetch, no DOM. The controller owns every GitLab call; this page only reads its answers.
// Query values go out RAW: the controller does not percent-decode query strings, so only values made of safe characters are sent.
import {envNameProblem} from './management.js';
import {REDACTION_RULES} from './format.js';

const connectedNames = new Map([['forgejo', 'Forgejo'], ['gitea', 'Gitea'], ['codeberg', 'Codeberg']]);
export const connectedName = id => connectedNames.get(id) ?? '';
export const sameRepository = (reply, key) => typeof key === 'string' && key.length > 0 && reply?.repository_key === key;
// Only present and echo an HTTPS origin, never a URL with a path, query or credentials.
export function credentialOrigin(value) {
  try { const u = new URL(value); return u.protocol === 'https:' && u.origin === value; } catch { return false; }
}
export function linkProvider(link) {
  if (link.gitlab_project?.startsWith('upstream:github:')) return 'GitHub';
  if (link.gitlab_project?.startsWith('upstream:gitlab:')) return 'GitLab';
  return connectedName(link.forge) || (link.web_url?.startsWith('https://github.com/') ? 'GitHub' : 'GitLab');
}

export const KINDS = [{value: 'issue', label: 'Issue'}, {value: 'merge_request', label: 'Merge request'}];
export const ISSUE_STATES = ['opened', 'closed', 'all'];
export const MR_STATES = ['opened', 'merged', 'closed', 'all'];
export const kindLabel = k => (k === 'merge_request' ? 'merge request' : k === 'issue' ? 'issue' : String(k ?? ''));
export const kindShort = k => (k === 'merge_request' ? 'MR' : 'Issue');
// GitLab writes issues as #12 and merge requests as !12.
export const ref = (kind, iid) => `${kind === 'merge_request' ? '!' : '#'}${iid}`;
export const API_ONLY_NOTE = 'Closing, reopening, labelling and merging are not available here: the controller client supports them, but no API route exposes them yet.';
export const IID_NOTE = 'The item number (iid) is taken from the row you choose. It is never typed.';
export const UNTRUSTED_NOTE = 'Titles, descriptions and comments come from GitLab. They are untrusted text: shown as sanitised Markdown, never run.';

// Characters that pass through the controller's query parser unchanged.
export const rawSafe = v => /^[A-Za-z0-9._~@:+-]+$/.test(String(v ?? ''));
const add = (p, k, v) => { if (v !== undefined && v !== null && v !== '') p.push(`${k}=${v}`); };
export function forgeQuery(params) {
  const p = []; for (const [k, v] of Object.entries(params)) add(p, k, v); return p.length ? '?' + p.join('&') : '';
}
// The controller passes a search word on to GitLab. Only the longest safe word is sent; the rest narrows the answer here.
export function projectSearch(text) {
  const words = String(text ?? '').trim().split(/\s+/).filter(Boolean), safe = words.filter(w => /^[A-Za-z0-9._-]+$/.test(w)).sort((a, b) => b.length - a.length);
  return {server: safe[0] ?? '', rest: words.filter(w => w !== safe[0]).map(w => w.toLowerCase()), dropped: words.filter(w => !/^[A-Za-z0-9._-]+$/.test(w))};
}

// ---- settings ----
export const settingsView = s => ({
  gitlab: s?.gitlab_project ? String(s.gitlab_project) : '', tokenVar: s?.token_var ? String(s.token_var) : '', account: s?.account ? String(s.account) : '',
  branch: s?.default_branch ? String(s.default_branch) : '', saved: !!(s?.gitlab_project || s?.token_var || s?.default_branch), at: s?.updated_at ?? null
});
// The last saved account may predate a change in credentials; only show a current test result.
export function connectionState(whoami) {
  if (whoami?.error) return {tone: 'bad', label: 'test failed', text: whoami.error};
  if (whoami?.ok) return {tone: 'ok', label: `connected as ${whoami.username}`, text: whoami.name ? `${whoami.name} (${whoami.username})` : whoami.username};
  return {tone: 'unknown', label: 'not tested', text: ''};
}
export const blankForm = s => { const v = settingsView(s); return {tokenVar: v.tokenVar, gitlab: v.gitlab, branch: v.branch}; };
export function settingsProblem(f) {
  const t = String(f.tokenVar ?? '').trim();
  if (t) { const p = envNameProblem(t); if (p) return p; }
  if (f.gitlab && !rawSafe(f.gitlab)) return 'Choose the GitLab project from the list.';
  if (f.branch && /[\s~^:?*[\\]/.test(f.branch)) return 'Choose the default branch from the list.';
  return '';
}
// PUT replaces all three fields, so the form always sends every one; an empty field is saved as unset.
export const settingsPayload = f => ({gitlab_project: f.gitlab || null, token_var: String(f.tokenVar ?? '').trim() || null, default_branch: f.branch || null});
export const sameSettings = (s, f) => { const v = settingsView(s); return v.tokenVar === String(f.tokenVar ?? '').trim() && v.gitlab === (f.gitlab || '') && v.branch === (f.branch || ''); };

// GitLab's own project records. The id is stored (a number, so it is safe in a URL path); the path is what people read.
export const projectOption = p => ({value: String(p.id), label: p.path_with_namespace || p.name_with_namespace || p.name || `project ${p.id}`, sub: [p.name_with_namespace && p.name_with_namespace !== p.path_with_namespace ? p.name_with_namespace : '', p.default_branch ? `default branch ${p.default_branch}` : ''].filter(Boolean).join(' | ')});
export const branchOption = b => ({value: b.name, label: b.name, sub: [b.default ? 'default' : '', b.protected ? 'protected' : '', b.merged ? 'merged' : ''].filter(Boolean).join(', ')});

// ---- lists ----
export const page = r => ({items: Array.isArray(r?.items) ? r.items : [], next: r?.next ?? null});
export function labelsOf(items) { const s = new Set(); for (const i of items ?? []) for (const l of i.labels ?? []) s.add(String(l)); return [...s].sort((a, b) => a.localeCompare(b)); }
// Labels that cannot be sent raw are listed but not offered as a filter, and the page says why.
export const labelFilterOptions = items => labelsOf(items).filter(rawSafe).map(l => ({value: l, label: l}));
export const unsafeLabels = items => labelsOf(items).filter(l => !rawSafe(l));
export function stateTone(item) {
  const s = item?.merged ? 'merged' : String(item?.state ?? '');
  return s === 'opened' ? 'info' : s === 'merged' ? 'ok' : s === 'closed' ? 'unknown' : s === 'locked' ? 'warn' : 'unknown';
}
export const stateLabel = item => (item?.merged ? 'merged' : String(item?.state ?? 'unknown'));
export function pipelineTone(s) { const v = String(s ?? ''); return v === 'success' ? 'ok' : v === 'failed' ? 'bad' : v === 'running' || v === 'pending' ? 'info' : v === 'canceled' || v === 'skipped' ? 'unknown' : 'unknown'; }
export const pipelineLabel = s => (s ? `pipeline ${s}` : 'no pipeline');
export const mergeLabel = s => (s === 'can_be_merged' ? 'mergeable' : s === 'cannot_be_merged' ? 'cannot be merged' : s ? String(s).replace(/_/g, ' ') : '');
// Links: which remote items are already linked to which cards, by kind, project and iid.
export const linkKey = (kind, gitlab, iid) => `${kind}|${gitlab}|${iid}`;
export function linkIndex(links) { const m = new Map(); for (const l of links ?? []) { const k = linkKey(l.kind, String(l.gitlab_project), l.iid); m.set(k, [...(m.get(k) ?? []), l]); } return m; }
export function linksByCard(links) { const m = new Map(); for (const l of links ?? []) m.set(l.card_id, [...(m.get(l.card_id) ?? []), l]); return m; }
export function linkPayload(kind, gitlab, iid, url) {
  const payload = {kind, gitlab_project: String(gitlab), iid: Number(iid)};
  try {
    const item = new URL(url);
    if (item.protocol === 'https:' && !item.username && !item.password) payload.gitlab_origin = item.origin;
  } catch { /* Older controllers and fixtures can omit an item URL. */ }
  return payload;
}
export const importPayload = (project, kind, gitlab, iid, url) => ({project_id: project, ...linkPayload(kind, gitlab, iid, url)});

// ---- sync ----
// Each row is a refreshed link, with comment_posted when a completion comment went to GitLab and suggest when the remote closed before the card was done.
// Rows are matched to links by card and remote item, not by id: the controller's sync answer carries a newly made id for each refreshed link.
export const syncKey = l => `${l.card_id}|${linkKey(l.kind, String(l.gitlab_project ?? ''), l.iid)}`;
export function syncView(rows) {
  if (!Array.isArray(rows)) return {known: false, rows: [], posted: 0, suggested: 0};
  const list = rows.map(r => ({id: String(r.id ?? ''), key: `${r.card_id}|${linkKey(r.kind, String(r.gitlab_project ?? ''), r.iid)}`, card: String(r.card_id ?? ''), kind: r.kind, iid: r.iid, title: String(r.title ?? ''), state: String(r.state ?? ''), url: String(r.web_url ?? ''), posted: r.comment_posted === true, suggest: typeof r.suggest === 'string' ? r.suggest : ''}));
  return {known: true, rows: list, posted: list.filter(r => r.posted).length, suggested: list.filter(r => r.suggest).length};
}
export const syncText = v => (!v.known ? 'The controller answered the sync with nothing readable.' : !v.rows.length ? 'Sync finished: no links to refresh.' : `Synced ${v.rows.length} ${v.rows.length === 1 ? 'link' : 'links'}: ${v.posted} completion ${v.posted === 1 ? 'comment' : 'comments'} posted, ${v.suggested} ${v.suggested === 1 ? 'suggestion' : 'suggestions'}.`);

// A remote web URL is shown as text. The page opens it only through a plain link with rel=noopener noreferrer, never fetches it.
export const safeUrl = u => (/^https?:\/\/[^\s"'<>]+$/.test(String(u ?? '')) ? String(u) : '');

// The reason the controller gave for a refusal: the `error` field of its body, redacted and short. The request path is never shown.
const REASON_ASSIGNMENT = /\b((?:api[_-]?key|access[_-]?key|token|secret|passw(?:or)?d|authorization|credential|cookie)\w*\s*=\s*)(?:"[^"]*"|'[^']*'|[^\s,;&]+)/gi;
export function controllerReason(e, max = 300) {
  // The general rules also mask "token: <word>", which would turn "no token: set GITLAB_TOKEN" into nonsense. Here a key only masks
  // what follows "=", and the token shapes and Bearer values are always masked.
  let s = String(e?.detail?.error ?? '');
  for (const r of REDACTION_RULES) s = r.id === 'assignment' ? s.replace(REASON_ASSIGNMENT, '$1[redacted]') : s.replace(r.pattern, r.replace);
  s = s.trim();
  return s.length > max ? s.slice(0, max) + '…' : s;
}
