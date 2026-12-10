import test from 'node:test';
import assert from 'node:assert/strict';
import {approvalBody} from '../src/lib/agentChangeReview.js';
import {exactExtensionReview, isExtensionChange, sourceLines} from '../src/lib/extensionChangeReview.js';

const hash = 'a'.repeat(64);
const digest = 'b'.repeat(64);
const revision = 'c'.repeat(40);

// The exact nine-key preview shape the controller builds, per lifecycle kind.
function skillAdd(overrides = {}) {
  return {
    kind: 'skill_add', name: 'my-skill', scope: 'project', project_id: 'prj-1',
    before_revision: hash,
    source: {kind: 'hub', source_id: 'src-1', entry_id: 'entry-1'},
    content_digest: digest, before: null,
    after: {id: 'ext-1', kind: 'skill', name: 'my-skill', source: 'proposal:hub:src-1:entry-1', scope: 'user', status: 'available', trusted: false, config: {instructions: 'Do the thing', files: {}}, note: '', installed_at: null},
    ...overrides
  };
}
function skillRemove(overrides = {}) {
  return {
    kind: 'skill_remove', name: 'my-skill', scope: 'global', project_id: null,
    before_revision: hash, source: null, content_digest: null,
    before: {id: 'ext-1', kind: 'skill', name: 'my-skill', source: 'created', scope: 'user', status: 'available', trusted: false, config: {instructions: 'x', files: {}}, note: '', installed_at: null},
    after: null, ...overrides
  };
}
function mcpAdd(overrides = {}) {
  return {
    kind: 'mcp_add', name: 'my-mcp', scope: 'global', project_id: null,
    before_revision: hash, source: {kind: 'http', url: 'https://mcp.example.com/v1'},
    content_digest: digest, before: null,
    after: {id: 'ext-2', kind: 'mcp', name: 'my-mcp', source: 'proposal:mcp', scope: 'user', status: 'available', trusted: false, config: {url: 'https://mcp.example.com/v1'}, note: '', installed_at: null},
    ...overrides
  };
}
function pluginAdd(overrides = {}) {
  return {
    kind: 'plugin_add', name: 'my-plugin', scope: 'global', project_id: null,
    before_revision: hash, source: {kind: 'local', path: '/srv/packages/my-plugin'},
    content_digest: digest, before: null,
    after: {
      manifest: {id: 'my-plugin', name: 'My Plugin', version: '1.0.0', description: '', capabilities: [], scope: {type: 'global'}, settings: []},
      config: {}, enabled: false, trusted: false, status: 'proposed',
      package: {runtime: 'lua', revision: digest, artifact_sha256: 'd'.repeat(64), requested_capabilities: [], panels: []}
    },
    ...overrides
  };
}
function pluginRemove(overrides = {}) {
  const add = pluginAdd();
  return {
    kind: 'plugin_remove', name: 'my-plugin', scope: 'global', project_id: null,
    before_revision: hash, source: null, content_digest: null,
    before: {...add.after, enabled: true, trusted: true, status: 'enabled'},
    after: null, ...overrides
  };
}
function row(tool, proposal, overrides = {}) {
  return {id: 'req-1', agent: 'orchestrator', tool, state: 'pending', created_at: '2026-12-10T00:00:00Z', arguments_hash: hash, proposal, ...overrides};
}
const review = (tool, proposal, rowOverrides = {}, options) => exactExtensionReview(row(tool, proposal, rowOverrides), 'req-1', tool, options);

test('the nine proposal tools are recognised and no other tool is', () => {
  for (const tool of ['skill_add', 'skill_create', 'skill_import', 'skill_remove', 'mcp_add', 'mcp_remove', 'plugin_add', 'plugin_import', 'plugin_remove'])
    assert.equal(isExtensionChange(tool), true, tool);
  for (const tool of ['agent_edit', 'agent_delete', 'agent_create', 'bash', 'skill_manage', ''])
    assert.equal(isExtensionChange(tool), false, tool);
});

