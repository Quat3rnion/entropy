// Per-provider request settings (t_98795a07). Pure helpers: no fetch, no DOM.
// The controller validates the same rules in crates/harness/src/provider_config.rs
// (validate_request_settings), so a bad value is refused with HTTP 400 there. These checks mirror
// that validation so an obvious mistake is shown inline before the request. The controller decides.
import {keepAuth} from './management.js';

// Header names the controller sets itself; a custom header may not replace one.
export const RESERVED_HEADER_NAMES = ['authorization', 'content-type', 'content-length', 'host'];
// The reasoning effort levels this store accepts, in the controller's order.
export const REASONING_EFFORT_LEVELS = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'];
export const MAX_REQUEST_TIMEOUT_SECS = 86400;
export const MAX_PROVIDER_RETRIES = 10;
export const MAX_RETRY_BASE_DELAY_MS = 60000;
export const MAX_CONTEXT_WINDOW = Number.MAX_SAFE_INTEGER;
export const MAX_HEADER_NAME = 128;
export const MAX_HEADER_VALUE = 8192;
// The input modalities the model catalogues name. The controller stores any strings discovery reports;
// the editor offers these and keeps recorded values outside the list visible and removable.
export const KNOWN_MODALITIES = ['text', 'image', 'audio', 'video'];

const byteLength = text => new TextEncoder().encode(String(text ?? '')).length;
// The controller refuses value.chars().any(char::is_control) (provider_config.rs): the whole Unicode
// Cc range — C0 U+0000-U+001F, DEL U+007F and the C1 block U+0080-U+009F. Mirror it exactly, or a
// value the controller will refuse can be submitted.
const CONTROL = /[\u0000-\u001f\u007f-\u009f]/;
// RFC 9110 token characters. A header name built only from these can never make the HTTP client panic.
const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const WHOLE = /^(0|[1-9]\d*)$/;

// ---- header checks (one field at a time; the duplicate check needs the rows) ----

export function headerNameProblem(name) {
  const s = String(name ?? '');
  if (!s || byteLength(s) > MAX_HEADER_NAME) return `A header name is 1 to ${MAX_HEADER_NAME} characters.`;
  if (!TOKEN.test(s)) return `The name '${s}' has characters outside the HTTP token set (letters, digits and !#$%&'*+-.^_\`|~).`;
  const reserved = RESERVED_HEADER_NAMES.find(r => r === s.toLowerCase());
  if (reserved) return `The controller sets the ${reserved} header; it cannot be overridden.`;
  return '';
}

export function headerValueProblem(value) {
  const s = String(value ?? '');
  if (CONTROL.test(s)) return 'A header value has no control characters or line breaks.';
  if (byteLength(s) > MAX_HEADER_VALUE) return `A header value is at most ${MAX_HEADER_VALUE} bytes.`;
  return '';
}

// The controller refuses the whole map when two names differ only in case, so every row in the clash
// carries the problem: the operator must rename one of them.
export function headerDuplicateProblem(name, rows, index) {
  const s = String(name ?? '').toLowerCase();
  if (!s) return '';
  const clash = (rows ?? []).some((row, j) => j !== index && String(row?.name ?? '').toLowerCase() === s);
  return clash ? `'${name}' differs only in case from another header; names are unique without case.` : '';
}

// ---- numeric checks: empty means unset, which the controller accepts ----

function boundedIntegerProblem(text, min, max, what) {
  const s = String(text ?? '').trim();
  if (!s) return '';
  if (!WHOLE.test(s)) return `${what} is a whole number.`;
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < min || n > max) return `${what} is between ${min} and ${max}.`;
  return '';
}

export const timeoutProblem = text => boundedIntegerProblem(text, 1, MAX_REQUEST_TIMEOUT_SECS, 'The request timeout');
export const retriesProblem = text => boundedIntegerProblem(text, 0, MAX_PROVIDER_RETRIES, 'The retry count');
export const retryDelayProblem = text => boundedIntegerProblem(text, 0, MAX_RETRY_BASE_DELAY_MS, 'The retry base delay');

// A context window row is only sent when it holds a whole number of tokens. The controller's store
// types it as u64, so 0 is useless (the store treats a window as unknown when it is not above 0).
export function contextWindowProblem(text) {
  const s = String(text ?? '').trim();
  if (!s) return 'Enter the context window in tokens, or remove the row.';
  if (!WHOLE.test(s)) return 'The context window is a whole number of tokens.';
  const n = Number(s);
  if (!Number.isSafeInteger(n) || n < 1) return 'The context window is a whole number of tokens from 1 up.';
  if (n > MAX_CONTEXT_WINDOW) return `The context window is at most ${MAX_CONTEXT_WINDOW} tokens.`;
  return '';
}

// One entry of the manual model list. The id is typed (a local server may not list its models), so
// it must be a clean single line that is not a capability marker and not already in the list.
export function modelEntryProblem(entry, models) {
  const s = String(entry ?? '').trim();
  if (!s) return 'Enter the model name.';
  if (CONTROL.test(s) || /\s/.test(s)) return 'The model name has no spaces or line breaks.';
  if (s.startsWith('capability:')) return 'Capability markers are set under Capabilities, not here.';
  if ((models ?? []).includes(s)) return `'${s}' is already in the list.`;
  return '';
}

