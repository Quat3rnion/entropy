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

// 'card' is a form inside a tab of the card inspector, 'inspector' a form above or below its tabs. Without a scope: every form.
export function leaveDrafts(...scopes) {
  return allowDiscard(...[...drafts].filter(record => !scopes.length || scopes.includes(record.scope)));
}
