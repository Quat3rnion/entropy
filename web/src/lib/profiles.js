/** A profile form as the controller stores it. The order of the skills and secret references has no meaning. */
export const profileNormal = form => ({...form, name: form.name.trim(), agent: form.agent ?? '', skill_ids: [...form.skill_ids].sort(), secret_refs: [...form.secret_refs].sort(),
  assignmentText: form.assignmentText.split('\n').map(line => line.trim()).filter(Boolean).join('\n'),
  rules: form.rules.map(rule => Object.fromEntries(Object.entries(rule).filter(([key, value]) => value != null && !(key === 'literal' && value === false))))});
export const profilesPath = project => `/projects/${encodeURIComponent(project)}/profiles`;

export function profileAssignment(profile, text) {
  const rules = text.split('\n').map(line => line.trim()).filter(Boolean);
  if (profile.auto_assign && !profile.agent?.trim()) return {rules, problem: 'Select a default agent for automatic assignment.'};
  if (profile.auto_assign && profile.assignment_required && !rules.length) return {rules, problem: 'Enter at least one rule to require a specialist.'};
  if (rules.some(rule => /^(label|path|project):$/i.test(rule))) return {rules, problem: 'Enter a value after the rule prefix.'};
  if (rules.length > 32) return {rules, problem: 'Enter no more than 32 assignment rules.'};
  const encoder = new TextEncoder();
  const index = rules.findIndex(rule => encoder.encode(rule).length > 120);
  if (index !== -1) return {rules, problem: `Shorten assignment rule ${index + 1} to 120 bytes or less.`};
  return {rules, problem: ''};
}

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
