// One shared fake controller for the browser suites (architecture D).
//
// Suites register fixtures by operation: the method and path template of the controller's route catalogue
// (crates/harness/src/server/openapi.json, generated from the catalogue). Every fake response is validated
// against that operation's response schema before the page sees it:
//   - an operation that is not in the catalogue fails at registration;
//   - a status the operation does not declare fails;
//   - a JSON body with a missing required field, a wrong type or an extra field fails.
// Object schemas without an explicit `additionalProperties` are closed (extra fields fail). Schemas that the
// catalogue leaves open (`{}` or `additionalProperties: true`) accept any JSON value, as the controller does.
// A failure names the suite, the operation and the JSON path, and fails the test (lib.cjs points `state.current` at the running test).
//
// Usage in a test:
//   const fake = controller(t.page, 'm729');          // or a browser context, or another page of the test
//   await fake.route('GET /api/queue', (route, req) => json(route, {items: []}));
//   await fake.route(['GET /api/providers', 'POST /api/providers'], handler);       // one handler, several operations
//   await fake.route({op: 'GET /api/cards/{card}', params: {card: id}}, handler);   // one concrete card only
//   await fake.route('GET /api/board', handler, {url: /\/api\/board\?/});          // narrowed by a glob or RegExp (a query)
//   await fake.route({op: 'GET /api/sessions', when: url => url.searchParams.has('project')}, handler);
// The handler gets a route with the Playwright `Route` methods. `fulfill` validates. `continue` and `fallback` pass
// the request on to the next handler and finally to the real (scratch) controller, so the harness write guard still
// applies; `fetch` reads the real controller (GET only unless ALLOW_WRITES=1). `route.op` and `route.params` name the
// matched operation. The second handler argument is the Playwright request, as in page.route.
const fs = require('node:fs');
const path = require('node:path');
const Ajv2020 = require('ajv/dist/2020').default;
const addFormats = require('ajv-formats').default;

const SPEC_PATH = process.env.ENTROPY_OPENAPI || path.join(__dirname, '../../../crates/harness/src/server/openapi.json');
const METHODS = ['get', 'post', 'put', 'patch', 'delete'];

class ContractError extends Error {}

// ---- catalogue ----
function loadCatalogue(spec) {
  const ops = [];
  for (const [template, item] of Object.entries(spec.paths)) {
    const segs = template.split('/').slice(1);
    for (const m of METHODS) {
      if (!item[m]) continue;
      ops.push({method: m.toUpperCase(), template, segs, literal: segs.filter(s => !s.startsWith('{')).length, key: `${m.toUpperCase()} ${template}`, responses: item[m].responses || {}});
    }
  }
  // The controller's order: literal paths before templates that also match them (docs/adr/0003).
  ops.sort((a, b) => b.literal - a.literal || a.template.localeCompare(b.template));
  return ops;
}

function matchPath(op, pathname) {
  const segs = pathname.split('/').slice(1);
  if (segs.length !== op.segs.length) return null;
  const params = {};
  for (let i = 0; i < segs.length; i++) {
    const s = op.segs[i];
    if (s.startsWith('{')) { if (!segs[i]) return null; params[s.slice(1, -1)] = decodeURIComponent(segs[i]); } else if (s !== segs[i]) return null;
  }
  return params;
}

// ---- strict schemas ----
// Inline every $ref (the catalogue has no recursive shapes; a cycle is reported) and close object schemas.
// Members of allOf stay open, and the allOf owner gets `unevaluatedProperties: false`, so the union of the
// members' properties is allowed and nothing else.
function strictSchema(schema, components, seen = [], inAllOf = false) {
  if (Array.isArray(schema)) return schema.map(s => strictSchema(s, components, seen));
  if (!schema || typeof schema !== 'object') return schema;
  if (schema.$ref) {
    const name = schema.$ref.replace('#/components/schemas/', '');
    if (seen.includes(name)) throw new ContractError(`recursive schema ${seen.concat(name).join(' -> ')}`);
    const target = components[name];
    if (!target) throw new ContractError(`unknown schema ${schema.$ref}`);
    const {$ref, ...rest} = schema;
    const inner = strictSchema(target, components, seen.concat(name), inAllOf);
    return Object.keys(rest).length ? {allOf: [inner], ...rest} : inner;
  }
  const out = {};
  for (const [k, v] of Object.entries(schema)) {
    if (k === 'properties') out[k] = Object.fromEntries(Object.entries(v).map(([p, s]) => [p, strictSchema(s, components, seen)]));
    else if (k === 'allOf') out[k] = v.map(s => strictSchema(s, components, seen, true));
    else if (k === 'anyOf' || k === 'oneOf') out[k] = v.map(s => strictSchema(s, components, seen, inAllOf));
    else if (k === 'items' || k === 'additionalProperties' || k === 'not') out[k] = typeof v === 'object' ? strictSchema(v, components, seen) : v;
    else out[k] = v;
  }
  const open = 'additionalProperties' in out || 'unevaluatedProperties' in out || 'patternProperties' in out;
  if (!open && !inAllOf && (out.properties || out.allOf)) out.unevaluatedProperties = false;
  return out;
}

