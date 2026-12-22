import {PERMISSIONS, PERMISSION_FIELDS} from './orchestrator.js';
import {toolExact, toolJsonFragment} from './tool-text.js';
import {isExtensionChange} from './extensionChangeReview.js';

export const isAgentChange = tool => tool === 'agent_edit' || tool === 'agent_delete';
export const isAgentOrInstall = tool => isAgentChange(tool) || tool === 'request_install';
export const requiresExactReview = tool => isAgentOrInstall(tool) || isExtensionChange(tool);
export function approvalBody(tool, verb, remember, reviewedHash) {
  if (verb !== 'approve') return {};
  const body = remember ? {remember} : {};
  // Agent definitions, installs and extension proposals require exact approval: the
  // controller requires the reviewed hash to match the pending preview, and the
  // decision applies once. No new decision logic; this formats the existing route.
  if (requiresExactReview(tool)) {
    if (!hash(reviewedHash)) throw new Error('Review the exact proposal before approval.');
    if (remember && remember !== 'once') throw new Error('An exact change can only be approved once.');
    if (tool === 'request_install') body.remember = 'once';
    body.reviewed_hash = reviewedHash;
  }
  return body;
}
const hash = value => typeof value === 'string' && /^[a-f0-9]{64}$/i.test(value);
const nonempty = value => typeof value === 'string' && value.trim() !== '';
const keys = (value, expected) => value && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).length === expected.length && expected.every(k => Object.hasOwn(value, k));
const phase = v => v === null || (keys(v, ['route']) && nonempty(v.route))
  || (keys(v, ['provider_id', 'model']) && nonempty(v.provider_id) && nonempty(v.model));
const definition = v => keys(v, ['system_prompt', 'soul_md', 'model', 'planner_model', 'editor_model'])
  && ['system_prompt', 'soul_md', 'model'].every(k => typeof v[k] === 'string') && phase(v.planner_model) && phase(v.editor_model);

// Do not reuse the editable policy draft here: it fills defaults and normalizes rules.
function policyRule(r, order) {
  if (!PERMISSIONS.includes(r?.permission)) return false;
  if (keys(r, ['pattern', 'permission'])) return typeof r.pattern === 'string';
  // Rust checks Unicode White_Space (not JavaScript's \s); never trim the matcher.
  return order !== 'legacy' && typeof r.tool === 'string' && r.tool.length > 0 && !/\p{White_Space}/u.test(r.tool)
    && Object.keys(r).every(k => k === 'tool' || k === 'permission'
      || (k === 'literal' && typeof r.literal === 'boolean')
      || (k === 'project' && typeof r.project === 'string' && r.project.length > 0)
      || (PERMISSION_FIELDS.includes(k) && typeof r[k] === 'string' && /\P{White_Space}/u.test(r[k])));
}
function policyState(v) {
  if (!keys(v, ['saved', 'policy']) || typeof v.saved !== 'boolean') return false;
  const p = v.policy;
  return (keys(p, ['default', 'rules']) || (keys(p, ['default', 'rules', 'order']) && ['legacy', 'last_match'].includes(p.order)))
    && PERMISSIONS.includes(p.default) && Array.isArray(p.rules) && p.rules.every(r => policyRule(r, p.order));
}
const proposalKeys = ['kind', 'scope', 'project_id', 'name', 'before_revision', 'before', 'after'];
const installKeys = ['kind', 'source', 'name', 'version', 'reason', 'project', 'agent', 'workstation', 'resolved'];
const installSources = ['playwright', 'catalog', 'npm', 'pypi', 'crates.io'];

export function exactAgentOrInstallReview(row, id, tool, {decided = false} = {}) {
  if (tool !== 'request_install') return exactAgentReview(row, id, tool, {decided});
  const p = row?.proposal;
  if (!nonempty(id) || row?.id !== id || row.tool !== tool || !hash(row.arguments_hash)
    || !(decided ? ['approved', 'denied'].includes(row.state) : row.state === 'pending')
    || !keys(p, installKeys) || p.kind !== tool || !installSources.includes(p.source)
    || ![p.name, p.version, p.reason, p.project, p.agent, p.workstation].every(nonempty)
    || p.project !== row.project || p.agent !== row.agent
    || !p.resolved || typeof p.resolved !== 'object' || Array.isArray(p.resolved) || !Object.keys(p.resolved).length) return null;
  const registry = ['npm', 'pypi', 'crates.io'].includes(p.source);
  if (registry && ['source', 'name', 'version'].some(key => p.resolved[key] !== p[key])) return null;
  const text = toolJsonFragment(JSON.stringify(p, null, 2));
  return /\[redacted/i.test(text) ? null : {text, hash: row.arguments_hash, name: toolExact(p.name),
    version: toolExact(p.version), source: p.source, reason: toolExact(p.reason), registry,
    agent: toolExact(p.agent), workstation: toolExact(p.workstation), project: toolExact(p.project)};
}

// Only the pending request contains an operator preview. A stream tool call or a
// partially populated object is never a substitute, even if it includes a hash.
export function exactAgentReview(row, id, tool, {decided = false} = {}) {
  const p = row?.proposal;
  if (!isAgentChange(tool) || !id || row?.id !== id || row.tool !== tool || !(decided ? ['approved', 'denied'].includes(row.state) : row.state === 'pending') || !hash(row.arguments_hash)
    || p?.kind !== tool || !nonempty(p.name) || !hash(p.before_revision)
    || !(p.scope === 'global' ? p.project_id === null : p.scope === 'project' && nonempty(p.project_id))) return null;
  const policy = Object.hasOwn(p, 'policy_scope');
  if (policy) {
    if (tool !== 'agent_edit' || !keys(p, [...proposalKeys, 'policy_scope']) || p.policy_scope !== 'agent_name'
      || !policyState(p.before) || !policyState(p.after) || !p.after.saved) return null;
  } else if (!keys(p, proposalKeys) || !definition(p.before) || !(tool === 'agent_delete' ? p.after === null : definition(p.after))) return null;
  let text = toolJsonFragment(JSON.stringify(p, null, 2));
  // Show non-ASCII matchers unambiguously as JSON escapes, not lookalikes.
  if (policy) text = text.replace(/[\u0080-\uffff]/g, c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'));
  return /\[redacted/i.test(text) ? null : {text, hash: row.arguments_hash, name: toolExact(p.name), scope: p.scope, policy};
}
