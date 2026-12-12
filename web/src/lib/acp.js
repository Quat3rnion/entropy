export function acpContinuation(status, transcript) {
  const marker = transcript?.findLast(entry => entry.role === 'acp_session');
  if (!marker || status !== 'completed') return null;
  try {
    if (JSON.parse(marker.text)?.load_session === true) return 'ready';
  } catch { /* A malformed capability is not permission to resume. */ }
  return 'unsupported';
}
