import test from 'node:test';
import assert from 'node:assert/strict';
import {acpContinuation} from '../src/lib/acp.js';

test('only a completed ACP session with explicit load support can continue', () => {
  const marker = {role: 'acp_session', text: '{"load_session":true}'};
  assert.equal(acpContinuation('completed', [marker]), 'ready');
  assert.equal(acpContinuation('running', [marker]), null);
  assert.equal(acpContinuation('completed', [{...marker, role: 'assistant'}]), null);
  for (const text of ['invalid', '{"load_session":"true"}', '{"load_session":false}']) {
    assert.equal(acpContinuation('completed', [marker, {...marker, text}]), 'unsupported');
  }
});
