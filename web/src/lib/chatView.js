// Only the recorded session ID goes in browser storage. Include the account even
// when sign-in is optional. Never guess an identity after an auth read failed.
export function chatScope(auth, project) {
  if (!project || auth.status !== 'ready' || auth.error || (auth.principal && !auth.principal.id)) return '';
  return `entropy.chat.view:${JSON.stringify([auth.principal?.id ?? null, project])}`;
}

export function lastChat(scope) {
  try { return scope ? localStorage.getItem(scope) || '' : ''; } catch { return ''; }
}

export function rememberChat(scope, id) {
  if (!scope) return;
  try { if (id) localStorage.setItem(scope, id); else localStorage.removeItem(scope); } catch { /* browser storage is optional */ }
}

// Reading positions are tab-only. Keep one position per scope, and only when
// the reader has moved away from the live tail.
const positions = new Map();
export function readingPosition(scope, id) {
  const last = positions.get(scope);
  return last?.id === id ? last.top : null;
}
export function bookmark(scope, id, top) {
  if (!scope) return;
  if (top === null) positions.delete(scope); else positions.set(scope, {id, top});
}
