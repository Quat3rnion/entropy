export async function api(path, options = {}) {
  const res = await fetch('/api' + path, {
    ...options,
    headers: options.body ? {'Content-Type': 'application/json'} : {},
    signal: options.signal ?? AbortSignal.timeout(12000)
  });
  if (!res.ok) {
    const detail = await res.json().catch(() => ({}));
    throw new Error(`${path}: ${detail.error || res.statusText} (${res.status})`);
  }
  return res.json();
}

// Keep partial results. A failed evidence request must not look like an empty list.
export async function readAll(paths) {
  const result = {}, errors = [];
  await Promise.all(Object.entries(paths).map(async ([key, path]) => {
    try { result[key] = await api(path); }
    catch (err) { result[key] = null; errors.push(`${key}: ${err.message}`); }
  }));
  return {...result, errors};
}
