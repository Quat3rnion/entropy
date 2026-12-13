import {test} from 'node:test';
import assert from 'node:assert/strict';
import {chatSkillRecords, commandHint, skillCatalog, tokenAt, suggest, applySuggestion, splitToolLines, actionInfo, visibleActions, makeTurn, bound, permissionSet, actionStatus, patternProblem, rulesProblem, evaluatePermission, permissionPayload, sameSet, permissionAgents, agentGroups, agentPayload, agentProblem, promptProblem, toolNames} from '../src/lib/orchestrator.js';

test('slash completion keeps scoped metadata and recognizes nested command names', () => {
  const catalog = [
    {name: '/review', source: 'builtin', description: 'Request a review'},
    {name: '/review:security', source: 'project', description: 'Check security', argument_hint: '<area>'},
    {name: '/ops:report', source: 'global', description: 'Build a report'}
  ];
  const items = suggest(tokenAt('/rev'), catalog, []);
  assert.deepEqual(items.map(x => x.name), ['/review', '/review:security']);
  assert.deepEqual(suggest(tokenAt('/review:s'), catalog, [])[0], {
    kind: 'command', name: '/review:security', insert: '/review:security', source: 'project',
    description: 'Check security', argument_hint: '<area>'
  });
  assert.equal(suggest(tokenAt('/ops:'), catalog, [])[0].source, 'global');
  assert.equal(commandHint('/review:security', catalog), '');
  assert.equal(commandHint('/review:security ', catalog), '<area>');
  assert.equal(commandHint('other /review:security ', catalog), '');
});

