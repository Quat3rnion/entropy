const languageNames = new Map([
  ['rust', 'Rust'], ['javascript', 'JavaScript'], ['typescript', 'TypeScript'],
  ['tsx', 'TSX'], ['python', 'Python'], ['go', 'Go'],
]);
const list = new Intl.ListFormat('en', {type: 'conjunction'});

function semanticNote(value) {
  if (value.semantic_coverage === 'path_only') {
    return 'This build has no symbol parsers. This map lists file paths only.';
  }
  if (value.semantic_coverage !== 'reduced') return null;
  const names = Array.isArray(value.semantic_languages)
    ? [...new Set(value.semantic_languages)].map(id => languageNames.get(id))
    : [];
  return names.length && names.every(Boolean)
    ? `Symbol indexing is limited to ${list.format(names)}.`
    : 'This build has limited symbol indexing.';
}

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
    semanticNote: semanticNote(value),
  };
}
