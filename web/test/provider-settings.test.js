// Per-provider request settings (t_98795a07): the panel mirrors the controller's validation from
// crates/harness/src/provider_config.rs (validate_request_settings) so an obvious mistake is shown inline
// before the request. The controller still decides. Pure functions: no fetch, no DOM — except the
// role-gating check, which parses the panel template with the Svelte compiler.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {parse} from 'svelte/compiler';
import {
  RESERVED_HEADER_NAMES, REASONING_EFFORT_LEVELS, MAX_REQUEST_TIMEOUT_SECS, MAX_PROVIDER_RETRIES,
  MAX_RETRY_BASE_DELAY_MS, MAX_CONTEXT_WINDOW, KNOWN_MODALITIES,
  headerNameProblem, headerValueProblem, headerDuplicateProblem,
  timeoutProblem, retriesProblem, retryDelayProblem, contextWindowProblem, modelEntryProblem,
  settingsDraft, settingsPayload, settingsDirty, stampOf,
} from '../src/lib/provider-settings.js';

const SECRET = {algorithm: 'AES-256-GCM', nonce: 'n', ciphertext: 'c'};
const record = (over = {}) => ({
  id: 'prv-1', name: 'Local vLLM', kind: 'local', model: 'qwen', endpoint: 'http://127.0.0.1:8000/v1',
  auth: {type: 'none'}, protocol: 'openai', models: ['qwen'], enabled: true,
  context_windows: {}, modalities: {}, models_dev_provider: null, headers: {},
  request_timeout_secs: null, max_retries: null, retry_base_delay_ms: null, reasoning_effort: {},
  tls_skip_verify: false, ...over,
});

