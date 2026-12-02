import {test} from 'node:test';
import assert from 'node:assert/strict';
import {applyEvent, streamTurn} from '../src/lib/chatstream.js';
import {familyOf, formatOutput} from '../src/lib/toolfmt.js';

test('forge progress stays with its call and yields to the final checklist', () => {
  const t = streamTurn('Check the PR', 0, 'turn');
  applyEvent(t, 'tool_call', {id: 'one', name: 'forge_wait', arguments: {pr: 12, for: 'checks'}});
  applyEvent(t, 'tool_call', {id: 'two', name: 'forge_wait', arguments: {pr: 13, for: 'merge'}});
  const check = {name: 'unit', status: 'running', url: 'javascript:alert(1)'};
  applyEvent(t, 'forge_wait', {id: 'one', pr: 12, state: 'open', check_details: [check]});
  assert.equal(t.parts[1].progress, undefined);
  const first = t.parts[0];
  const live = formatOutput(first.name, first.args, '', {status: 'running', progress: first.progress});
  assert.equal(familyOf(first.name).key, 'forge');
  assert.equal(live.checks[0].status, 'running');
  assert.equal(live.checks[0].url, '');
  const output = JSON.stringify({pr: 12, state: 'open', outcome: 'checks_failed',
    checks: [{...check, status: 'failure', started_at: '2026-01-01T12:00:00Z', finished_at: '2026-01-01T12:00:05Z'}],
    failing_checks: [{name: 'unit', log_tail: 'assertion failed'}]});
  applyEvent(t, 'tool_result', {id: 'one', name: 'forge_wait', output});
  const final = formatOutput(first.name, first.args, first.output, {status: 'done', progress: first.progress});
  assert.equal(final.checks[0].duration, '5 s');
  assert.equal(final.checks[0].log, 'assertion failed');
});
