// t_1b3d0413: the pure adapter for MCP credential bindings. The controller contract comes from
// crates/harness/src/server/openapi_schemas.json (McpSecretStatus, McpSecretPut, McpSecretRotate)
// and the validation rules from crates/harness/src/mcp_secrets.rs + secret_store.rs.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {normalizeStatus, headerProblem, valueProblem, scopeLabel, mcpSecretPath, mcpSecretRotatePath, MAX_SECRET_BYTES, MAX_HEADER_BYTES} from '../src/lib/mcpSecrets.js';
import {roleNeed, requiredRole} from './fixtures/controller-role-lookup.js';

const at = '2026-01-01T00:00:00Z';
const NONE = {present: false, state: null, header: null, endpoint: null, scope: null, stale: false, created_at: null, updated_at: null};
const ACTIVE = {present: true, state: 'active', header: 'Authorization', endpoint: 'https://mcp.acme.example/mcp', scope: 'user', stale: false, created_at: at, updated_at: at};
const REMOVED = {...NONE, present: false, state: 'removed', header: 'Authorization', endpoint: 'https://mcp.acme.example/mcp', scope: 'user', created_at: at, updated_at: at};

// ---- the role matrix the UI gates by (the fixture is regenerated from the controller's catalogue) ----
test('the controller lets every role read the binding and only Admin or Owner write it', () => {
  assert.equal(requiredRole('GET', '/mcp/id/secret'), 'viewer');
  for (const [m, p] of [['PUT', '/mcp/id/secret'], ['POST', '/mcp/id/secret/rotate'], ['DELETE', '/mcp/id/secret']]) {
    assert.equal(requiredRole(m, p), 'admin', `${m} ${p}`);
    assert.equal(roleNeed('viewer', m, p), 'admin');
    assert.equal(roleNeed('operator', m, p), 'admin');
    assert.equal(roleNeed('admin', m, p), '');
    assert.equal(roleNeed('owner', m, p), '');
  }
  assert.equal(roleNeed('viewer', 'GET', '/mcp/id/secret'), '');
});

// ---- normalizeStatus: the honest UI state, never invented ----
test('normalizeStatus maps the four honest states', () => {
  assert.deepEqual(normalizeStatus(NONE), {ok: true, view: {kind: 'none', ...NONE}});
  assert.equal(normalizeStatus(ACTIVE).view.kind, 'active');
  assert.equal(normalizeStatus({...ACTIVE, stale: true}).view.kind, 'stale');
  assert.equal(normalizeStatus(REMOVED).view.kind, 'removed');
});

test('normalizeStatus refuses a broken shape instead of guessing', () => {
  for (const bad of [null, undefined, {}, [], 'active', 7,
    {...NONE, present: 'yes'}, {...NONE, stale: 'no'}, {...NONE, state: 'enabled'}, {...NONE, state: undefined},
    {...NONE, header: 5}, {...NONE, created_at: {}},
    // contradictions the controller never sends
    {...NONE, present: true}, {...ACTIVE, present: false}, {...REMOVED, present: true}, {...REMOVED, stale: true},
    // an active binding without its declared identity is not displayable
    {...ACTIVE, header: null}, {...ACTIVE, endpoint: null}]) {
    assert.equal(normalizeStatus(bad).ok, false, JSON.stringify(bad));
  }
});

// ---- headerProblem: the client mirror of mcp_secrets::validate_header ----
test('the header name must be one RFC 7230 token of at most 256 bytes', () => {
  for (const ok of ['Authorization', 'X-API-Key', 'x-custom-header', 'X9', '!#$%&\'*+-.^_`|~', 'a'.repeat(MAX_HEADER_BYTES)]) {
    assert.equal(headerProblem(ok), '', ok);
  }
  for (const bad of ['', '   ', 'Bad Header', 'bad:header', 'bad/header', 'bad(header)', 'bad"header', 'bad,header', 'bad;header', 'bad=name',
    'a'.repeat(MAX_HEADER_BYTES + 1), 'é'.repeat(129)]) { // 258 UTF-8 bytes
    assert.ok(headerProblem(bad), JSON.stringify(bad));
  }
  // RFC 7230 tokens are ASCII-only: a multibyte name is refused even under the byte limit.
  assert.ok(headerProblem('é'.repeat(128)), 'é is not a token char');
});

// ---- valueProblem: the client mirror of the binding write rules ----
test('the secret value is nonempty, NUL-free and at most 32768 bytes', () => {
  assert.equal(valueProblem('s3cret'), '');
  assert.equal(valueProblem('a'.repeat(MAX_SECRET_BYTES)), '');
  assert.equal(valueProblem('é'.repeat(MAX_SECRET_BYTES / 2)), ''); // multibyte counted in bytes
  for (const bad of ['', 'a\0b', 'a'.repeat(MAX_SECRET_BYTES + 1), 'é'.repeat(MAX_SECRET_BYTES / 2 + 1), null, undefined]) {
    assert.ok(valueProblem(bad), JSON.stringify(bad));
  }
});

// ---- scopeLabel and the request paths ----
test('the recorded scope reads as plain text and never as a manual ID', () => {
  assert.equal(scopeLabel('user'), 'user (every project)');
  assert.equal(scopeLabel('', ), 'user (every project)');
  assert.equal(scopeLabel('project:prj12345678-90ab', id => 'Acme', () => 'short'), 'project Acme');
  assert.equal(scopeLabel('project:prj12345678-90ab', () => '', x => String(x).slice(0, 8)), 'project prj12345');
  assert.equal(scopeLabel('weird'), 'weird');
});

test('the paths are the controller routes with the ID encoded once', () => {
  assert.equal(mcpSecretPath('ext-m1'), '/mcp/ext-m1/secret');
  assert.equal(mcpSecretRotatePath('ext-m1'), '/mcp/ext-m1/secret/rotate');
  assert.equal(mcpSecretPath('a/b c'), '/mcp/a%2Fb%20c/secret');
});