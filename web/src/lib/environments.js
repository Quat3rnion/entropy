export const DEFAULT_ENVIRONMENT = 'default';
export const ENVIRONMENT_CACHES = [['cargo', 'Cargo registry'], ['npm', 'npm'], ['pip', 'pip']];

export function environmentOptions(rows, defaultLabel) {
  return [
    {value: DEFAULT_ENVIRONMENT, label: defaultLabel},
    ...rows.map(row => ({value: row.id, label: row.name, sub: row.image ?? row.dockerfile})),
  ];
}

export function environmentForm(row) {
  return {
    name: row?.name ?? '', source: row?.dockerfile ? 'dockerfile' : 'image',
    base: row?.dockerfile ?? row?.image ?? '', setup: row?.setup ?? '',
    caches: [...(row?.caches ?? [])],
    variables: Object.entries(row?.variables ?? {}).map(([name, value]) => ({name, value})),
    secrets: Object.entries(row?.secrets ?? {}).map(([name, ref]) => ({name, ref})),
  };
}

/** An environment form as the controller stores it: it keeps variables, secrets and caches sorted. */
export const environmentNormal = form => {
  const byName = (a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
  return {...form, name: form.name.trim(), base: form.base.trim(), caches: [...form.caches].sort(), variables: [...form.variables].sort(byName), secrets: [...form.secrets].sort(byName)};
};
export function environmentProblem(form) {
  if (!form.name.trim() || form.name.trim().length > 100 || /[\x00-\x1f\x7f]/.test(form.name)) return 'Enter an environment name of 1 to 100 characters.';
  const base = form.base.trim();
  if (form.source === 'image' && !/^[a-z0-9][a-z0-9/.:@_-]{0,254}$/i.test(base)) return 'Enter a base image reference.';
  if (form.source === 'dockerfile' && (!base || base.length > 255 || base.split('/').some(part => !/^[a-z0-9_.-]+$/i.test(part) || ['.', '..', '.git'].includes(part)))) return 'Enter a repository-relative Dockerfile.';
  if (form.setup.includes('\0') || new TextEncoder().encode(form.setup).length > 65536) return 'Setup must not exceed 64 KiB or contain a NUL character.';
  const entries = [...form.variables, ...form.secrets];
  if (entries.length > 64 || entries.some(row => !/^[A-Za-z_][A-Za-z0-9_]*$/.test(row.name)) || new Set(entries.map(row => row.name)).size !== entries.length) return 'Enter distinct environment variable names.';
  if (form.secrets.some(row => !row.ref)) return 'Choose a stored secret for each reference.';
  return '';
}

export function environmentPayload(form) {
  const base = form.base.trim();
  return {
    name: form.name.trim(), image: form.source === 'image' ? base : null, dockerfile: form.source === 'dockerfile' ? base : null,
    setup: form.setup, caches: form.caches,
    variables: Object.fromEntries(form.variables.map(({name, value}) => [name, value])),
    secrets: Object.fromEntries(form.secrets.map(({name, ref}) => [name, ref])),
  };
}