function buildValidator(spec) {
  const ajv = new Ajv2020({allErrors: true, strict: true, strictTypes: false, strictRequired: false, allowUnionTypes: true});
  addFormats(ajv);
  ajv.addFormat('password', true);
  const components = spec.components?.schemas ?? {};
  const cache = new Map();
  return (key, schema) => {
    if (!cache.has(key)) cache.set(key, ajv.compile(strictSchema(schema, components)));
    return cache.get(key);
  };
}

// JSON path of an ajv error: $.items[0].name, and the extra or missing field named.
function jsonPath(e) {
  let p = '$' + e.instancePath.split('/').slice(1).map(s => s.replace(/~1/g, '/').replace(/~0/g, '~')).map(s => /^\d+$/.test(s) ? `[${s}]` : `.${s}`).join('');
  if (e.keyword === 'unevaluatedProperties' || e.keyword === 'additionalProperties') return `${p}.${e.params.unevaluatedProperty ?? e.params.additionalProperty}: extra field`;
  if (e.keyword === 'required') return `${p}.${e.params.missingProperty}: missing required field`;
  return `${p}: ${e.message}`;
}

// Known gaps of the catalogue (catalogue-gaps.json): properties and media types the controller sends but openapi.json
// does not declare yet. Each entry cites its Rust source. They are added to a copy of the spec before validation.
const GAPS_PATH = path.join(__dirname, 'catalogue-gaps.json');
function gapTarget(schemas, where) {
  const [name, ...nested] = where.split('.');
  let s = schemas[name];
  if (!s) throw new ContractError(`catalogue-gaps.json: unknown schema ${name}`);
  if (s.allOf) s = s.allOf.at(-1);
  for (const n of nested) { s = s.properties?.[n]; if (!s) throw new ContractError(`catalogue-gaps.json: ${where} has no object property ${n}`); }
  return s;
}
function applyGaps(spec, gaps) {
  const out = structuredClone(spec);
  for (const [where, props] of Object.entries(gaps.properties ?? {})) {
    const target = gapTarget(out.components.schemas, where);
    for (const [prop, gap] of Object.entries(props)) (target.properties ??= {})[prop] = gap.schema;
  }
  for (const [key, codes] of Object.entries(gaps.content ?? {})) {
    const [method, template] = key.split(' ');
    const op = out.paths[template]?.[method.toLowerCase()];
    if (!op) throw new ContractError(`catalogue-gaps.json: unknown operation ${key}`);
    for (const [code, types] of Object.entries(codes)) for (const ct of Object.keys(types)) op.responses[code].content[ct] = {schema: {type: 'string'}};
  }
  return out;
}

let shared;
function catalogue() {
  if (!shared) {
    const raw = JSON.parse(fs.readFileSync(SPEC_PATH, 'utf8'));
    const gaps = JSON.parse(fs.readFileSync(GAPS_PATH, 'utf8'));
    const spec = applyGaps(raw, gaps);
    shared = {raw, gaps, spec, ops: loadCatalogue(spec), validator: buildValidator(spec)};
  }
  return shared;
}

// The operation that the controller dispatches for this method and path (null when there is none).
function resolve(method, pathname) {
  for (const op of catalogue().ops) {
    if (op.method !== method) continue;
    const params = matchPath(op, pathname);
    if (params) return {op, params};
  }
  return null;
}

