// 1.09: an "Always for this project" approval writes a literal allow rule into the agent's tool permissions
// (tool_permissions.rs, Remember::Project). It applies to the project of the request and stays until an Admin removes it.

/** The project and agent of a pending request that offers a project grant, from GET /api/permissions/pending. */
export function grantTarget(rows, requestId, tool) {
  if (!requestId || !Array.isArray(rows)) return null;
  const row = rows.find(r => r?.id === requestId);
  if (!row || row.tool !== tool || row.state !== 'pending' || typeof row.project !== 'string' || !row.project
    || !Array.isArray(row.remember_options) || !row.remember_options.includes('project')) return null;
  return {project: row.project, agent: typeof row.agent === 'string' ? row.agent : ''};
}

/** What a confirmed project grant does, in words. Parts that are not known are not invented. */
export function grantSentence({tool, agent, project} = {}) {
  const what = tool ? `Always allow ${tool}` : 'Always allow this tool';
  const who = agent ? ` for agent ${agent}` : '';
  const where = project ? ` in project ${project}` : ' in the project of this request';
  const revoke = agent ? `Control Center → Tool permissions, agent ${agent}` : 'Control Center → Tool permissions, under the agent of this request';
  return `${what}${who}${where}, for the listed resources only. Later requests that match run without asking. `
    + `The rule stays until an Admin removes it in ${revoke}.`;
}

// t_f72b10cd: a decision in progress belongs to one exact request. Transcript and live rows are keyed by position, so a
// row can show another request later; a confirmation or result bound to the old request must not carry over.
export const bindRequest = (requestId, tool) => ({requestId: requestId || '', tool: tool || ''});
export const sameRequest = (bound, requestId, tool) => !!bound?.requestId && bound.requestId === requestId && bound.tool === tool;
