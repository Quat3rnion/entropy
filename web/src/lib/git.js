// Local git views (M7.18). Pure functions: no fetch, no DOM. The controller runs git; this page only reads its answers.
// Query values are percent-encoded; the controller decodes branch, since and path, where a bare + is a space.
import {conflictRows, saveOver} from './editConflict.js';
import {targetLabel} from './phaseModels.js';

export const NO_DIRECTORY = 'the project has no enrolled directory';
export const UNAVAILABLE_NOTE = 'Reset, clean, rebase and force-push are intentionally not available here: they can discard work. Run them in a terminal on the controller host if you must.';
export const FIRST_PARENT_NOTE = 'First parent follows only the main line of the current branch: merged side branches show as one merge commit. Turn it off to see every branch (git log --all).';
export const LIMITS = [20, 40, 100];
export const MAX_LIMIT = 200;

export const rawSafe = v => /^[A-Za-z0-9._~/@:+-]+$/.test(String(v ?? ''));
export const shaSafe = v => /^[0-9a-fA-F]{4,64}$/.test(String(v ?? ''));
// File history is offered for relative paths made of these characters only.
export const pathSafe = v => { const s = String(v ?? ''); return !!s && !s.startsWith('/') && !s.includes('..') && /^[A-Za-z0-9._~/@:+-]+$/.test(s); };
export function gitQuery(params) {
  const p = []; for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== null && v !== '') p.push(`${k}=${encodeURIComponent(v).replaceAll('%2F', '/')}`); return p.length ? '?' + p.join('&') : '';
}
// The project list says whether a directory is enrolled. When it says none, the page does not ask git (every git route would answer 400);
// `undefined` means the list is not loaded, so the page asks the controller.
export const enrolledDirectory = (rows, id) => { const p = (rows ?? []).find(r => r.id === id); return p ? (p.ssh_location?.directory || p.directory || '') : undefined; };
export const isNoDirectory = msg => String(msg ?? '').includes(NO_DIRECTORY);
export const isNotRepo = msg => /not a git repository/.test(String(msg ?? ''));

