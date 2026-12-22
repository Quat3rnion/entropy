import test from 'node:test';
import assert from 'node:assert/strict';
import {approvalBody, exactAgentOrInstallReview as review} from '../src/lib/agentChangeReview.js';

const hash = 'b'.repeat(64);
const tool = 'request_install';

test('install decisions require a reviewed hash and cannot grant future installs', () => {
  assert.throws(() => approvalBody(tool, 'approve', 'once'), /exact proposal/);
  for (const grant of ['project', 'session'])
    assert.throws(() => approvalBody(tool, 'approve', grant, hash), /only be approved once/);
  assert.deepEqual(approvalBody(tool, 'approve', undefined, hash), {remember: 'once', reviewed_hash: hash});
  assert.deepEqual(approvalBody(tool, 'deny'), {});
});

test('install review binds the pending request, project and agent to the complete controller preview', () => {
  const proposal = {kind: tool, source: 'npm', name: 'typescript', version: '5.9.3', reason: 'Check types.',
    project: 'p', agent: 'child', workstation: `specialist-${hash}`, resolved: {source: 'npm', name: 'typescript', version: '5.9.3'}};
  const row = {id: 'req', tool, agent: 'child', project: 'p', arguments_hash: hash, state: 'pending', proposal};
  for (const source of ['playwright', 'catalog', 'npm', 'pypi', 'crates.io']) {
    const preview = {...proposal, source, resolved: {...proposal.resolved, source}};
    const result = review({...row, proposal: preview}, 'req', tool);
    assert.equal(result.hash, hash);
    assert.equal(result.agent, 'child');
    assert.equal(result.workstation, `specialist-${hash}`);
    assert.deepEqual(JSON.parse(result.text), preview);
  }
  for (const patch of [{id: 'other'}, {tool: 'bash'}, {proposal: null}, {arguments_hash: 'x'}, {state: 'expired'},
    {agent: 'parent'}, {project: 'other'}])
    assert.equal(review({...row, ...patch}, 'req', tool), null);
  assert.equal(review({...row, proposal: {...proposal, workstation: 'parent'}}, 'req', tool).workstation, 'parent');
  for (const patch of [{agent: 'other'}, {workstation: ' '}, {kind: 'bash'}, {source: 'url'}, {version: ''}, {reason: ' '}, {resolved: []},
    {resolved: null}, {resolved: {}}, {resolved: {...proposal.resolved, version: '1.2.3'}}, {unknown: 'extra'}])
    assert.equal(review({...row, proposal: {...proposal, ...patch}}, 'req', tool), null);
  assert.equal(review({...row, state: 'approved'}, 'req', tool, {decided: true}).hash, hash);
});