// ---- draft, payload and dirty checks ----

// The draft shape the panel edits. Numeric fields are strings: '' is unset, and the payload turns it
// into an explicit null so a PUT clears the stored value instead of keeping it.
export function settingsDraft(p) {
  // Object.entries lists own enumerable properties only. Records arrive through JSON.parse, which
  // creates an own property even for a key named __proto__, so the read path never confuses it with
  // the inherited accessor and never invents a header.
  const map = value => (value && typeof value === 'object' && !Array.isArray(value) ? Object.entries(value) : []);
  return {
    headers: map(p?.headers).map(([name, value]) => ({name: String(name), value: String(value ?? '')})),
    request_timeout_secs: p?.request_timeout_secs == null ? '' : String(p.request_timeout_secs),
    max_retries: p?.max_retries == null ? '' : String(p.max_retries),
    retry_base_delay_ms: p?.retry_base_delay_ms == null ? '' : String(p.retry_base_delay_ms),
    context_windows: map(p?.context_windows).map(([model, window]) => ({model: String(model), window: String(window ?? '')})),
    modalities: map(p?.modalities).map(([model, kinds]) => ({model: String(model), kinds: (Array.isArray(kinds) ? kinds : []).map(String)})),
    reasoning_effort: map(p?.reasoning_effort).map(([model, level]) => ({model: String(model), level: String(level ?? '')})),
    models_dev_provider: p?.models_dev_provider == null ? '' : String(p.models_dev_provider),
    tls_skip_verify: p?.tls_skip_verify === true,
    models: Array.isArray(p?.models) ? [...p.models] : [],
  };
}

// The PUT body. PUT /api/providers/:id preserves omitted fields and clears an explicit null or empty
// value, so the panel sends every settings field it shows: what the operator sees is what is sent.
// The rest of the record is handed back as read (keepAuth never sends a plaintext credential).
export function settingsPayload(p, draft) {
  const rows = value => (Array.isArray(value) ? value : []);
  // Object.fromEntries creates own data properties, so a header named __proto__ (a valid HTTP token)
  // is kept: assigning it onto a plain {} would hit the __proto__ setter and drop the row silently.
  const headers = Object.fromEntries(rows(draft.headers).filter(row => row.name).map(row => [row.name, String(row.value ?? '')]));
  const number = text => (String(text ?? '').trim() === '' ? null : Number(String(text).trim()));
  return {
    ...p,
    auth: keepAuth(p?.auth),
    headers,
    request_timeout_secs: number(draft.request_timeout_secs),
    max_retries: number(draft.max_retries),
    retry_base_delay_ms: number(draft.retry_base_delay_ms),
    context_windows: Object.fromEntries(rows(draft.context_windows).filter(r => r.model && String(r.window ?? '').trim() !== '').map(r => [r.model, Number(String(r.window).trim())])),
    modalities: Object.fromEntries(rows(draft.modalities).filter(r => r.model && rows(r.kinds).length).map(r => [r.model, rows(r.kinds).map(String)])),
    reasoning_effort: Object.fromEntries(rows(draft.reasoning_effort).filter(r => r.model && r.level).map(r => [r.model, r.level])),
    models_dev_provider: String(draft.models_dev_provider ?? '').trim() || null,
    tls_skip_verify: draft.tls_skip_verify === true,
    models: rows(draft.models).map(String),
  };
}

// One comparable shape for a draft and for a stored record: unset values are null, numbers are
// numbers, row and key order does not matter, and an empty header row counts as no row.
export function canonical(draft) {
  const rows = value => (Array.isArray(value) ? value : []);
  const num = text => (String(text ?? '').trim() === '' ? null : Number(String(text).trim()));
  const key = String(draft.models_dev_provider ?? '').trim();
  return {
    headers: rows(draft.headers).filter(r => r.name || String(r.value ?? '') !== '').map(r => [r.name, String(r.value ?? '')]).sort(),
    request_timeout_secs: num(draft.request_timeout_secs),
    max_retries: num(draft.max_retries),
    retry_base_delay_ms: num(draft.retry_base_delay_ms),
    context_windows: rows(draft.context_windows).map(r => [r.model, String(r.window ?? '').trim() === '' ? null : Number(String(r.window).trim())]).sort(),
    modalities: rows(draft.modalities).map(r => [r.model, rows(r.kinds).map(String).sort()]).sort(),
    reasoning_effort: rows(draft.reasoning_effort).map(r => [r.model, r.level]).sort(),
    models_dev_provider: key || null,
    tls_skip_verify: draft.tls_skip_verify === true,
    models: rows(draft.models).map(String),
  };
}

export const settingsDirty = (p, draft) => JSON.stringify(canonical(draft)) !== JSON.stringify(canonical(settingsDraft(p)));

// A stamp for the stored record: it changes whenever any settings field does, so the panel can put its
// draft back when the record changes under it (a reload, another tab, a model refresh).
export const stampOf = p => JSON.stringify(canonical(settingsDraft(p)));