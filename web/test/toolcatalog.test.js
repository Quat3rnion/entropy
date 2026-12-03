import {test} from 'node:test';
import assert from 'node:assert/strict';
import {wildcard, legacyMatch, matcher, isPattern, matchingNames, catalogueOptions, matchSummary, pickerMatches, customEntry, splitNames} from '../src/lib/toolcatalog.js';
import {evaluatePermission, toolsOf, agentToForm} from '../src/lib/orchestrator.js';

// Cases from crates/harness/src/tool_permissions.rs (doc comment of `wildcard`, LegacyRule::matches) and the controller tests in
// crates/harness/tests/m67_permission_rules.rs. The JS mirror must give the same answer for each.
test('wildcard: whole-value match; * crosses path separators; ? is exactly one character (tool_permissions.rs)', () => {
  // m67 path_globs_match_normalized_paths_last_match_wins_and_batch_checks_resources
  assert.ok(wildcard('src/**', 'src/a.rs')); assert.ok(wildcard('src/**', 'src/private/deep/x.rs'));
  assert.ok(wildcard('src/?.rs', 'src/a.rs')); assert.ok(!wildcard('src/?.rs', 'src/ab.rs')); assert.ok(!wildcard('src/?.rs', 'src/.rs'));
  assert.ok(wildcard('src/private/*', 'src/private/a/b.rs'), '* crosses /');
  // m67 command_host_mcp_and_skill_rules_gate_the_actual_call
  assert.ok(wildcard('docs-?', 'docs-a')); assert.ok(!wildcard('docs-?', 'docs-ab'));
  assert.ok(wildcard('lookup*', 'lookup_item')); assert.ok(!wildcard('lookup*', 'status'));
  assert.ok(wildcard('deploy-*', 'deploy-prod')); assert.ok(wildcard('git push*', 'git push --force'));
  // whole value, not a substring
  assert.ok(!wildcard('read', 'read_file')); assert.ok(!wildcard('ead*', 'read')); assert.ok(wildcard('*ead*', 'read'));
  // empty strings and stars only
  assert.ok(wildcard('', '')); assert.ok(!wildcard('', 'a')); assert.ok(wildcard('*', '')); assert.ok(wildcard('**', 'abc')); assert.ok(!wildcard('?', ''));
  // backtracking
  assert.ok(wildcard('a*b*c', 'aXbYbZc')); assert.ok(!wildcard('a*b*c', 'aXbYbZ')); assert.ok(wildcard('*a*a', 'aaaa')); assert.ok(wildcard('mcp__*__*', 'mcp__github__search'));
  // one ? is one Unicode scalar value, as Rust chars()
  assert.ok(wildcard('caf?', 'café')); assert.ok(wildcard('?', '😀')); assert.ok(!wildcard('??', '😀'));
  // case-sensitive except for hosts
  assert.ok(!wildcard('Read', 'read'));
});

test('host matching lowers ASCII only, like to_ascii_lowercase (m67: *.GitHub.com denies api.github.com)', () => {
  const host = matcher('host');
  assert.ok(host('*.GitHub.com', 'api.github.com')); assert.ok(host('*.github.com', 'API.GITHUB.COM')); assert.ok(!host('*.github.com', 'github.com'));
  assert.ok(!host('É', 'é'), 'non-ASCII letters are not folded');
});

test('legacy patterns: one trailing * is a prefix, anything else is exact (LegacyRule::matches)', () => {
  assert.ok(legacyMatch('read', 'read')); assert.ok(!legacyMatch('read', 'read_file')); assert.ok(legacyMatch('r*', 'render')); assert.ok(legacyMatch('*', 'other'));
  assert.ok(!legacyMatch('r?ad', 'read'), '? is not a wildcard in a legacy pattern'); assert.ok(legacyMatch('a**', 'a*b'), 'only one * is stripped');
  // m67 old_policy_json_keeps_specificity_and_first_tie, through the page's evaluator
  const set = {default: 'deny', rules: [{pattern: 'read', permission: 'allow'}, {pattern: 'read', permission: 'deny'}, {pattern: 'r*', permission: 'ask'}, {pattern: '*', permission: 'deny'}]};
  assert.equal(evaluatePermission(set, 'read').permission, 'allow'); assert.equal(evaluatePermission(set, 'render').permission, 'ask'); assert.equal(evaluatePermission(set, 'other').permission, 'deny');
});

test('ordered rules in the preview use the same wildcard (m67: broad allow followed by a narrow deny)', () => {
  const set = {default: 'deny', order: 'last_match', rules: [{tool: 'attributed_edit', path: 'src/**', permission: 'allow'}, {tool: 'attributed_edit', path: 'src/private/**', permission: 'deny'}]};
  assert.equal(evaluatePermission(set, 'attributed_edit', {path: 'src/ok.rs'}).permission, 'allow');
  assert.equal(evaluatePermission(set, 'attributed_edit', {path: 'src/private/key.rs'}).permission, 'deny');
  const host = {default: 'allow', order: 'last_match', rules: [{tool: 'browser', host: '*.GitHub.com', permission: 'deny'}]};
  assert.equal(evaluatePermission(host, 'browser', {host: 'api.github.com'}).permission, 'deny');
});

test('the match modes: exact and literal compare text; isPattern says when the list should show matches instead of a text filter', () => {
  assert.ok(matcher('exact')('read', 'read')); assert.ok(!matcher('exact')('read*', 'read_file')); assert.ok(!matcher('literal')('r?ad', 'read'));
  assert.ok(isPattern('read*', 'glob')); assert.ok(isPattern('docs-?', 'glob')); assert.ok(!isPattern('read', 'glob')); assert.ok(!isPattern('read*', 'exact'));
  assert.ok(isPattern('read*', 'legacy')); assert.ok(!isPattern('r?ad', 'legacy'));
  assert.deepEqual(matchingNames('re*', ['grep', 'read', 'render', 'repo_map']), ['read', 'render', 'repo_map']); assert.deepEqual(matchingNames('', ['read']), []);
});