test('a reviewed hub skill add normalizes to an honest staging review', () => {
  const result = review('skill_add', skillAdd());
  assert.equal(result?.hash, hash);
  assert.equal(result?.domain, 'skill');
  assert.equal(result?.action, 'add');
  assert.equal(result?.scope, 'project');
  assert.equal(result?.projectId, 'prj-1');
  assert.deepEqual(result?.source, {kind: 'hub', sourceId: 'src-1', entryId: 'entry-1'});
  assert.equal(result?.contentDigest, digest);
  assert.equal(result?.beforeRevision, hash);
  assert.equal(result?.plugin, null);
  assert.deepEqual(JSON.parse(result.text), skillAdd());
});

test('a created skill and a pinned remote import normalize their own sources', () => {
  const created = review('skill_create', skillAdd({scope: 'global', project_id: null, source: {kind: 'created'}}));
  assert.deepEqual(created?.source, {kind: 'created'});
  const git = review('skill_import', skillAdd({scope: 'global', project_id: null, source: {kind: 'remote_git', url: 'https://github.com/org/repo.git', revision}}));
  assert.deepEqual(git?.source, {kind: 'remote_git', url: 'https://github.com/org/repo.git', revision});
  const archive = review('skill_import', skillAdd({scope: 'global', project_id: null, source: {kind: 'remote_archive', url: 'https://example.com/SKILL.md', sha256: digest}}));
  assert.deepEqual(archive?.source, {kind: 'remote_archive', url: 'https://example.com/SKILL.md', sha256: digest});
});

test('an MCP http and stdio add normalize; stdio keeps env NAMES only', () => {
  const http = review('mcp_add', mcpAdd());
  assert.deepEqual(http?.source, {kind: 'http', url: 'https://mcp.example.com/v1'});
  const stdio = review('mcp_add', mcpAdd({
    source: {kind: 'stdio', command: 'my-mcp-server', args: ['--verbose'], env_names: ['API_TOKEN', 'HOME']},
    after: {id: 'ext-2', kind: 'mcp', name: 'my-mcp', source: 'proposal:mcp', scope: 'user', status: 'available', trusted: false, config: {command: 'my-mcp-server'}, note: '', installed_at: null}
  }));
  assert.deepEqual(stdio?.source, {kind: 'stdio', command: 'my-mcp-server', args: ['--verbose'], envNames: ['API_TOKEN', 'HOME']});
  // The rendered source never carries an environment value, only names.
  const lines = sourceLines(stdio.source).map(line => line.value).join('\n');
  assert.match(lines, /API_TOKEN, HOME/);
  assert.doesNotMatch(lines, /secret|token=/i);
});

test('a plugin add and a pinned plugin import expose manifest id, scope and runtime', () => {
  const local = review('plugin_add', pluginAdd());
  assert.deepEqual(local?.source, {kind: 'local', path: '/srv/packages/my-plugin'});
  assert.deepEqual(local?.plugin, {id: 'my-plugin', scope: 'global', runtime: 'lua'});
  const imported = review('plugin_import', pluginAdd({source: {kind: 'remote_git', url: 'https://github.com/org/plugin.git', revision}}));
  assert.deepEqual(imported?.source, {kind: 'remote_git', url: 'https://github.com/org/plugin.git', revision});
  assert.equal(imported?.plugin?.id, 'my-plugin');
});

test('removals bind the exact stored record and carry no source or content digest', () => {
  for (const [tool, proposal] of [['skill_remove', skillRemove()], ['mcp_remove', mcpAdd({kind: 'mcp_remove', source: null, content_digest: null, before: mcpAdd().after, after: null})], ['plugin_remove', pluginRemove()]]) {
    const result = review(tool, proposal);
    assert.equal(result?.action, 'remove', tool);
    assert.equal(result?.source, null, tool);
    assert.equal(result?.contentDigest, null, tool);
    assert.equal(result?.beforeRevision, hash, tool);
  }
});

