// Presence-only handling for MCP credential bindings (t_1b3d0413): GET /api/mcp/:id/secret,
// PUT /api/mcp/:id/secret {header, value}, POST /api/mcp/:id/secret/rotate {value},
// DELETE /api/mcp/:id/secret. The controller never returns the stored value, and nothing here
// puts it in a store, a log, a URL or browser storage.
//
// Pure helpers only: the shape of the controller's McpSecretStatus (openapi_schemas.json) and
// client-side pre-checks that mirror the controller's own rules (mcp_secrets.rs,
// secret_store.rs). The pre-checks save a pointless request; the controller always decides.

// MAX_NAMED_SECRET_BYTES in secret_store.rs: one binding value follows the named-secret rules.
export const MAX_SECRET_BYTES = 32768;
// The declared header name: one non-empty RFC 7230 token of at most 256 bytes.
export const MAX_HEADER_BYTES = 256;

export const mcpSecretPath = id => `/mcp/${encodeURIComponent(id)}/secret`;
export const mcpSecretRotatePath = id => `/mcp/${encodeURIComponent(id)}/secret/rotate`;

// RFC 7230 token bytes: ASCII alphanumeric and !#$%&'*+-.^_`|~ (mcp_secrets.rs is_header_token).
const TOKEN_EXTRA = new Set([33, 35, 36, 37, 38, 39, 42, 43, 45, 46, 94, 95, 96, 124, 126]);
const isTokenByte = b => (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || TOKEN_EXTRA.has(b);
const byteLen = s => new TextEncoder().encode(s).length;

/**
 * Normalize one McpSecretStatus from the controller. Returns {ok: true, view} or {ok: false}.
 * The view is the honest UI state and nothing else:
 *  - 'none'    no binding and no tombstone: the runtime keeps its host-environment behaviour;
 *  - 'active'  an active binding that still matches the record;
 *  - 'stale'   an active binding that no longer matches (retarget, scope change, lost approval):
 *              delivery fails closed until the binding is removed and set again;
 *  - 'removed' a tombstone: delivery stops and the host-environment fallback stays blocked.
 * A broken shape or a contradiction (present without active, stale without active) is not ok:
 * the UI must never invent a state the controller did not send.
 */
export function normalizeStatus(x) {
  if (!x || typeof x !== 'object' || Array.isArray(x)) return {ok: false};
  const {present, state, header, endpoint, scope, stale, created_at, updated_at} = x;
  if (typeof present !== 'boolean' || typeof stale !== 'boolean') return {ok: false};
  if (state !== null && state !== 'active' && state !== 'removed') return {ok: false};
  for (const v of [header, endpoint, scope, created_at, updated_at]) if (v !== null && typeof v !== 'string') return {ok: false};
  // The controller's own invariants: present exactly while active; stale only for an active binding.
  if (present !== (state === 'active')) return {ok: false};
  if (stale && state !== 'active') return {ok: false};
  if (state === 'active' && (!header || !endpoint)) return {ok: false};
  const kind = state === null ? 'none' : state === 'removed' ? 'removed' : stale ? 'stale' : 'active';
  return {ok: true, view: {kind, present, state, header, endpoint, scope, stale, created_at, updated_at}};
}

/** The client-side mirror of mcp_secrets::validate_header. '' when the name can be sent. */
export function headerProblem(name) {
  const s = String(name ?? '');
  if (!s) return 'Enter the header name.';
  const bytes = new TextEncoder().encode(s);
  if (bytes.length > MAX_HEADER_BYTES) return `The header name is at most ${MAX_HEADER_BYTES} bytes.`;
  for (const b of bytes) if (!isTokenByte(b)) return 'The header name must be one token: no spaces or separators.';
  return '';
}

/** The client-side mirror of the binding write rules (secret_store.rs mcp_binding_write). */
export function valueProblem(value) {
  const s = String(value ?? '');
  if (!s) return 'Enter the secret value.';
  if (s.includes('\0')) return 'The secret value must not contain a NUL.';
  if (byteLen(s) > MAX_SECRET_BYTES) return `The secret value is at most ${MAX_SECRET_BYTES} bytes.`;
  return '';
}

// The scope key recorded on a binding ("user" or "project:<id>", extension_catalog.rs key()),
// as plain text. The same shape the catalog list uses: a project shows its name when known.
export const scopeLabel = (key, projectName = () => '', short = x => String(x).slice(0, 8)) => {
  const k = String(key ?? '');
  if (!k || k === 'user') return 'user (every project)';
  if (k.startsWith('project:')) { const id = k.slice(8); return `project ${projectName(id) || short(id)}`; }
  return k;
};