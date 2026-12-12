// Controller-backed choices and search for Memory and Skills Hub.
export const projectPath = id => `/projects/${encodeURIComponent(id)}`;
export const modelPath = (project, profile) => `${projectPath(project)}/profiles/${encodeURIComponent(profile)}/user-model`;
export const hubPath = project => `${projectPath(project)}/skills-hub`;
export const profileOptions = rows => (rows ?? []).filter(row => !row.archived).map(row => ({
  value: row.id, label: row.id === 'general' ? 'General' : row.name
}));
export const evidenceSessions = (rows, profile) => (rows ?? [])
  .filter(row => !row.parent_id && !row.card_id && row.profile_id === profile)
  .map(row => ({value: row.id, label: row.title || row.goal || row.agent, sub: row.status, ...(row.title ? {keywords: row.goal} : {})}));
export function catalogueMatches(rows, query) {
  const terms = query.toLowerCase().trim().split(/\s+/).filter(Boolean);
  return (rows ?? []).filter(row => {
    const haystack = `${row.name} ${row.description}`.toLowerCase();
    return terms.every(term => haystack.includes(term));
  }).sort((a, b) => a.name.localeCompare(b.name));
}
export const hasBlocked = review => review?.findings?.some(item => item.blocked) ?? false;
export const rating = confidence => Number.isFinite(confidence) ? `${Math.round(confidence * 100)}%` : 'unknown';