test('the reserved header names and the reasoning effort levels match the controller', () => {
  assert.deepEqual(RESERVED_HEADER_NAMES, ['authorization', 'content-type', 'content-length', 'host']);
  assert.deepEqual(REASONING_EFFORT_LEVELS, ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max']);
  assert.equal(MAX_REQUEST_TIMEOUT_SECS, 86400);
  assert.equal(MAX_PROVIDER_RETRIES, 10);
  assert.equal(MAX_RETRY_BASE_DELAY_MS, 60000);
  assert.deepEqual(KNOWN_MODALITIES, ['text', 'image', 'audio', 'video']);
});

test('header names: 1 to 128 characters, HTTP token set, reserved names refused (case-insensitive)', () => {
  assert.equal(headerNameProblem('X-Test-Key'), '');
  assert.equal(headerNameProblem('Ok-Header_1!#*+.^`|~'), '', 'the whole token set is allowed');
  assert.notEqual(headerNameProblem(''), '', 'an empty name is refused');
  assert.notEqual(headerNameProblem('x'.repeat(129)), '', 'over 128 characters is refused');
  assert.equal(headerNameProblem('x'.repeat(128)), '');
  for (const reserved of RESERVED_HEADER_NAMES) {
    assert.notEqual(headerNameProblem(reserved), '', reserved);
    assert.notEqual(headerNameProblem(reserved.toUpperCase()), '', 'case does not save a reserved name');
    assert.notEqual(headerNameProblem(reserved[0].toUpperCase() + reserved.slice(1)), '', 'capitalisation does not save a reserved name');
  }
  assert.notEqual(headerNameProblem('bad name'), '', 'a space is outside the token set');
  assert.notEqual(headerNameProblem('bad:name'), '');
  assert.notEqual(headerNameProblem('bad(name)'), '');
  assert.notEqual(headerNameProblem('x,y'), '');
});

test('header values: no control characters, at most 8192 bytes', () => {
  assert.equal(headerValueProblem('plain value'), '');
  assert.equal(headerValueProblem(''), '', 'the controller accepts an empty value');
  assert.notEqual(headerValueProblem('line\nbreak'), '');
  assert.notEqual(headerValueProblem('tab\there'), '');
  assert.notEqual(headerValueProblem('x'.repeat(8193)), '');
  assert.equal(headerValueProblem('x'.repeat(8192)), '');
  assert.equal(headerValueProblem('ä'.repeat(4096)), '', 'four thousand two-byte characters are 8192 bytes');
  assert.notEqual(headerValueProblem('ä'.repeat(4097)), '');
});

// Review finding 2: the controller refuses value.chars().any(char::is_control), which is the whole
// Unicode Cc range — C0 U+0000-U+001F, DEL U+007F and the C1 block U+0080-U+009F. The old client
// check covered only C0 and DEL, so a value like U+0085 passed here and was refused by the controller.
test('header values refuse every control character the controller refuses, C0, DEL and C1 alike', () => {
  const cps = [0x00, 0x09, 0x0a, 0x0d, 0x1f, 0x7f, 0x80, 0x81, 0x85, 0x9e, 0x9f];
  for (const cp of cps) {
    assert.notEqual(headerValueProblem(`a${String.fromCodePoint(cp)}b`), '', `U+${cp.toString(16).padStart(4, '0')} is a control character`);
  }
  assert.equal(headerValueProblem('a\u00a0b'), '', 'U+00A0 (no-break space) is not a control character');
  assert.equal(headerValueProblem('plain value'), '');
});

// Review finding 3: a header named __proto__ is a valid HTTP token. Records arrive through JSON.parse,
// which makes __proto__ an own property, so the read path (Object.entries) sees it; the PUT body must
// keep it as an own entry too. A plain {} literal loses it: assigning to __proto__ hits the setter.
test('a __proto__ header round-trips: the draft reads it and the PUT body keeps it as an own entry', () => {
  const stored = JSON.parse('{"__proto__": "yes", "X-Test": "keep"}');
  assert.ok(Object.prototype.hasOwnProperty.call(stored, '__proto__'), 'JSON.parse makes it an own property');
  const p = record({headers: stored});
  const d = settingsDraft(p);
  assert.deepEqual(d.headers, [{name: '__proto__', value: 'yes'}, {name: 'X-Test', value: 'keep'}]);
  // Saving an unrelated setting must not drop the existing __proto__ header.
  d.request_timeout_secs = '30';
  const body = settingsPayload(p, d);
  assert.ok(Object.prototype.hasOwnProperty.call(body.headers, '__proto__'), '__proto__ must be an own entry of the header map');
  // The expected map is built with JSON.parse for the same reason: an object literal {'__proto__': ...}
  // sets the prototype instead of creating an own property.
  assert.deepEqual(JSON.parse(JSON.stringify(body)).headers, JSON.parse('{"__proto__": "yes", "X-Test": "keep"}'), 'the header survives serialization');
  // A draft that only adds the header does the same without a stored record.
  const fresh = settingsDraft(record());
  fresh.headers = [{name: '__proto__', value: 'added'}, {name: '', value: ''}];
  const added = settingsPayload(record(), fresh);
  assert.ok(Object.prototype.hasOwnProperty.call(added.headers, '__proto__'), 'an added __proto__ header is sent');
  assert.equal(added.headers.__proto__, 'added');
  assert.deepEqual(Object.keys(added.headers), ['__proto__'], 'the empty row is still not sent');
});

test('header names that differ only in case are refused inside one draft; every clashing row carries it', () => {
  const rows = [{name: 'X-Key', value: 'a'}, {name: 'x-key', value: 'b'}, {name: 'X-Other', value: 'c'}];
  assert.notEqual(headerDuplicateProblem('x-key', rows, 1), '', 'the second row is the duplicate');
  assert.notEqual(headerDuplicateProblem('X-Key', rows, 0), '', 'so is the first: the whole map is refused');
  assert.equal(headerDuplicateProblem('X-Other', rows, 2), '');
  assert.equal(headerDuplicateProblem('', rows, 0), '', 'empty names are not duplicates');
});

test('the numeric fields mirror the controller bounds; empty means unset, which is allowed', () => {
  assert.equal(timeoutProblem(''), '');
  assert.equal(timeoutProblem('1'), '');
  assert.equal(timeoutProblem(String(MAX_REQUEST_TIMEOUT_SECS)), '');
  for (const bad of ['0', '-1', String(MAX_REQUEST_TIMEOUT_SECS + 1), '2.5', 'abc', '1e3']) assert.notEqual(timeoutProblem(bad), '', bad);
  assert.equal(retriesProblem(''), '');
  assert.equal(retriesProblem('0'), '');
  assert.equal(retriesProblem(String(MAX_PROVIDER_RETRIES)), '');
  for (const bad of ['-1', String(MAX_PROVIDER_RETRIES + 1), '1.5', 'x']) assert.notEqual(retriesProblem(bad), '', bad);
  assert.equal(retryDelayProblem(''), '');
  assert.equal(retryDelayProblem('0'), '');
  assert.equal(retryDelayProblem(String(MAX_RETRY_BASE_DELAY_MS)), '');
  for (const bad of ['-1', String(MAX_RETRY_BASE_DELAY_MS + 1), '0.5', 'nope']) assert.notEqual(retryDelayProblem(bad), '', bad);
});

test('a context window row needs a whole number of tokens from 1 up; a model entry needs a clean id', () => {
  assert.equal(contextWindowProblem('1'), '');
  assert.equal(contextWindowProblem(String(MAX_CONTEXT_WINDOW)), '');
  for (const bad of ['', '0', '-5', '1.5', 'abc']) assert.notEqual(contextWindowProblem(bad), '', JSON.stringify(bad));
  assert.equal(modelEntryProblem('my-model_1'), '');
  for (const bad of ['', '   ', 'two words', 'cap\nability', 'capability:web_search']) assert.notEqual(modelEntryProblem(bad), '', JSON.stringify(bad));
});

test('settingsDraft reads the stored record; absent settings become an empty draft, never invented values', () => {
  const d = settingsDraft(record());
  assert.deepEqual(d.headers, []);
  assert.equal(d.request_timeout_secs, '');
  assert.equal(d.models_dev_provider, '');
  assert.equal(d.tls_skip_verify, false);
  assert.deepEqual(d.models, ['qwen']);
  const full = settingsDraft(record({
    headers: {'X-Test': 'yes'}, request_timeout_secs: 30, max_retries: 2, retry_base_delay_ms: 1000,
    context_windows: {'qwen': 32768}, modalities: {'qwen': ['text']}, reasoning_effort: {'qwen': 'low'},
    models_dev_provider: 'vllm', tls_skip_verify: true, models: ['qwen', 'capability:web_search'],
  }));
  assert.deepEqual(full.headers, [{name: 'X-Test', value: 'yes'}]);
  assert.equal(full.request_timeout_secs, '30');
  assert.deepEqual(full.context_windows, [{model: 'qwen', window: '32768'}]);
  assert.deepEqual(full.modalities, [{model: 'qwen', kinds: ['text']}]);
  assert.deepEqual(full.reasoning_effort, [{model: 'qwen', level: 'low'}]);
  assert.equal(full.models_dev_provider, 'vllm');
  assert.equal(full.tls_skip_verify, true);
  assert.deepEqual(full.models, ['qwen', 'capability:web_search']);
});

test('the PUT body sends every settings field explicitly: empty clears, unset stays null, markers and auth survive', () => {
  const p = record({auth: {type: 'inline', secret: SECRET}, models: ['qwen', 'capability:web_search']});
  const d = settingsDraft(p);
  // Untouched draft: the body clears nothing that was not set and keeps the record.
  const body = settingsPayload(p, d);
  assert.deepEqual(body.headers, {}, 'an empty header map is sent, so it clears; it is never omitted');
  assert.equal(body.request_timeout_secs, null);
  assert.equal(body.max_retries, null);
  assert.equal(body.retry_base_delay_ms, null);
  assert.deepEqual(body.context_windows, {});
  assert.deepEqual(body.modalities, {});
  assert.deepEqual(body.reasoning_effort, {});
  assert.equal(body.models_dev_provider, null);
  assert.equal(body.tls_skip_verify, false);
  assert.deepEqual(body.models, ['qwen', 'capability:web_search'], 'capability markers survive a settings save');
  assert.deepEqual(body.auth, {type: 'inline', secret: SECRET}, 'the encrypted auth is handed back, never a value');
  assert.equal(body.id, 'prv-1');
  assert.equal(body.enabled, true);
  // A filled draft is sent as the controller shapes it.
  d.headers = [{name: 'X-Test', value: 'yes'}, {name: '', value: ''}];
  d.request_timeout_secs = '30'; d.max_retries = '2'; d.retry_delay = undefined; d.retry_base_delay_ms = '1000';
  d.context_windows = [{model: 'qwen', window: '32768'}];
  d.modalities = [{model: 'qwen', kinds: ['text', 'image']}];
  d.reasoning_effort = [{model: 'qwen', level: 'high'}];
  d.models_dev_provider = '  vllm  ';
  d.tls_skip_verify = true;
  d.models = ['qwen', 'manual-one'];
  const filled = settingsPayload(p, d);
  assert.deepEqual(filled.headers, {'X-Test': 'yes'}, 'an empty row is not sent');
  assert.equal(filled.request_timeout_secs, 30);
  assert.equal(filled.max_retries, 2);
  assert.equal(filled.retry_base_delay_ms, 1000);
  assert.deepEqual(filled.context_windows, {qwen: 32768});
  assert.deepEqual(filled.modalities, {qwen: ['text', 'image']});
  assert.deepEqual(filled.reasoning_effort, {qwen: 'high'});
  assert.equal(filled.models_dev_provider, 'vllm', 'the key is trimmed');
  assert.equal(filled.tls_skip_verify, true);
  assert.deepEqual(filled.models, ['qwen', 'manual-one']);
});

test('dirty compares the draft with the stored record, ignoring order and formatting', () => {
  const p = record({headers: {'X-Other': 'no', 'X-Test': 'yes'}, request_timeout_secs: 30, models: ['qwen']});
  assert.equal(settingsDirty(p, settingsDraft(p)), false, 'an untouched draft is not dirty');
  const d = settingsDraft(p);
  d.headers = [...d.headers].reverse();
  assert.equal(settingsDirty(p, d), false, 'row order is not a change');
  d.headers = [{name: 'X-Other', value: 'no'}, {name: 'X-Test', value: 'yes'}, {name: 'X-Third', value: 'no'}];
  assert.equal(settingsDirty(p, d), true, 'a new header row is dirty');
  d.headers = [{name: 'X-Other', value: 'CHANGED'}, {name: 'X-Test', value: 'yes'}];
  assert.equal(settingsDirty(p, d), true, 'changing a value is dirty');
  d.headers = [{name: 'X-Test', value: 'yes'}];
  assert.equal(settingsDirty(p, d), true, 'removing a header is dirty');
  d.headers = [{name: 'X-Other', value: 'no'}, {name: 'X-Test', value: 'yes'}];
  assert.equal(settingsDirty(p, d), false, 'restoring after a change is clean again');
  const clean = settingsDraft(record());
  clean.request_timeout_secs = '30';
  assert.equal(settingsDirty(record(), clean), true, 'setting a timeout is dirty');
  const tls = settingsDraft(record());
  tls.tls_skip_verify = true;
  assert.equal(settingsDirty(record(), tls), true, 'flipping the TLS toggle is dirty');
  const models = settingsDraft(record());
  models.models = ['qwen', 'manual-one'];
  assert.equal(settingsDirty(record(), models), true, 'adding a manual model is dirty');
});

test('the stamp changes whenever a stored settings field changes, and not otherwise', () => {
  const p = record();
  const before = stampOf(p);
  assert.equal(stampOf(record()), before, 'an identical record has the same stamp');
  assert.notEqual(stampOf(record({tls_skip_verify: true})), before);
  assert.notEqual(stampOf(record({models: ['qwen', 'other']})), before);
  assert.notEqual(stampOf(record({headers: {'X': 'y'}})), before);
  assert.notEqual(stampOf(record({request_timeout_secs: 5})), before);
  assert.notEqual(stampOf(record({context_windows: {qwen: 1}})), before);
});

// Review finding 1: the per-model pickers (Combo) omitted disabled={locked}, so a Viewer could select
// a model and add a draft row it could never edit, remove or save. This parses the panel template and
// holds every mutating control to the same gate the rest of the panel already uses, including future ones.
test('every mutating control in the panel is gated by the locked flag, so a Viewer cannot build a draft row', () => {
  const src = readFileSync(new URL('../src/components/ProviderSettings.svelte', import.meta.url), 'utf8');
  const ast = parse(src);
  const controls = [];
  (function walk(node) {
    if (!node || typeof node !== 'object') return;
    // An <input>, <select> or <button> element, or a Combo component: the controls that change state.
    // <summary>/<details> only open the disclosure and are not mutating.
    if ((node.type === 'Element' && ['input', 'select', 'button'].includes(node.name)) || (node.type === 'InlineComponent' && node.name === 'Combo')) controls.push(node);
    for (const key of Object.keys(node)) {
      const v = node[key];
      if (Array.isArray(v)) v.forEach(walk);
      else if (v && typeof v === 'object' && v.type) walk(v);
    }
  })(ast.html);
  assert.ok(controls.length >= 20, `the panel audit found ${controls.length} mutating controls; the walk missed something`);
  const label = node => node.attributes?.find(a => typeof a.name === 'string' && a.name.startsWith('data-'))?.name ?? `at offset ${node.start}`;
  const referencesLocked = expr => {
    let hit = false;
    (function scan(n) {
      if (!n || typeof n !== 'object' || hit) return;
      if (n.type === 'Identifier' && n.name === 'locked') hit = true;
      for (const key of Object.keys(n)) {
        const v = n[key];
        if (Array.isArray(v)) v.forEach(scan);
        else if (v && typeof v === 'object' && v.type) scan(v);
      }
    })(expr);
    return hit;
  };
  for (const node of controls) {
    const attr = (node.attributes ?? []).find(a => a.name === 'disabled');
    const where = `${node.name} (${label(node)})`;
    assert.ok(attr, `${where} must carry disabled={locked} so a Viewer cannot mutate the draft`);
    const chunks = Array.isArray(attr.value) ? attr.value : [];
    const gated = chunks.some(chunk => chunk.type === 'MustacheTag' && referencesLocked(chunk.expression));
    assert.ok(gated, `${where} has a disabled attribute that does not reference locked`);
  }
});