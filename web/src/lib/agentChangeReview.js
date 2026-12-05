export const isAgentChange = tool => tool === 'agent_edit' || tool === 'agent_delete';
export function approvalBody(tool, verb, remember, reviewedHash) {
  if (verb !== 'approve') return {};
  const body = remember ? {remember} : {};
  if (isAgentChange(tool)) {
    if (!hash(reviewedHash)) throw new Error('Review the exact agent change before approval.');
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

// Only the pending request contains an operator preview. A stream tool call or a
// partially populated object is never a substitute, even if it includes a hash.
export function exactAgentReview(row, id, tool) {
  const p = row?.proposal;
  if (!isAgentChange(tool) || !id || row?.id !== id || row.tool !== tool || row.state !== 'pending' || !hash(row.arguments_hash)
    || !keys(p, ['kind', 'scope', 'project_id', 'name', 'before_revision', 'before', 'after']) || p.kind !== tool
    || !nonempty(p.name) || !hash(p.before_revision) || !(p.scope === 'global' ? p.project_id === null : p.scope === 'project' && nonempty(p.project_id))
    || !definition(p.before) || !(tool === 'agent_delete' ? p.after === null : definition(p.after))) return null;
  const text = JSON.stringify(p, null, 2);
  return /\[redacted/i.test(text) ? null : {text, hash: row.arguments_hash, name: p.name, scope: p.scope};
}
