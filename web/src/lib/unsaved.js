// Editors own the values. Only mounted editors participate in navigation.
const drafts = new Set();

export function registerDraft(draft) {
  drafts.add(draft);
  return () => drafts.delete(draft);
}

export function allowDiscard(...records) {
  const dirty = records.filter(record => record.dirty());
  if (!dirty.length) return true;
  // Ask once before clearing anything: cancelling a project switch keeps
  // both the inspector draft and the underlying page intact.
  if (!globalThis.confirm(`Discard unsaved changes to ${dirty.map(record => record.label).join(', ')}?`)) return false;
  for (const record of dirty) record.discard();
  return true;
}

export function leaveDrafts(scope) {
  return allowDiscard(...[...drafts].filter(record => !scope || record.scope === scope));
}
