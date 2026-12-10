// Honest review of an agent-proposed extension change (skill, MCP registration,
// plugin). Mirrors the harness exact-preview validator in
// crates/harness/src/extension_change_tool.rs (approval_role) so the panel
// offers Approve exactly when the controller would accept the decision, and
// never renders a preview it cannot vouch for.
//
// The pending request carries a `proposal`: a nine-key preview object. The
// approval binds to digest(preview) = arguments_hash, so the hash returned
// here is the `reviewed_hash` the approve route requires. Nothing is fetched
// from the streamed arguments; only the signed-in pending request is trusted.
import {toolJsonFragment, toolExact} from './tool-text.js';

// The nine model-facing proposal tools (harness extension_change_tool::TOOLS).
// The preview `kind` is the lifecycle kind, not the tool name: add, create and
// import share one skill preview; plugin add and import share one plugin
// preview. This map is the single source for both facts.
const PREVIEW_KIND = {
  skill_add: 'skill_add', skill_create: 'skill_add', skill_import: 'skill_add',
  skill_remove: 'skill_remove',
  mcp_add: 'mcp_add', mcp_remove: 'mcp_remove',
  plugin_add: 'plugin_add', plugin_import: 'plugin_add', plugin_remove: 'plugin_remove'
};

// The lifecycle domain a tool belongs to, for the call-site label only.
const DOMAIN = {
  skill_add: 'skill', skill_create: 'skill', skill_import: 'skill', skill_remove: 'skill',
  mcp_add: 'mcp', mcp_remove: 'mcp',
  plugin_add: 'plugin', plugin_import: 'plugin', plugin_remove: 'plugin'
};

export const isExtensionChange = tool => typeof tool === 'string' && Object.hasOwn(PREVIEW_KIND, tool);

const hash = value => typeof value === 'string' && /^[a-f0-9]{64}$/i.test(value);
// The backend accepts only lowercase hex for a digest; mirror it exactly.
const hex64 = value => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
// A pinned Git revision is a full commit SHA: 40 or 64 lowercase hex.
const fullSha = value => typeof value === 'string' && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value);
const nonblank = value => typeof value === 'string' && value.trim() !== '';
const stringList = value => Array.isArray(value) && value.every(nonblank);
const isNull = value => value === null;
const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const keyCount = value => (isObject(value) ? Object.keys(value).length : -1);

// The nine preview keys, in the order the controller builds them.
const PREVIEW_KEYS = ['kind', 'name', 'scope', 'project_id', 'before_revision', 'source', 'content_digest', 'before', 'after'];

// A catalog record of one kind: the shape the lifecycle stages. The backend
// checks kind, a present config and a name that matches the proposal.
const record = (kind, name) => value => isObject(value)
  && value.kind === kind && Object.hasOwn(value, 'config') && value.name === name;

// A plugin record view. An add view must stage forward: proposed, untrusted,
// disabled. The manifest id is the plugin's name.
const pluginView = (name, staged) => value => isObject(value)
  && isObject(value.manifest) && value.manifest.id === name
  && (!staged || (value.enabled === false && value.trusted === false && value.status === 'proposed'));

// The shared front gate every preview must pass, mirroring the backend.
function validCommon(p, tool) {
  if (!isObject(p) || keyCount(p) !== 9 || !PREVIEW_KEYS.every(k => Object.hasOwn(p, k))) return false;
  if (p.kind !== PREVIEW_KIND[tool]) return false;
  if (!nonblank(p.name)) return false;
  if (!hex64(p.before_revision)) return false;
  if (p.scope === 'global') return isNull(p.project_id);
  if (p.scope === 'project') return nonblank(p.project_id);
  return false;
}

// The per-tool source and record gate. Returns false when the shape is not
// approvable, a normalized source description for an add, or null for a valid
// remove (a remove binds the exact stored record, so it has no source).
function validShape(tool, p) {
  const name = p.name;
  switch (tool) {
    case 'skill_add':
    case 'skill_create': {
      const s = p.source;
      const hub = keyCount(s) === 3 && s.kind === 'hub' && nonblank(s.source_id) && nonblank(s.entry_id);
      const created = keyCount(s) === 1 && s.kind === 'created';
      if (!(hub || created) || !hex64(p.content_digest) || !isNull(p.before) || !record('skill', name)(p.after)) return false;
      return hub ? {kind: 'hub', sourceId: s.source_id, entryId: s.entry_id} : {kind: 'created'};
    }
    case 'skill_import': {
      const s = p.source;
      if (keyCount(s) !== 3 || !nonblank(s.url)) return false;
      let source = null;
      if (s.kind === 'remote_git' && fullSha(s.revision)) source = {kind: 'remote_git', url: s.url, revision: s.revision};
      else if (s.kind === 'remote_archive' && hex64(s.sha256)) source = {kind: 'remote_archive', url: s.url, sha256: s.sha256};
      if (!source || !hex64(p.content_digest) || !isNull(p.before) || !record('skill', name)(p.after)) return false;
      return source;
    }
    case 'skill_remove':
      if (!isNull(p.source) || !isNull(p.content_digest) || !record('skill', name)(p.before) || !isNull(p.after)) return false;
      return null;
    case 'mcp_add': {
      const s = p.source;
      const http = keyCount(s) === 2 && s.kind === 'http' && nonblank(s.url);
      const stdio = keyCount(s) === 4 && s.kind === 'stdio' && nonblank(s.command) && stringList(s.args) && stringList(s.env_names);
      if (!(http || stdio) || !hex64(p.content_digest) || !isNull(p.before) || !record('mcp', name)(p.after)) return false;
      return http ? {kind: 'http', url: s.url} : {kind: 'stdio', command: s.command, args: s.args, envNames: s.env_names};
    }
    case 'mcp_remove':
      if (!isNull(p.source) || !isNull(p.content_digest) || !record('mcp', name)(p.before) || !isNull(p.after)) return false;
      return null;
    case 'plugin_add': {
      const s = p.source;
      if (!(keyCount(s) === 2 && s.kind === 'local' && nonblank(s.path))
        || !hex64(p.content_digest) || !isNull(p.before) || !pluginView(name, true)(p.after)) return false;
      return {kind: 'local', path: s.path};
    }
    case 'plugin_import': {
      const s = p.source;
      if (!(keyCount(s) === 3 && s.kind === 'remote_git' && nonblank(s.url) && fullSha(s.revision))
        || !hex64(p.content_digest) || !isNull(p.before) || !pluginView(name, true)(p.after)) return false;
      return {kind: 'remote_git', url: s.url, revision: s.revision};
    }
    case 'plugin_remove':
      if (!isNull(p.source) || !isNull(p.content_digest) || !pluginView(name, false)(p.before) || !isNull(p.after)) return false;
      return null;
    default:
      return false;
  }
}

