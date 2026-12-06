import test from 'node:test';
import assert from 'node:assert/strict';
import {approvalBody, exactAgentReview} from '../src/lib/agentChangeReview.js';

const hash = 'a'.repeat(64);
const policy = {default: 'deny', rules: [
  {tool: 'bash', permission: 'ask', command: '  git \u202e\\u202e  ', literal: true},
  {tool: 'read', path: 'docs/**', permission: 'allow'},
  {pattern: 'write*', permission: 'deny'}
], order: 'last_match'};
const proposal = {kind: 'agent_edit', scope: 'project', project_id: 'p', name: 'reviewer',
  policy_scope: 'agent_name', before_revision: 'b'.repeat(64),
  before: {saved: false, policy: {default: 'deny', rules: []}}, after: {saved: true, policy}};
const row = {id: 'id', state: 'pending', tool: 'agent_edit', arguments_hash: hash, proposal};
const review = (p, r = {}) => exactAgentReview({...row, ...r, proposal: p}, 'id', 'agent_edit');

test('the controller policy review preserves ordered rules, literal matchers, and absent order', () => {
  const result = review(proposal);
  assert.equal(result?.hash, hash);
  assert.doesNotMatch(result.text, /\u202e/);
  assert.match(result.text, /"command": "  git \\u202e\\\\u202e  "/);
  assert.deepEqual(JSON.parse(result.text), proposal);
});

test('controller matcher whitespace and control characters are display-only escapes', () => {
  const after = {saved: true, policy: {default: 'ask', rules: [{tool: 'read', permission: 'allow', path: '\ufeff'}]}};
  assert.deepEqual(JSON.parse(review({...proposal, after})?.text).after, after);
  after.policy.rules[0].tool = 'read\u0085file';
  assert.equal(review({...proposal, after}), null);
});

test('policy review makes invisible and lookalike characters visible without changing matchers', () => {
  const after = {saved: true, policy: {default: 'deny', rules: [
    {tool: 'read', permission: 'allow', path: 'a\u200cb\u200dc\u034f\u00a0\u{1f4c4}\ufe0f/**'}
  ]}};
  const result = review({...proposal, after});
  assert.match(result.text, /a\\u200cb\\u200dc\\u034f\\u00a0\\ud83d\\udcc4\\ufe0f/);
  assert.deepEqual(JSON.parse(result.text).after, after);
});

test('an exact review hash authorizes one decision, never a session or project grant', () => {
  assert.deepEqual(approvalBody('agent_edit', 'approve', 'once', hash), {remember: 'once', reviewed_hash: hash});
  for (const remember of ['session', 'project'])
    assert.throws(() => approvalBody('agent_edit', 'approve', remember, hash));
  assert.deepEqual(approvalBody('agent_edit', 'deny'), {});
});

test('incomplete, redacted, unknown, or mismatched policy reviews fail closed', () => {
  for (const bad of [null, {...proposal, policy_scope: undefined}, {...proposal, policy_scope: 'project'},
    {...proposal, extra: true}, {...proposal, before: {saved: false}}, {...proposal, before_revision: ''},
    {...proposal, after: {...proposal.after, saved: false}}, {...proposal, before: {...proposal.before, saved: 0}},
    ...[{default: 'deny'}, {rules: []}, {...policy, default: 'other'}, {...policy, order: null},
      {...policy, order: 'legacy'}, {...policy, extra: 1}, {...policy, rules: {}},
      ...[null, {tool: 'bash'}, {permission: 'allow'}, {tool: 'bash', permission: 'other'},
        {tool: 'bash', permission: 'allow', literal: 'true'}, {tool: 'bash', permission: 'allow', command: null},
        {tool: 'bash', permission: 'allow', unknown: 1}, {tool: 'bash', pattern: 'bash', permission: 'allow'},
        {pattern: '[REDACTED]', permission: 'allow'}].map(rule => ({...policy, rules: [rule]}))
    ].map(badPolicy => ({...proposal, after: {saved: true, policy: badPolicy}}))])
    assert.equal(review(bad), null, JSON.stringify(bad));
  for (const invalid of [{arguments_hash: ''}, {tool: 'agent_delete'}, {id: 'other'}, {state: 'denied'}])
    assert.equal(review(proposal, invalid), null);
});
