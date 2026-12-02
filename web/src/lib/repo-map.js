// The Projects endpoint and the repo_map tool share the same read-only view.
export function repoMapOf(value) {
  if ((value?.status === 'building' || value?.status === 'unavailable') && typeof value.reason === 'string') {
    return {status: value.status, reason: value.reason};
  }
  if (value?.status !== 'available' || typeof value.text !== 'string' || typeof value.revision !== 'string') return null;
  const count = n => Number.isSafeInteger(n) && n >= 0 ? n : null;
  return {
    status: value.status, text: value.text, revision: value.revision,
    builtAt: Number.isFinite(Date.parse(value.built_at)) ? value.built_at : null,
    tokens: count(value.tokens), budget: count(value.budget), shown: count(value.shown_files),
    indexed: count(value.indexed_files), definitions: count(value.shown_definitions), partial: value.partial === true,
  };
}