const BUILTINS = [
  {name: '/goal', description: 'Set a persistent goal: /goal <text>'},
  {name: '/plan', description: 'Request a plan: /plan <text>'},
  {name: '/stop', description: 'Request a stop'},
  {name: '/skills', description: 'List available skills'}
];
test('skills: the project catalog plus the built-in orchestrator skill, sorted, once each', () => {
  const s = skillCatalog([{kind: 'skill', name: 'review', source: 'git:x', status: 'enabled'}, {kind: 'skill', name: 'review', source: 'dup'}, {kind: 'mcp', name: 'docs'}, {kind: 'skill', name: 'alpha', source: 'p'}]);
  assert.deepEqual(s.map(x => x.name), ['alpha', 'orchestrator', 'review']); assert.deepEqual(skillCatalog(null).map(x => x.name), ['orchestrator']);
});
test('completion tokens: a command only at the start of the message, a skill after a non-word character', () => {
  assert.deepEqual(tokenAt('/go'), {kind: 'command', start: 0, end: 3, query: 'go'}); assert.equal(tokenAt('say /go'), null); assert.equal(tokenAt('/goal now', 9), null);
  assert.deepEqual(tokenAt('use $rev'), {kind: 'skill', start: 4, end: 8, query: 'rev'}); assert.equal(tokenAt('price$5x'.slice(0, 7)), null, 'a $ after a letter is not a skill'); assert.deepEqual(tokenAt('($'), {kind: 'skill', start: 1, end: 2, query: ''});
  assert.deepEqual(tokenAt('a $x and /y', 4), {kind: 'skill', start: 2, end: 4, query: 'x'});
});
test('suggestions: prefix matches first, then contains; applying keeps the rest of the text', () => {
  const cmds = BUILTINS, skills = skillCatalog([{kind: 'skill', name: 'release-notes'}, {kind: 'skill', name: 'pre-release'}]);
  assert.deepEqual(suggest(tokenAt('/s'), cmds, skills).map(x => x.name), ['/stop', '/skills']); assert.deepEqual(suggest(tokenAt('/'), cmds, skills).length, 4); assert.deepEqual(suggest(tokenAt('/zzz'), cmds, skills), []);
  assert.deepEqual(suggest(tokenAt('x $rel'), cmds, skills).map(x => x.name), ['release-notes', 'pre-release']); assert.deepEqual(suggest(null, cmds, skills), []);
  const t = tokenAt('use $rel and more', 8), item = suggest(t, cmds, skills)[0]; assert.deepEqual(applySuggestion('use $rel and more', t, item), {text: 'use $release-notes and more', caret: 18});
  const c = tokenAt('/go'); assert.deepEqual(applySuggestion('/go', c, {insert: '/goal'}), {text: '/goal ', caret: 6});
});
test('tool result blocks are split off the response text in order, with status, multi-line output and the truncation marker', () => {
  const actions = [{type: 'run_tool', data: {name: 'read', arguments: {path: 'a'}}}, {type: 'run_tool', data: {name: 'read', arguments: {path: 'b'}}}];
  const text = 'use @read @read\nSkill $x is unavailable.\nread succeeded: line one\nline two\n[output truncated]\nread failed: tool error: No such file';
  const r = splitToolLines(text, actions); assert.equal(r.text, 'use @read @read\nSkill $x is unavailable.'); assert.equal(r.tools.length, 2);
  assert.deepEqual([r.tools[0].ok, r.tools[0].output, r.tools[0].truncated, r.tools[0].args], [true, 'line one\nline two', true, {path: 'a'}]); assert.deepEqual([r.tools[1].ok, r.tools[1].output, r.tools[1].truncated], [false, 'tool error: No such file', false]);
  assert.deepEqual(splitToolLines('read succeeded: not a result', []).tools, []); const old = splitToolLines('a\nread: 12 bytes of output', actions.slice(0, 1)); assert.equal(old.tools[0].ok, null); assert.equal(old.tools[0].output, '12 bytes of output');
  const n = splitToolLines('x\nread succeeded: out\nApproval request ap-1 is pending operator decision', actions.slice(0, 1)); assert.equal(n.tools[0].output, 'out'); assert.match(n.text, /Approval request/);
  assert.equal(splitToolLines('bash(x) succeeded: y', [{type: 'run_tool', data: {name: 'bash(x)', arguments: {}}}]).tools[0].output, 'y', 'a tool name is matched literally');
});
test('action status comes from what the controller returned', () => {
  const tools = [{ok: true}, {ok: false}, {ok: null}]; assert.deepEqual(actionStatus({type: 'run_tool'}, tools, 0), {label: 'succeeded', tone: 'ok'}); assert.equal(actionStatus({type: 'run_tool'}, tools, 1).tone, 'bad'); assert.equal(actionStatus({type: 'run_tool'}, tools, 2).label, 'ran (no status)'); assert.equal(actionStatus({type: 'run_tool'}, tools, 5).tone, 'unknown');
  assert.equal(actionStatus({type: 'unknown_command'}).label, 'not executed'); assert.equal(actionStatus({type: 'set_goal'}).label, 'requested, outcome not reported'); assert.equal(actionStatus({type: 'ask_approval'}).tone, 'warn');
});
test('@tool completion: tool names after a non-word character; accepting starts a JSON object with the caret inside', () => {
  assert.deepEqual(tokenAt('run @re'), {kind: 'tool', start: 4, end: 7, query: 're'}); assert.equal(tokenAt('a@re'), null, 'an @ after a letter is an address'); assert.deepEqual(tokenAt('@'), {kind: 'tool', start: 0, end: 1, query: ''});
  const names = ['read', 'glob', 'git_diff', 'grep'], t = tokenAt('use @g'); assert.deepEqual(suggest(t, [], [], 8, names).map(x => x.insert), ['@glob', '@git_diff', '@grep']); assert.equal(suggest(t, [], [], 8, names)[0].description, 'built-in tool'); assert.deepEqual(suggest(tokenAt('@zzz'), [], [], 8, names), []);
  const item = suggest(tokenAt('use @re'), [], [], 8, names)[0]; assert.deepEqual(applySuggestion('use @re', tokenAt('use @re'), item), {text: 'use @read {}', caret: 11});
  assert.deepEqual(applySuggestion('@re {"a":1}', tokenAt('@re', 3), {kind: 'tool', insert: '@read'}).text, '@read {"a":1}', 'an existing object is kept'); assert.deepEqual(suggest(t, [], [], 8), []);
});
test('actions become inspectable cards; none is hidden; unknown commands are marked bad', () => {
  const list = [{type: 'none'}, {type: 'set_goal', data: 'ship'}, {type: 'unknown_command', data: '/nope'}, {type: 'run_tool', data: {name: 'read', arguments: {}}}, {type: 'ask_approval', data: {id: 'abcdef123456'}}, {type: 'weird'}];
  assert.equal(visibleActions(list).length, 5); assert.equal(actionInfo(list[1]).detail, 'ship'); assert.equal(actionInfo(list[2]).tone, 'bad'); assert.equal(actionInfo(list[3]).detail, '@read: Read'); assert.equal(actionInfo({type: 'run_tool', data: {name: 'read', arguments: {path: 'a.rs'}}}).detail, '@read: Read a.rs'); assert.match(actionInfo(list[4]).detail, /Tool permissions/); assert.equal(actionInfo(list[5]).title, 'weird'); assert.equal(visibleActions(null).length, 0);
});
test('a turn marks an echo and never invents text; a command answer is not an echo', () => {
  assert.equal(makeTurn('hello', {text: 'hello', commands: [], actions: []}).echo, true); assert.equal(makeTurn('/help', {text: '/goal: x', commands: ['/help'], actions: [{type: 'none'}]}).echo, false);
  const t = makeTurn('@read {}', {text: '@read {}\nread succeeded: five', actions: [{type: 'run_tool', data: {name: 'read', arguments: {}}}], commands: [], skills: [], tool_calls: ['read']}); assert.equal(t.tools[0].output, 'five'); assert.equal(t.tools[0].ok, true); assert.equal(t.text, '@read {}');
  assert.equal(makeTurn('x', null).text, '');
});
test('tool output is bounded', () => { assert.deepEqual(bound('abc', 5), {text: 'abc', cut: 0}); assert.deepEqual(bound('abcdefgh', 5), {text: 'abcde', cut: 3}); });