// Find a registration entry: 'GET /api/x/{id}' (template, any parameter names) or 'GET /api/x/abc' (concrete path).
function findOp(entry, suite) {
  const m = /^(GET|POST|PUT|PATCH|DELETE) (\/api\/\S*)$/.exec(entry);
  if (!m) throw new ContractError(`fake controller (${suite}): "${entry}" is not "METHOD /api/path"`);
  const [, method, p] = m;
  const norm = s => s.replace(/\{[^}]+\}/g, '{}');
  const byTemplate = catalogue().ops.find(o => o.method === method && norm(o.template) === norm(p));
  if (byTemplate) return {op: byTemplate, fixed: null};
  if (!p.includes('{')) { const r = resolve(method, p); if (r) return {op: r.op, fixed: r.params}; }
  throw new ContractError(`fake controller (${suite}): unknown operation ${entry}: it is not in the controller's route catalogue`);
}

// Validate one fake response. Returns a list of problems (empty when valid).
function check(op, status, contentType, body) {
  const problems = [];
  const r = op.responses;
  const code = String(status);
  const declared = r[code] ?? (status >= 200 && status < 300 ? r['2XX'] : undefined) ?? (status >= 400 ? r.default : undefined);
  if (!declared) return [`status ${status} is not declared (declared: ${Object.keys(r).join(', ')})`];
  const content = declared.content;
  if (!content) {
    if (body != null && String(body).length) problems.push(`status ${status} has no body, but the fake sends one`);
    return problems;
  }
  const ct = (contentType || '').split(';')[0].trim().toLowerCase();
  const media = content[ct];
  if (!media) return [`content type "${ct || '(none)'}" is not declared for status ${status} (declared: ${Object.keys(content).join(', ')})`];
  if (ct !== 'application/json') return problems; // text, streams and images: the schema is a string, any bytes do
  let value;
  try { value = typeof body === 'string' ? JSON.parse(body) : Buffer.isBuffer(body) ? JSON.parse(body.toString('utf8')) : body; } catch (e) { return [`body is not JSON: ${e.message}`]; }
  const validate = catalogue().validator(`${op.key} ${code} ${ct}`, media.schema ?? {});
  if (!validate(value)) for (const e of validate.errors) problems.push(jsonPath(e));
  return problems;
}

// Validate a fixture outside a browser (unit tests, and suites that build a body ahead of time).
function validateFixture(entry, status, body, {suite = 'fixture', contentType = 'application/json'} = {}) {
  const {op} = findOp(entry, suite);
  const problems = check(op, status, contentType, typeof body === 'string' ? body : JSON.stringify(body));
  return problems.map(p => `fake controller (${suite}): ${op.key} -> ${status}: ${p}`);
}