const builtins = rows => catalogueOptions(rows.map(row => ({...row, source: {kind: 'builtin'}})), 'tools');
test('built-in options come from the catalogue; no name is added that the controller did not send', () => {
  const tools = [{name: 'read', description: 'Read a file with line numbers. Bounded: returns at most 2000 lines.'}, {name: 'glob', description: 'List files.'}, {name: 'read'}, {description: 'no name'}, {name: 'grep'}];
  const o = builtins(tools);
  assert.deepEqual(o.map(x => x.value), ['glob', 'grep', 'read']);
  assert.equal(o.find(x => x.value === 'read').sub, 'Read a file with line numbers.'); assert.equal(o[0].group, 'Built-in tools');
  assert.deepEqual(catalogueOptions(null, 'tools'), []); assert.deepEqual(catalogueOptions({error: 'x'}, 'tools'), []);
});

test('the match summary is honest: nothing matched says so, and an empty catalogue does not pretend to match', () => {
  const names = ['grep', 'read', 'render', 'repo_map', 'tests', 'web_fetch'];
  assert.equal(matchSummary('', names).text, '');
  assert.equal(matchSummary('read', names).text, 'A known tool.');
  assert.equal(matchSummary('re*', names).text, 'Matches 3 known tools: read, render, repo_map.');
  assert.equal(matchSummary('*', names).text, 'Matches 6 known tools: grep, read, render, repo_map, tests and 1 more.');
  assert.equal(matchSummary('mcp__github__*', names).text, 'Matches nothing yet among the 6 known tools.');
  assert.equal(matchSummary('r*', names, 'legacy').count, 3); assert.equal(matchSummary('r?ad', names, 'legacy').count, 0);
  assert.equal(matchSummary('read*', [], 'glob').text, 'No known tools are listed, so matches cannot be shown.');
  assert.equal(matchSummary('docs-?', ['docs-a'], 'glob', 'known MCP servers').text, 'Matches 1 known MCP server: docs-a.');
});

test('scoped catalogue picks callable dispatch names and keeps MCP names in resource fields', () => {
  const rows = [
    {name: 'read', source: {kind: 'builtin'}},
    {name: 'mcp', source: {kind: 'builtin'}},
    {name: 'lookup', source: {kind: 'mcp', id: 'server-a', label: 'docs-a'}},
    {name: 'query_docs', source: {kind: 'mcp', id: 'server-b', label: 'docs-b'}},
    {name: 'plugin_4_demo_read', source: {kind: 'plugin', id: 'demo', label: 'Demo'}},
    {name: 'provider_web_search', source: {kind: 'capability', id: 'provider-a', label: 'Provider A'}},
    {name: 'provider_web_search', source: {kind: 'capability', id: 'provider-b', label: 'Provider B'}}
  ];
  const tools = catalogueOptions(rows, 'tools');
  assert.deepEqual(tools.map(o => o.value).sort(), ['mcp', 'plugin_4_demo_read', 'provider_web_search', 'read']);
  assert.match(tools.find(o => o.value === 'provider_web_search').sub, /Provider A.*Provider B/);
  assert.equal(tools.find(o => o.value === 'plugin_4_demo_read').group, 'Plugin: Demo');
  assert.deepEqual(catalogueOptions(rows, 'mcp-servers').map(o => o.value), ['docs-a', 'docs-b']);
  assert.deepEqual(catalogueOptions(rows, 'mcp-tools', 'docs-a').map(o => o.value), ['lookup']);
});

test('the open list: a pattern lists its matches; text filters names first, then descriptions; the custom entry is labelled', () => {
  const o = builtins([{name: 'read', description: 'Read a file'}, {name: 'grep', description: 'Search file contents'}, {name: 'repo_map'}, {name: 'web_fetch'}]);
  assert.deepEqual(pickerMatches(o, 're*').map(x => x.value), ['read', 'repo_map']);
  assert.deepEqual(pickerMatches(o, 'file').map(x => x.value), ['grep', 'read']);
  assert.deepEqual(pickerMatches(o, 're').map(x => x.value), ['read', 'repo_map', 'grep'], 'names that start with the text come first');
  assert.equal(pickerMatches(o, '').length, 4);
  const names = o.map(x => x.value);
  assert.equal(customEntry('read', names), null, 'an exact known name needs no custom entry'); assert.equal(customEntry('  ', names), null);
  assert.deepEqual(customEntry('re*', names), {value: 're*', custom: true, label: 'Use pattern "re*"', sub: 'Matches 2 known tools: read, repo_map.'});
  assert.equal(customEntry('mcp__github__*', names).sub, 'Matches nothing yet among the 4 known tools.');
  assert.deepEqual(customEntry('goal_update', names, 'exact'), {value: 'goal_update', custom: true, label: 'Use name "goal_update"', sub: 'Not one of the known tools.'});
});

test('allowlists: pasted lists split on commas and spaces; the agent form keeps the list as an array and the payload is unchanged', () => {
  assert.deepEqual(splitNames('read, grep  tests,,'), ['read', 'grep', 'tests']);
  assert.deepEqual(toolsOf(['read', ' grep ', '']), ['read', 'grep']); assert.deepEqual(toolsOf('x, y,,'), ['x', 'y']);
  assert.deepEqual(agentToForm({name: 'a', soul_md: '', system_prompt: 'p', model: '', tool_allow: ['read', 'tests']}).tools, ['read', 'tests']);
});