test('permission shape: the controller answers the policy directly; anything else is an error, not a guess', () => {
  assert.deepEqual(permissionSet({default: 'deny', rules: []}), {default: 'deny', rules: []}); assert.deepEqual(permissionSet({default: 'ask', rules: [{pattern: 'a*', permission: 'allow'}]}).rules, [{pattern: 'a*', permission: 'allow'}]);
  assert.throws(() => permissionSet({Ok: {default: 'deny', rules: []}}), /unexpected/, 'the old wrapper is no longer unwrapped'); assert.throws(() => permissionSet({default: 'maybe', rules: []}), /unexpected/); assert.throws(() => permissionSet(null), /unexpected/);
});
test('pattern rules: only a trailing * is a wildcard; repeats are reported', () => {
  assert.equal(patternProblem('read*'), ''); assert.equal(patternProblem('read_file'), ''); assert.equal(patternProblem('*'), '');
  for (const bad of ['', ' ', 'a b', '*read', 're*ad', 'a**', ' read']) assert.notEqual(patternProblem(bad), '', JSON.stringify(bad));
  assert.equal(rulesProblem([{pattern: 'a*', permission: 'allow'}, {pattern: 'b', permission: 'deny'}]), ''); assert.match(rulesProblem([{pattern: 'a', permission: 'allow'}, {pattern: 'a', permission: 'deny'}]), /repeats the pattern of rule 1/); assert.match(rulesProblem([{pattern: 'x y', permission: 'allow'}]), /Rule 1/);
});
test('evaluation mirrors the controller: exact beats prefix, longest prefix wins, first rule breaks ties, default last', () => {
  const set = {default: 'ask', rules: [{pattern: 'read*', permission: 'allow'}, {pattern: 'read_file', permission: 'deny'}, {pattern: 'read_f*', permission: 'ask'}, {pattern: 'bash*', permission: 'deny'}, {pattern: 'bash*', permission: 'allow'}]};
  assert.deepEqual(evaluatePermission(set, 'read_file'), {permission: 'deny', rule: 1, why: 'exact rule 2 (read_file)'}); assert.equal(evaluatePermission(set, 'read_files').permission, 'ask'); assert.equal(evaluatePermission(set, 'read_files').rule, 2);
  assert.equal(evaluatePermission(set, 'reader').permission, 'allow'); assert.equal(evaluatePermission(set, 'bash_run').permission, 'deny', 'first of equal prefixes'); assert.deepEqual(evaluatePermission(set, 'zzz'), {permission: 'ask', rule: -1, why: 'no rule matches, so the default applies'});
  assert.equal(evaluatePermission({default: 'deny', rules: [{pattern: '*', permission: 'allow'}]}, 'anything').permission, 'allow');
});
test('permission payload and change detection', () => {
  assert.deepEqual(permissionPayload('ask', [{pattern: ' a* ', permission: 'allow'}]), {default: 'ask', rules: [{pattern: 'a*', permission: 'allow'}]}); assert.equal(sameSet({default: 'ask', rules: []}, {default: 'ask', rules: []}), true); assert.equal(sameSet({default: 'ask', rules: []}, {default: 'deny', rules: []}), false); assert.equal(sameSet(null, {}), false);
  const o = permissionAgents({orchestrator: 'orchestrator', agents: [{name: 'worker'}, {name: 'worker'}, {name: 'a'}]}); assert.deepEqual(o.map(x => x.value), ['a', 'orchestrator', 'worker']);
  // t_f72b10cd: a card run without an agent definition runs as "worker", and project grants for it are revoked here.
  const implicit = permissionAgents({orchestrator: 'orchestrator', agents: []});
  assert.deepEqual(implicit.map(x => x.value), ['orchestrator', 'worker']);
  assert.match(implicit.find(x => x.value === 'worker').sub, /card worker/);
  assert.match(o.find(x => x.value === 'worker').sub, /defined agent/);
});
test('permission editor round-trips resource fields and the last matching rule wins', () => {
  const rules = [
    {tool: 'mcp', server: 'docs-*', name: 'get_?', permission: 'ask'},
    {tool: 'mcp', server: 'docs-prod', name: 'get_*', permission: 'deny'},
    {tool: 'read', path: 'src/**', permission: 'allow'},
    {tool: 'read', path: 'src/file*?.rs', permission: 'deny'},
    {tool: 'read', path: 'src/dir/[x]?.rs', permission: 'allow', literal: true, project: 'p1'},
  ];
  const set = {default: 'deny', rules};
  assert.deepEqual(permissionSet(set), set);
  assert.deepEqual(permissionPayload('deny', rules), set);
  assert.equal(rulesProblem(rules), '');
  assert.equal(evaluatePermission(set, 'mcp', {server: 'docs-prod', name: 'get_a'}).permission, 'deny');
  assert.equal(evaluatePermission({...set, rules: [rules[1], rules[0]]}, 'mcp', {server: 'docs-prod', name: 'get_a'}).permission, 'ask');
  assert.equal(evaluatePermission(set, 'read', {path: 'src/file/sub.rs'}).permission, 'deny');
  assert.equal(evaluatePermission(set, 'read', {path: 'src/dir/[x]?.rs', project: 'p1'}).rule, 4);
  assert.equal(evaluatePermission(set, 'read', {path: 'src/dir/[x]1.rs', project: 'p1'}).rule, 2);
  assert.equal(evaluatePermission(set, 'read', {path: 'src/dir/[x]?.rs', project: 'p2'}).rule, 2);
  assert.equal(sameSet(set, {...set, rules: rules.toReversed()}), false);
});
test('a policy read, preview and unrelated save preserve significant spaces in a resource matcher', () => {
  const rules = [{tool: 'read', path: 'docs/note* ', permission: 'allow'}];
  const set = permissionSet({default: 'deny', rules});
  assert.equal(evaluatePermission(set, 'read', {path: 'docs/notes'}).permission, 'deny');
  assert.equal(evaluatePermission(set, 'read', {path: 'docs/notes '}).permission, 'allow');
  assert.deepEqual(permissionPayload('ask', set.rules).rules, rules);
  assert.equal(sameSet(set, {...set, rules: [{...rules[0], path: 'docs/note*'}]}), false);
});
test('agent groups: overrides, project-only and inherited are separate', () => {
  const globals = [{name: 'reviewer', scope: 'global'}, {name: 'writer', scope: 'global'}], P = {project: 'prj-1'};
  const list = [{name: 'reviewer', scope: P}, {name: 'writer', scope: 'global'}, {name: 'local-only', scope: P}];
  const g = agentGroups(globals, list); assert.deepEqual(g.overrides.map(x => x.name), ['reviewer']); assert.deepEqual(g.projectOnly.map(x => x.name), ['local-only']); assert.deepEqual(g.inherited.map(x => x.name), ['writer']); assert.deepEqual(g.overridden, ['reviewer']);
  assert.deepEqual(agentGroups(null, null), {inherited: [], overrides: [], projectOnly: [], overridden: []});
  assert.deepEqual(agentPayload({name: ' a ', soul_md: 's', system_prompt: 'p', model: ' m ', tools: 'x, y,,'}, 'global'), {name: 'a', soul_md: 's', system_prompt: 'p', model: 'm', tool_allow: ['x', 'y'], scope: 'global'});
  assert.equal(agentProblem({name: 'ok-name_1.2', system_prompt: 'p'}), ''); for (const bad of ['', 'a b', '-x', 'a/b', 'é']) assert.notEqual(agentProblem({name: bad, system_prompt: 'p'}), '', bad); assert.match(agentProblem({name: 'fine', system_prompt: '  '}), /system prompt/); assert.equal(promptProblem({system_prompt: 'x'}), '');
});

test('tool names come from strings or records, sorted and unique', () => { assert.deepEqual(toolNames(['b', 'a']), ['a', 'b']); assert.deepEqual(toolNames([{name: 'read', description: 'x'}, {name: 'bash'}, 'read', {}, null]), ['bash', 'read']); assert.deepEqual(toolNames({}), []); });

test('chat skills are the project catalog plus trusted, enabled user-scope skills (controller active_skills)', () => {
  const project = [{kind: 'skill', name: 'p1', status: 'proposed', trusted: false}];
  const user = [{kind: 'skill', name: 'u1', status: 'enabled', trusted: true}, {kind: 'skill', name: 'u2', status: 'enabled', trusted: false}, {kind: 'skill', name: 'u3', status: 'disabled', trusted: true}];
  assert.deepEqual(chatSkillRecords(project, user).map(r => r.name), ['p1', 'u1']);
  assert.deepEqual(chatSkillRecords(null, null), []);
});