// Mirrors write::safe_branch in the controller, so a bad name is refused before any request. The controller checks again.
export function branchNameProblem(name) {
  const s = String(name ?? '');
  if (!s.trim()) return 'Enter a branch name.';
  if (s.length > 200) return 'The name is longer than 200 characters.';
  if (s.startsWith('-')) return 'A branch name cannot start with a dash.';
  if (/\s/.test(s)) return 'A branch name cannot contain spaces.';
  if (/[~^:?*[\\;&|$`'"]/.test(s)) return 'A branch name cannot contain ~ ^ : ? * [ \\ ; & | $ ` or quotes.';
  if (s.endsWith('.lock') || s.includes('..') || s.endsWith('/') || s.endsWith('.') || s.includes('//') || s.includes('@{')) return 'That is not a valid git branch name.';
  return '';
}

// ---- status ----
export function statusView(s) {
  if (!s || typeof s !== 'object') return {known: false};
  const dirty = Number(s.dirty_files) || 0, ahead = Number(s.ahead) || 0, behind = Number(s.behind) || 0;
  const branch = String(s.branch ?? ''), detached = /no branch|HEAD \(no branch\)/i.test(branch) || branch === 'HEAD';
  return {known: true, branch, detached, upstream: s.upstream ? String(s.upstream) : '', ahead, behind, dirty, head: String(s.head ?? ''),
    sync: !s.upstream ? 'no upstream' : ahead && behind ? `${ahead} ahead, ${behind} behind` : ahead ? `${ahead} ahead` : behind ? `${behind} behind` : 'up to date',
    syncTone: !s.upstream ? 'unknown' : ahead && behind ? 'warn' : ahead || behind ? 'info' : 'ok', dirtyTone: dirty ? 'warn' : 'ok'};
}

// ---- refs ----
export const refTone = k => (k === 'head' ? 'accent' : k === 'tag' ? 'warn' : k === 'remote' ? 'info' : 'ok');
// The controller marks every ref with a slash as remote, so a local feature/x looks remote. A name that is a local branch is shown as one.
export const refKind = (r, local) => (r.kind === 'remote' && local?.has(r.name) ? 'branch' : r.kind);
export const refLabel = r => (r.kind === 'head' ? `HEAD -> ${r.name}` : r.kind === 'tag' ? `tag ${r.name}` : r.name);

// ---- graph lanes ----
// Lanes from the controller's graph rows (newest first). Each row gets the column of its node and the segments of its cell:
// `top` from the row's top edge to the node level, `bottom` from the node level to the bottom edge. A segment is [fromLane, toLane].
// With firstParent on, only the first parent is followed, so merged side branches do not open lanes that never close.
export function layoutGraph(graph, {firstParent = false, maxLanes = 8} = {}) {
  let lanes = [];
  const rows = [];
  let width = 1, clipped = false;
  for (const g of graph ?? []) {
    const parents = (firstParent ? (g.parents ?? []).slice(0, 1) : (g.parents ?? []));
    let col = lanes.indexOf(g.sha);
    if (col < 0) { col = lanes.indexOf(null); if (col < 0) { col = lanes.length; lanes.push(null); } }
    const before = lanes.slice();
    const top = [];
    for (let i = 0; i < before.length; i++) {
      if (before[i] === null) continue;
      if (before[i] === g.sha) top.push([i, col]); else top.push([i, i]);
    }
    const after = before.map(x => (x === g.sha ? null : x));
    const bottom = [];
    const merged = new Set();
    parents.forEach((p, n) => {
      let j = after.indexOf(p);
      // The first parent stays in this commit's lane; a lane to its right that waited for the same parent folds into it here.
      if (n === 0 && j > col && after[col] === null) { after[j] = null; after[col] = p; merged.add(j); bottom.push([col, col]); return; }
      if (j < 0) { if (n === 0 && after[col] === null) j = col; else { j = after.indexOf(null); if (j < 0) { j = after.length; after.push(null); } } after[j] = p; }
      bottom.push([col, j]);
    });
    // Lanes that pass this row keep going: a vertical through the lower half too.
    for (let i = 0; i < before.length; i++) if (before[i] !== null && before[i] !== g.sha) bottom.push(merged.has(i) ? [i, col] : [i, i]);
    while (after.length && after[after.length - 1] === null) after.pop();
    const used = Math.max(col + 1, ...top.flat().map(x => x + 1), ...bottom.flat().map(x => x + 1));
    width = Math.max(width, used);
    rows.push({sha: g.sha, col, top, bottom, merge: (g.parents ?? []).length > 1, root: !(g.parents ?? []).length});
    lanes = after;
  }
  if (width > maxLanes) { clipped = true; width = maxLanes; }
  return {rows, lanes: width, clipped, open: lanes.filter(Boolean).length};
}

// ---- timeline paging ----
// The controller's `since` cursor counts its skip from HEAD's first-parent line. That is exact only with first parent on and no other branch
// chosen; otherwise the page asks again with a bigger limit (up to 200), which is always exact.
export const cursorExact = ({firstParent, branch}) => !!firstParent && !branch;
export function mergeCommits(old, next) { const seen = new Set((old ?? []).map(c => c.sha)); return [...(old ?? []), ...(next ?? []).filter(c => !seen.has(c.sha))]; }

// ---- commit detail ----
// The controller sends null when it did not count lines. Null (or a missing field) is unknown and is never shown as 0.
const lineCount = v => (typeof v === 'number' && Number.isFinite(v) ? v : null);
// A file history row from an older controller carries 0/0 placeholders, so in history a 0/0 pair is not a count either.
export function commitStat(c, {history = false} = {}) {
  const ins = lineCount(c?.insertions), del = lineCount(c?.deletions);
  if (ins === null || del === null || (history && ins === 0 && del === 0)) return {known: false, ins: null, del: null};
  return {known: true, ins, del};
}
export function commitView(r) {
  const s = r?.summary ?? {};
  const files = (Array.isArray(s.files) ? s.files : []).map(f => ({path: String(f.path ?? ''), ins: lineCount(f.insertions), del: lineCount(f.deletions), binary: !!f.binary}));
  const counted = files.filter(f => !f.binary), unknown = counted.some(f => f.ins === null || f.del === null);
  return {sha: String(s.sha ?? ''), files, truncated: !!s.truncated, patch: typeof r?.patch === 'string' ? r.patch : '',
    ins: unknown ? null : counted.reduce((a, f) => a + f.ins, 0), del: unknown ? null : counted.reduce((a, f) => a + f.del, 0), capped: files.length >= 200};
}
// Files that have lines in the patch. A file row without lines has no Diff target.
export const patchPaths = patch => new Set(splitPatch(patch).map(f => f.path).filter(Boolean));
// A file diff longer than this is folded behind a "Show" button, so one big file does not make the page very long.
export const DIFF_FOLD = 400;
export const foldDiff = n => n > DIFF_FOLD;
// Unified diff lines, split per file. Every line is text; the kind only picks a colour.
export function diffKind(line) {
  if (line.startsWith('diff --git ') || line.startsWith('index ') || line.startsWith('--- ') || line.startsWith('+++ ') || /^(new|deleted) file mode|^(old|new) mode|^similarity index|^rename (from|to)|^Binary files /.test(line)) return 'meta';
  if (line.startsWith('@@')) return 'hunk';
  if (line.startsWith('+')) return 'add';
  if (line.startsWith('-')) return 'del';
  if (line.startsWith('\\')) return 'meta';
  return 'ctx';
}
export function splitPatch(patch) {
  const files = []; let cur = null;
  for (const line of String(patch ?? '').split('\n')) {
    const m = /^diff --git a\/(.*) b\/(.*)$/.exec(line);
    if (m) { cur = {path: m[2], lines: []}; files.push(cur); }
    if (!cur) { cur = {path: '', lines: []}; files.push(cur); }
    cur.lines.push({k: diffKind(line), t: line});
  }
  for (const f of files) while (f.lines.length && f.lines.at(-1).t === '') f.lines.pop();
  return files.filter(f => f.lines.length);
}

// ---- branches ----
// The API does not say which rows are remote-tracking. A row is remote when its name starts with a remote that some upstream names
// (origin/main -> origin), or is that remote's bare HEAD alias; with no upstream anywhere, only the conventional "origin" is assumed.
export function remotesOf(branches) { const s = new Set(['origin']); for (const b of branches ?? []) if (b.upstream && b.upstream.includes('/')) s.add(b.upstream.split('/')[0]); return s; }
export function groupBranches(branches) {
  const remotes = remotesOf(branches), local = [], remote = [];
  for (const b of branches ?? []) { const first = String(b.name).split('/')[0]; ((remotes.has(first) && (String(b.name).includes('/') || remotes.has(b.name)) && !b.current && !b.worktree) ? remote : local).push(b); }
  local.sort((a, b) => (Number(!!b.current) - Number(!!a.current)) || String(a.name).localeCompare(String(b.name)));
  return {local, remote, remotes: [...remotes]};
}
export const DEFAULT_BRANCHES = ['main', 'master'];
export const cardOfBranch = name => { const m = /^entropy\/(card-[A-Za-z0-9-]+)$/.exec(String(name ?? '')); return m ? m[1] : ''; };
export const branchOptions = (branches, {exclude = []} = {}) => (branches ?? []).filter(b => !exclude.includes(b.name)).map(b => ({value: b.name, label: b.name, sub: [b.current ? 'current' : '', b.head, b.last_commit_subject].filter(Boolean).join(' | ')}));

// ---- stashes ----
// The list is newest first, which is git's stash order, so a row's position is its stash index. The controller's own `index` field is read
// from a date-formatted reflog selector and comes back as 0 for every stash (e6ef561), so the page uses the position and says so when they differ.
export const withPositions = list => (Array.isArray(list) ? list : []).map((s, i) => ({...s, reported: s.index, index: i}));
export const indexMismatch = list => (list ?? []).some(s => s.reported !== undefined && Number(s.reported) !== s.index);
export const stashRef = s => `stash@{${s.index}}`;

// ---- card worktree and execution override ----
export const worktreeBranch = cardId => `entropy/${cardId}`;
export function overridePayload(current, {worktree, base}) {
  const c = current && typeof current === 'object' ? current : {};
  return {model: c.model ?? null, provider: c.provider ?? null, skills: Array.isArray(c.skills) ? c.skills : [], tool_allow: Array.isArray(c.tool_allow) ? c.tool_allow : null,
    credential_scope: c.credential_scope ?? null, worktree: !!worktree, base_branch: base ? String(base) : null, revision: Number(c.revision) || 0,
    ...Object.fromEntries(['plan_mode', 'planner_model', 'editor_model', 'auto_run', 'auto_max_attempts', 'max_turns', 'unlimited_run_budget'].filter(key => Object.hasOwn(c, key)).map(key => [key, c[key]]))};
}
// The execution settings as a form. Two forms of the card write this record, so each shows every field that the other can change.
export const EXECUTION_LABELS = {worktree: 'Run in the worktree', base_branch: 'Base branch', plan_mode: 'Plan mode', planner_model: 'Planner model', editor_model: 'Editor model',
  unlimited_run_budget: 'Card run budget', model: 'Model', provider: 'Provider', skills: 'Skills', tool_allow: 'Tools', credential_scope: 'Credential scope', auto_run: 'Automatic run',
  auto_max_attempts: 'Maximum attempts', max_turns: 'Model turns'};
// The values of a card without saved settings. The controller then answers with the run budget only (server/cards.rs, overrides.rs).
const EXECUTION_DEFAULTS = {model: null, provider: null, skills: [], tool_allow: null, credential_scope: null, worktree: false, auto_run: false, plan_mode: null, planner_model: null, editor_model: null,
  auto_max_attempts: 3, max_turns: null, unlimited_run_budget: null, base_branch: null};
const executionForm = row => { const {card_id, revision, ...fields} = row; return {...EXECUTION_DEFAULTS, ...fields}; };
const modeText = {unlimited_run_budget: ['Inherit project', 'Unlimited', 'Use saved limits'], plan_mode: ['Use project setting', 'Require plan approval', 'Do not require a plan']};
/** Save the changes of one form to the execution settings. The controller refuses an old revision; the newer record is then read, nothing is written, and the error has it in `newer`. */
export async function saveExecution({row, changes, read, write}) {
  const original = executionForm(row), form = {...original, ...changes};
  const done = await saveOver({what: 'run configuration', form, original, version: row.revision, write: () => write({...overridePayload(row, {worktree: form.worktree, base: form.base_branch}), ...changes}),
    read: async () => { const now = await read(); return {form: executionForm(now), version: now.revision, row: now}; }});
  return done.result ?? done.stored.row;
}
// own lists the fields of the form that shows the rows; a save keeps the newer value of the others.
export const executionRows = (changes, own) => conflictRows(changes, EXECUTION_LABELS, ({field, value}) =>
  field in modeText ? modeText[field][value == null ? 0 : value ? 1 : 2] : /_model$/.test(field) ? targetLabel(value) || 'Use profile setting' : undefined)
  .map((row, i) => (own.includes(changes[i].field) ? row : {...row, note: 'a save keeps it'}));
export const dirtyRefusal = msg => { const m = /worktree has (\d+) uncommitted file/.exec(String(msg ?? '')); return m ? Number(m[1]) : 0; };
