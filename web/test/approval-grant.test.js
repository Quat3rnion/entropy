// 1.09: an "Always for this project" grant names the tool, agent, project and how long it lasts before it is sent.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {grantSentence, grantTarget} from '../src/lib/approvalGrant.js';

const row = {id: 'apr-1', agent: 'reviewer', tool: 'bash', state: 'pending', project: 'proj-a', remember_options: ['once', 'session', 'project']};

test('the grant target comes only from the matching pending request that offers a project grant', () => {
  assert.deepEqual(grantTarget([{...row, id: 'other'}, row], 'apr-1', 'bash'), {project: 'proj-a', agent: 'reviewer'});
  for (const change of [{id: 'x'}, {tool: 'write_file'}, {state: 'approved'}, {project: ''}, {project: null},
    {remember_options: ['once', 'session']}, {remember_options: undefined}]) {
    assert.equal(grantTarget([{...row, ...change}], 'apr-1', 'bash'), null, JSON.stringify(change));
  }
  assert.equal(grantTarget(null, 'apr-1', 'bash'), null);
  assert.equal(grantTarget([row], '', 'bash'), null);
});

test('the sentence names tool, agent, project and duration; unknown parts stay honest', () => {
  const text = grantSentence({tool: 'bash', agent: 'reviewer', project: 'Website'});
  assert.match(text, /^Always allow bash for agent reviewer in project Website/);
  assert.match(text, /listed resources/);
  assert.match(text, /until an Admin removes it/);
  const generic = grantSentence({});
  assert.match(generic, /^Always allow this tool in the project of this request/);
  assert.doesNotMatch(generic, /undefined|null/);
});

// t_f72b10cd: a confirmation belongs to one exact request. A reused transcript row with another request must not inherit it.
test('a bound decision matches only the same request id and tool', async () => {
  const {bindRequest, sameRequest} = await import('../src/lib/approvalGrant.js');
  const bound = bindRequest('apr-1', 'bash');
  assert.deepEqual(bound, {requestId: 'apr-1', tool: 'bash'});
  assert.equal(sameRequest(bound, 'apr-1', 'bash'), true);
  assert.equal(sameRequest(bound, 'apr-2', 'bash'), false);
  assert.equal(sameRequest(bound, 'apr-1', 'write_file'), false);
  assert.equal(sameRequest(null, 'apr-1', 'bash'), false);
  assert.equal(sameRequest(bindRequest('', 'bash'), '', 'bash'), false, 'no request id binds nothing');
});

test('the revocation guidance names the agent to choose in Tool permissions', () => {
  const text = grantSentence({tool: 'bash', agent: 'worker', project: 'Website'});
  assert.match(text, /Control Center → Tool permissions, agent worker/);
  assert.doesNotMatch(grantSentence({tool: 'bash'}), /agent undefined|, agent\b/);
});