test('a tampered, wrong-kind, malformed or mismatched preview fails closed', () => {
  // Wrong preview kind for the tool, wrong scope, bad scope/project agreement.
  assert.equal(review('skill_add', skillAdd({kind: 'mcp_add'})), null);
  assert.equal(review('skill_add', skillAdd({scope: 'user'})), null);
  assert.equal(review('skill_add', skillAdd({scope: 'global', project_id: 'prj-1'})), null);
  assert.equal(review('skill_add', skillAdd({scope: 'project', project_id: null})), null);
  // Bad digests, empty name, wrong key count, bad request hash, wrong state.
  assert.equal(review('skill_add', skillAdd({before_revision: 'nope'})), null);
  assert.equal(review('skill_add', skillAdd({before_revision: 'C'.repeat(64)})), null);
  assert.equal(review('skill_add', skillAdd({content_digest: 'short'})), null);
  assert.equal(review('skill_add', skillAdd({name: '  '})), null);
  assert.equal(review('skill_add', {...skillAdd(), extra: true}), null);
  assert.equal(review('skill_add', skillAdd(), {arguments_hash: 'nope'}), null);
  assert.equal(review('skill_add', skillAdd(), {state: 'denied'}), null);
  assert.equal(review('skill_add', skillAdd(), {id: 'other'}), null);
  assert.equal(review('skill_add', skillAdd(), {tool: 'mcp_add'}), null);
  // Wrong source shape for the tool: an add cannot carry a remote source, an import cannot carry a hub source.
  assert.equal(review('skill_add', skillAdd({source: {kind: 'remote_git', url: 'https://x.test/r.git', revision}})), null);
  assert.equal(review('skill_import', skillAdd({source: {kind: 'hub', source_id: 's', entry_id: 'e'}})), null);
  // A moving git ref is not a full SHA.
  assert.equal(review('skill_import', skillAdd({source: {kind: 'remote_git', url: 'https://x.test/r.git', revision: 'main'}})), null);
  // Tampered staged record: wrong kind, wrong name, missing config.
  assert.equal(review('skill_add', skillAdd({after: {...skillAdd().after, kind: 'mcp'}})), null);
  assert.equal(review('skill_add', skillAdd({after: {...skillAdd().after, name: 'other'}})), null);
  const noConfig = {...skillAdd().after};
  delete noConfig.config;
  assert.equal(review('skill_add', skillAdd({after: noConfig})), null);
  // A remove must not stage a record.
  assert.equal(review('skill_remove', skillRemove({after: skillRemove().before})), null);
  // A plugin add must stage forward: proposed, untrusted, disabled, manifest id = name.
  assert.equal(review('plugin_add', pluginAdd({after: {...pluginAdd().after, enabled: true}})), null);
  assert.equal(review('plugin_add', pluginAdd({after: {...pluginAdd().after, trusted: true}})), null);
  assert.equal(review('plugin_add', pluginAdd({after: {...pluginAdd().after, status: 'available'}})), null);
  assert.equal(review('plugin_add', pluginAdd({after: {...pluginAdd().after, manifest: {...pluginAdd().after.manifest, id: 'other'}}})), null);
  // stdio env names must be nonblank strings.
  assert.equal(review('mcp_add', mcpAdd({source: {kind: 'stdio', command: 'c', args: [], env_names: ['']}})), null);
});

test('a decided row passes only when explicitly asked for', () => {
  const decided = {...row('skill_add', skillAdd()), state: 'approved'};
  assert.equal(exactExtensionReview(decided, 'req-1', 'skill_add'), null);
  assert.ok(exactExtensionReview(decided, 'req-1', 'skill_add', {decided: true}));
});

test('an exact extension review hash authorizes one decision, never a session or project grant', () => {
  assert.deepEqual(approvalBody('skill_add', 'approve', 'once', hash), {remember: 'once', reviewed_hash: hash});
  assert.deepEqual(approvalBody('plugin_remove', 'approve', undefined, hash), {reviewed_hash: hash});
  for (const remember of ['session', 'project'])
    assert.throws(() => approvalBody('mcp_add', 'approve', remember, hash));
  assert.throws(() => approvalBody('skill_add', 'approve', 'once', undefined));
  assert.deepEqual(approvalBody('skill_add', 'deny'), {});
});

test('source lines describe each source honestly and escape control characters', () => {
  assert.deepEqual(sourceLines(null), []);
  assert.deepEqual(sourceLines({kind: 'created'}), [{label: 'Source', value: 'Content authored for this proposal'}]);
  assert.match(sourceLines({kind: 'local', path: '/srv/a\u200bb'}).map(l => l.value).join(), /a\\u200bb/);
  const stdio = sourceLines({kind: 'stdio', command: 'srv', args: ['--x'], envNames: ['TOKEN']});
  assert.deepEqual(stdio.map(l => l.label), ['Source', 'Command', 'Arguments', 'Environment variable names']);
});