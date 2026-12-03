export const profilesPath = project => `/projects/${encodeURIComponent(project)}/profiles`;

export function profileOptions(rows) {
  return (Array.isArray(rows) ? rows : []).filter(row => !row.archived)
    .map(row => ({value: row.id, label: row.name, sub: row.description}));
}

// Recognise only a leading, complete mention of a loaded active profile.
export function profileMention(input, rows) {
  const match = /^\s*@([a-z0-9_-]+)(?=\s|$)\s*/i.exec(input ?? '');
  if (!match) return null;
  const profile = profileOptions(rows).find(row => row.label.toLowerCase() === match[1].toLowerCase());
  return profile ? {...profile, input: input.slice(match[0].length)} : null;
}

export function profileNameProblem(value) {
  const name = String(value ?? '').trim();
  if (!/^[a-z0-9_-]{1,48}$/i.test(name)) return 'Use 1 to 48 letters, numbers, hyphens or underscores.';
  return name.toLowerCase() === 'general' ? 'General is reserved.' : '';
}
