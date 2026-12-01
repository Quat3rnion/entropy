// Sessions view helpers (M7.24): transcript search, the unknown state and reconciliation.

// The controller matches the search text raw: it does not percent-decode the query string, so a space or any
// other character the browser encodes would be searched as its escape ("%20"). Only text made of these
// characters reaches the controller unchanged.
export const searchSafe = v => /^[A-Za-z0-9._~/@:+-]+$/.test(String(v ?? ''));

// GET path for the project-scoped search of goals and transcripts, or null when the text or project cannot
// go out unchanged.
export function sessionSearchPath(project, text) {
  const needle = String(text ?? '').trim();
  if (!project || !needle || !searchSafe(project) || !searchSafe(needle)) return null;
  return `/sessions/search?project=${project}&q=${needle}`;
}

// Why the controller search is not used for this text, or '' when it is.
export function searchProblem(project, text) {
  const needle = String(text ?? '').trim();
  if (!needle) return '';
  if (!project) return 'Transcript search needs a project. Choose scope "This project"; until then only goal, agent, id and status are matched here.';
  if (!searchSafe(needle)) return 'The controller matches search text exactly as sent and does not decode spaces or symbols. Use one word of letters, digits or . _ ~ - @ : / + to search transcripts; until then only goal, agent, id and status are matched here.';
  return '';
}

// The only outcomes the controller accepts for an unknown session. It maps any other value to "completed",
// so the UI never sends anything else.
export const RECONCILE_OUTCOMES = ['completed', 'failed', 'stopped'];
export const canReconcile = s => s?.status === 'unknown';
export const UNKNOWN_HINT = 'The run ended without a trustworthy outcome; reconcile to resolve.';

// The reconcile response carries the status as the controller's enum name ("Completed"). Return the session
// status it confirms, or null when the response does not name one of the three outcomes.
export function reconciledStatus(resp) {
  const s = String(resp?.status ?? '').toLowerCase();
  return RECONCILE_OUTCOMES.includes(s) ? s : null;
}

// Replace the status of one session in a list, keeping every other row unchanged.
export const withStatus = (list, id, status) => list ? list.map(s => (s.id === id ? {...s, status} : s)) : list;