// The plugin facts an operator reviews: the manifest id and scope and the
// package runtime. Missing facts stay "not reported"; none is invented.
function pluginFacts(view) {
  const manifest = isObject(view?.manifest) ? view.manifest : null;
  const pkg = isObject(view?.package) ? view.package : null;
  const scope = manifest?.scope;
  let scopeLabel = 'not reported';
  if (isObject(scope) && scope.type === 'global') scopeLabel = 'global';
  else if (isObject(scope) && scope.type === 'project' && nonblank(scope.id)) scopeLabel = `project ${toolExact(scope.id)}`;
  return {
    id: typeof manifest?.id === 'string' ? toolExact(manifest.id) : 'not reported',
    scope: scopeLabel,
    runtime: typeof pkg?.runtime === 'string' ? toolExact(pkg.runtime) : 'not reported'
  };
}

/**
 * Honest display lines for a normalized source, as {label, value} pairs. The
 * controller already keeps secrets out (an MCP stdio registration carries
 * environment variable NAMES only), so values are shown as-is apart from
 * display-only escaping of control characters and lookalikes.
 * @param {object|null} source the normalized source from exactExtensionReview
 * @returns {{label:string,value:string}[]}
 */
export function sourceLines(source) {
  if (!source) return [];
  switch (source.kind) {
    case 'hub':
      return [{label: 'Source', value: `Skills Hub source ${toolExact(source.sourceId)}, catalogue entry ${toolExact(source.entryId)}`}];
    case 'created':
      return [{label: 'Source', value: 'Content authored for this proposal'}];
    case 'remote_git':
      return [{label: 'Source', value: `Pinned Git ${toolExact(source.url)} at commit ${toolExact(source.revision)}`}];
    case 'remote_archive':
      return [{label: 'Source', value: `Pinned archive ${toolExact(source.url)} (sha256 ${toolExact(source.sha256)})`}];
    case 'http':
      return [{label: 'Source', value: `HTTP endpoint ${toolExact(source.url)}`}];
    case 'stdio': {
      const lines = [{label: 'Source', value: 'stdio'}, {label: 'Command', value: toolExact(source.command)}];
      if (source.args?.length) lines.push({label: 'Arguments', value: toolExact(JSON.stringify(source.args))});
      if (source.envNames?.length) lines.push({label: 'Environment variable names', value: source.envNames.map(toolExact).join(', ')});
      return lines;
    }
    case 'local':
      return [{label: 'Source', value: `Local package snapshot ${toolExact(source.path)}`}];
    default:
      return [];
  }
}

/**
 * Validate one pending extension-approval row and normalize it into an honest
 * review, or return null when the controller did not provide a complete,
 * exact preview. Mirrors the harness validator so Approve is offered exactly
 * when the decision would be accepted.
 *
 * @param {object} row the pending request from GET /api/permissions/pending
 * @param {string} id the request id the row must match
 * @param {string} tool the tool name the row must match
 * @param {{decided?: boolean}} options when decided, approved/denied rows pass
 * @returns {{hash:string,name:string,scope:string,projectId:string|null,domain:string,
 *   action:string,source:object|null,contentDigest:string|null,beforeRevision:string,
 *   plugin:object|null,text:string}|null}
 */
export function exactExtensionReview(row, id, tool, {decided = false} = {}) {
  const p = row?.proposal;
  if (!isExtensionChange(tool) || !id || row?.id !== id || row.tool !== tool
    || !(decided ? ['approved', 'denied'].includes(row.state) : row.state === 'pending')
    || !hash(row.arguments_hash)
    || !validCommon(p, tool)) return null;
  const source = validShape(tool, p);
  if (source === false) return null;
  const removing = p.kind === 'skill_remove' || p.kind === 'mcp_remove' || p.kind === 'plugin_remove';
  const view = removing ? p.before : p.after;
  const plugin = DOMAIN[tool] === 'plugin' ? pluginFacts(view) : null;
  return {
    hash: row.arguments_hash,
    name: toolExact(p.name),
    scope: p.scope,
    projectId: typeof p.project_id === 'string' ? p.project_id : null,
    domain: DOMAIN[tool],
    action: removing ? 'remove' : 'add',
    source,
    contentDigest: hex64(p.content_digest) ? p.content_digest : null,
    beforeRevision: p.before_revision,
    plugin,
    text: toolJsonFragment(JSON.stringify(p, null, 2))
  };
}