// Contract failures go to the running test (lib.cjs sets `current` before each test and fails the test when it is not empty).
const state = {current: null, suite: null};
// "m729" for a suite's own fixture, "m729 via orchestrator" for a helper fixture of another suite file.
const who = suite => state.suite && state.suite !== suite ? `${state.suite} via ${suite}` : suite;
const fakes = new WeakMap();
// The fake for one page or browser context. Registrations go to that target; failures go to the running test.
function controller(target, suite) {
  if (!target || typeof target.route !== 'function') throw new ContractError(`fake controller (${suite}): the target must be a page or a browser context`);
  let perTarget = fakes.get(target);
  // Registrations are per target, so a suite can remove a fixture that a helper of another suite file registered.
  if (!perTarget) fakes.set(target, perTarget = {bySuite: new Map(), handles: new Map()});
  const {bySuite, handles} = perTarget;
  if (bySuite.has(suite)) return bySuite.get(suite);
  const on = target;
  const allowWrites = process.env.ALLOW_WRITES === '1';
  const fail = msg => { (state.current ?? (state.current = [])).push(msg); return msg; };

  function wrap(route, req) {
    const fulfill = async (opts = {}) => {
      let {status = 200, contentType, body, json: js, headers = {}} = opts;
      if (opts.response) { // fulfill({response}) after a real fetch: validate what is sent on
        status = opts.status ?? opts.response.status();
        contentType = contentType ?? opts.response.headers()['content-type'];
        if (body === undefined && js === undefined) body = await opts.response.body();
      }
      if (js !== undefined) { body = JSON.stringify(js); contentType = contentType ?? 'application/json'; }
      if (opts.path) body = fs.readFileSync(opts.path);
      contentType = contentType ?? headers['content-type'] ?? headers['Content-Type'] ?? (opts.path ? '' : 'text/plain');
      const problems = check(req.op, status, contentType, body);
      for (const p of problems) fail(`fake controller (${who(suite)}): ${req.op.key} -> ${status}: ${p}`);
      return route.fulfill(opts);
    };
    return {
      request: () => route.request(),
      op: req.op, params: req.params,
      fulfill,
      continue: (o) => route.fallback(o),
      fallback: (o) => route.fallback(o),
      abort: (code) => route.abort(code),
      fetch: async (o) => {
        const m = (o?.method ?? req.method).toUpperCase();
        if (m !== 'GET' && !allowWrites) { fail(`fake controller (${who(suite)}): ${req.op.key}: a fake read the real controller with ${m} while writes are blocked`); throw new ContractError('write blocked'); }
        return route.fetch(o);
      },
      get _route() { return route; }
    };
  }

  // opts.url narrows the fixture to URLs that also match this Playwright glob or RegExp (a query, one concrete ID).
  async function register(entries, handler, opts = {}) {
    const {url: narrow, ...routeOpts} = opts;
    const list = (Array.isArray(entries) ? entries : [entries]).map(e => typeof e === 'string' ? {op: e} : e);
    const targets = list.map(e => ({...findOp(e.op, suite), params: e.params, when: e.when}));
    // With opts.url, Playwright matches the narrowing glob or RegExp itself and the handler still checks the operation.
    const matchUrl = narrow !== undefined ? narrow : url => {
      if (!url.pathname.startsWith('/api/')) return false;
      return targets.some(x => { const p = matchPath(x.op, url.pathname); return p && ok(x, p, url); });
    };
    const ok = (x, p, url) => (!x.fixed || Object.entries(x.fixed).every(([k, v]) => p[k] === v))
      && (!x.params || Object.entries(x.params).every(([k, v]) => v instanceof RegExp ? v.test(p[k]) : p[k] === v))
      && (!x.when || x.when(url));
    const fn = async route => {
      const request = route.request(), url = new URL(request.url()), method = request.method();
      // The controller's own order decides the operation, so a literal path never reaches a template's fixture.
      const real = resolve(method, url.pathname);
      const hit = real && targets.find(x => x.op === real.op && ok(x, real.params, url));
      if (!hit) return route.fallback();
      const req = {method, url, path: url.pathname, params: real.params, op: real.op};
      try { return await handler(wrap(route, req), request); } catch (e) {
        if (!(e instanceof ContractError)) throw e;
        return route.abort('failed').catch(() => {});
      }
    };
    const id = Symbol(list.map(e => e.op).join(','));
    handles.set(id, {matchUrl, fn, keys: targets.map(x => x.op.key).sort().join('|')});
    await on.route(matchUrl, fn, routeOpts);
    return id;
  }

  const api = {
    suite,
    /** Register a fixture for one or more operations. Later registrations run first (Playwright order). */
    route: (entries, handler, opts) => register(entries, handler, opts),
    /** Remove a registration: the id returned by route, or every registration made with exactly these operations. */
    async unroute(which) {
      const keys = typeof which === 'symbol' ? null : [...new Set((Array.isArray(which) ? which : [which]).map(e => findOp(e, suite).op.key))].sort().join('|');
      // As page.unroute: removing a fixture that is not registered does nothing (tests clear before they register).
      for (const [id, h] of [...handles]) if (keys ? h.keys === keys : id === which) { handles.delete(id); await on.unroute(h.matchUrl, h.fn); }
    },
    /** Shorthand: answer one operation with a fixed JSON body. */
    json: (entries, body, status = 200) => register(entries, (route) => route.fulfill({status, contentType: 'application/json', body: JSON.stringify(typeof body === 'function' ? body() : body)})),
  };
  bySuite.set(suite, api);
  return api;
}

module.exports = {controller, state, gapTarget, validateFixture, resolve, ContractError, strictSchema, catalogue};
