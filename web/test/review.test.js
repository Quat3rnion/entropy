import {test} from 'node:test';
import assert from 'node:assert/strict';
import {reviewFiles, reviewThreads, secondaryCandidate} from '../src/lib/review.js';

test('secondary approval requires current verified evidence on a non-phone review card', () => {
  const card = {status: 'review'}, revision = 'a'.repeat(40);
  const review = {attempt_id: 'current', checks: {candidate_revision: revision, regression: 'passed'}};
  for (const publish_policy of ['draft_pr', 'approval', 'auto_merge']) {
    const evidence = {...review, publish_policy};
    assert.equal(secondaryCandidate(card, evidence), revision);
    assert.equal(secondaryCandidate({...card, phone_workspace_notice: 'Phone'}, evidence), null);
    for (const change of [{attempt_id: ''}, {publish_requested: {}}, {checks: null},
      {checks: {...review.checks, regression: 'not_run'}}, {checks: {...review.checks, candidate_revision: 'abc'}}]) {
      assert.equal(secondaryCandidate(card, {...evidence, ...change}), null);
    }
  }
  for (const publish_policy of ['patch_only', 'unknown', undefined]) {
    assert.equal(secondaryCandidate(card, {...review, publish_policy}), null);
  }
});

test('review rows follow both sides of a hunk, even when source lines look like diff headers', () => {
  const patch = 'diff --git a/a file b/a file\n--- a/a file\t\n+++ b/a file\t\n@@ -9,3 +12,3 @@\n --- keep\n--- before\n+++ after\n tail\n\\ No newline at end of file\n';
  const [file] = reviewFiles(patch);
  assert.equal(file.path, 'a file');
  assert.deepEqual(file.lines.filter(row => row.anchor).map(row => [row.anchor.line, row.anchor.side, row.k]), [
    [12, 'new', 'ctx'], [10, 'old', 'del'], [13, 'new', 'add'], [14, 'new', 'ctx'],
  ]);
});

test('threads attach to the current attempt only and retain history and unresolved comments', () => {
  const anchor = {path: 'a file', line: 12, side: 'new'};
  const inline = {id: 'a', attempt_id: 'current', ...anchor, resolved_at: null};
  const old = {id: 'b', attempt_id: 'prior', ...anchor, outdated: true, resolved_at: null};
  const general = {id: 'c', attempt_id: 'current', line: null, resolved_at: 'yesterday'};
  const threads = reviewThreads('current', [inline, old, general]);
  assert.deepEqual(threads.at(anchor), [inline]);
  assert.deepEqual(threads.general, [general]);
  assert.deepEqual(threads.history.get('prior'), [old]);
  assert.deepEqual(threads.unresolved, [inline, old]);
});

// 1.09: the controller completes the card without publication for patch_only and for delegated children (board/review.rs).
test('local completion follows the controller: patch_only or a delegated child, never a network policy alone', async () => {
  const {localCompletion} = await import('../src/lib/review.js');
  const card = {status: 'review', body: 'Fix it.'};
  assert.equal(localCompletion(card, {publish_policy: 'patch_only'}), true);
  for (const publish_policy of ['draft_pr', 'approval', 'auto_merge']) {
    assert.equal(localCompletion(card, {publish_policy}), false);
    assert.equal(localCompletion({...card, parent_id: 'parent'}, {publish_policy}), true);
    assert.equal(localCompletion({...card, body: 'entropy:delegated-child:v1\n{}'}, {publish_policy}), true);
    assert.equal(localCompletion({...card, body: 'entropy:assigned-child:v1\n{}'}, {publish_policy}), true);
    assert.equal(localCompletion({...card, body: 'see entropy:assigned-child:v1\n'}, {publish_policy}), false);
  }
  assert.equal(localCompletion(card, null), false);
});

// t_f72b10cd: an armed local approval belongs to one card, attempt, policy and revision.
test('the local approval key changes with project, card, attempt, policy and revision', async () => {
  const {localApprovalKey} = await import('../src/lib/review.js');
  const card = {id: 'c1', project_id: 'p1'}, review = {attempt_id: 'a1', publish_policy: 'patch_only', checks: {candidate_revision: 'r1'}};
  const key = localApprovalKey(card, review);
  assert.equal(localApprovalKey({...card}, {...review, checks: {...review.checks}}), key);
  for (const [c, r] of [[{...card, id: 'c2'}, review], [{...card, project_id: 'p2'}, review], [card, {...review, attempt_id: 'a2'}],
    [card, {...review, publish_policy: 'draft_pr'}], [card, {...review, checks: {candidate_revision: 'r2'}}], [card, {...review, checks: null}]]) {
    assert.notEqual(localApprovalKey(c, r), key);
  }
});
