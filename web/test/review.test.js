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
