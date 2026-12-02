const enc = encodeURIComponent;
export {enc};

// M7.30: a 401 from any route except sign-in itself means the session expired or was revoked. The store listens and shows the sign-in screen.
// Requests are same-origin, so fetch sends the HttpOnly entropy_session cookie by default (credentials 'same-origin'); nothing here strips it.
const unauthorized = new Set();
export const onUnauthorized = fn => { unauthorized.add(fn); return () => unauthorized.delete(fn); };
export function noteStatus(path, status) {
  if (status === 401 && !/^\/auth\/(login|setup)(\?|$)/.test(path)) unauthorized.forEach(fn => { try { fn(path); } catch { /* a listener must not break the request */ } });
}

export async function api(path, options = {}) {
  const res = await fetch('/api' + path, {
    ...options,
    headers: typeof options.body === 'string' ? {'Content-Type': 'application/json'} : {},
    signal: options.signal ?? AbortSignal.timeout(options.timeout ?? 12000)
  });
  if (!res.ok) {
    const detail = await res.json().catch(() => ({}));
    noteStatus(path, res.status);
    const err = new Error(`${path}: ${detail.error || res.statusText || 'request failed'} (${res.status})`);
    err.status = res.status; err.detail = detail;
    throw err;
  }
  return res.json();
}

export const post = (path, payload, timeout) => api(path, {method: 'POST', body: JSON.stringify(payload ?? {}), timeout});
export const del = path => api(path, {method: 'DELETE'});
export const put = (path, payload) => api(path, {method: 'PUT', body: JSON.stringify(payload ?? {})});

// Keep partial results. A failed evidence request must not look like an empty list.
export async function readAll(paths) {
  const result = {}, errors = [];
  await Promise.all(Object.entries(paths).map(async ([key, path]) => {
    try { result[key] = await api(path); }
    catch (err) { result[key] = null; errors.push(`${key}: ${err.message}`); }
  }));
  return {...result, errors};
}

// Probe an endpoint that may not exist. Returns {ok, status, data, error}.
export async function probe(path) {
  try {
    const res = await fetch('/api' + path, {signal: AbortSignal.timeout(8000)});
    if (!res.ok) noteStatus(path, res.status);
    if (!res.ok) return {ok: false, status: res.status, data: null, error: `${path}: HTTP ${res.status}`};
    return {ok: true, status: res.status, data: await res.json().catch(() => null), error: ''};
  } catch (err) {
    return {ok: false, status: 0, data: null, error: `${path}: ${err.message}`};
  }
}
