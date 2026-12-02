export const MAX_CHILDREN = 12;

export function splitChildren(rows, options) {
  if (!rows.length || rows.length > MAX_CHILDREN) return null;
  const owners = new Set(options.map(option => option.value));
  const children = [];
  for (const row of rows) {
    const title = row.title.trim(), goal = row.goal.trim(), deliverable = row.deliverable.trim();
    if (!title || !goal || !deliverable || !owners.has(row.owner)) return null;
    const files = row.files?.split('\n').map(path => path.trim()).filter(Boolean) ?? [];
    children.push({title, goal, deliverable, owner: row.owner, ...(files.length ? {files} : {})});
  }
  return children;
}
