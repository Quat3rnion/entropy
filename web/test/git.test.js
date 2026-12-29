import {test} from 'node:test';
import assert from 'node:assert/strict';
import {gitQuery, rawSafe, shaSafe, pathSafe, isNoDirectory, enrolledDirectory, branchNameProblem, statusView, refLabel, refKind, layoutGraph, cursorExact, mergeCommits, commitView, diffKind, splitPatch, groupBranches, cardOfBranch, branchOptions, stashRef, withPositions, indexMismatch, overridePayload, dirtyRefusal, commitStat, patchPaths, DIFF_FOLD, foldDiff} from '../src/lib/git.js';

test('an SSH checkout is enrolled even without a controller directory', () => {
  assert.equal(enrolledDirectory([{id: 'p', directory: null, ssh_location: {profile_id: 'builder', directory: '/home/dev/app'}}], 'p'), '/home/dev/app');
});

test('queries are encoded and skip empty values; unsafe values are detected', () => {
  assert.equal(gitQuery({project: 'p', limit: 40, since: '', first_parent: 1, branch: 'feature/x'}), '?project=p&limit=40&first_parent=1&branch=feature/x');
  assert.equal(gitQuery({project: 'p', branch: 'feature/c++'}), '?project=p&branch=feature/c%2B%2B');
  assert.ok(rawSafe('feature/x')); assert.ok(!rawSafe('a b')); assert.ok(shaSafe('abc1234')); assert.ok(!shaSafe('xyz1')); assert.ok(pathSafe('src/a.rs')); assert.ok(!pathSafe('my file.txt')); assert.ok(!pathSafe('../x'));
  assert.ok(isNoDirectory('/git/overview?project=p: the project has no enrolled directory (400)')); assert.equal(enrolledDirectory([{id: 'p', directory: null}], 'p'), ''); assert.equal(enrolledDirectory([{id: 'p', directory: '/x'}], 'p'), '/x'); assert.equal(enrolledDirectory([], 'p'), undefined);
});
test('branch names are checked like the controller does', () => {
  assert.equal(branchNameProblem('feature/m718'), ''); assert.match(branchNameProblem(''), /Enter/); assert.match(branchNameProblem('a b'), /spaces/); assert.match(branchNameProblem('-x'), /dash/);
  assert.match(branchNameProblem('a..b'), /not a valid/); assert.match(branchNameProblem('x.lock'), /not a valid/); assert.match(branchNameProblem('a~1'), /cannot contain/);
});
test('status: sync and dirty tone', () => {
  assert.equal(statusView({branch: 'main', upstream: 'origin/main', ahead: 2, behind: 1, dirty_files: 3, head: 'abc'}).sync, '2 ahead, 1 behind');
  assert.equal(statusView({branch: 'main', dirty_files: 0}).sync, 'no upstream'); assert.equal(statusView(null).known, false); assert.equal(refLabel({name: 'main', kind: 'head'}), 'HEAD -> main'); assert.equal(refKind({name: 'feature/x', kind: 'remote'}, new Set(['feature/x'])), 'branch'); assert.equal(refKind({name: 'origin/main', kind: 'remote'}, new Set(['main'])), 'remote');
});
test('graph: a linear history is one lane; a merge opens a lane that closes at the side commit', () => {
  const lin = layoutGraph([{sha: 'c', parents: ['b']}, {sha: 'b', parents: ['a']}, {sha: 'a', parents: []}]);
  assert.equal(lin.lanes, 1); assert.deepEqual(lin.rows.map(r => r.col), [0, 0, 0]); assert.ok(lin.rows[2].root); assert.equal(lin.open, 0);
  // m merges s (side) into b; s and b both come from a.
  const g = layoutGraph([{sha: 'm', parents: ['b', 's']}, {sha: 's', parents: ['a']}, {sha: 'b', parents: ['a']}, {sha: 'a', parents: []}]);
  assert.deepEqual(g.rows.map(r => r.col), [0, 1, 0, 0]); assert.equal(g.lanes, 2); assert.deepEqual(g.rows[0].bottom, [[0, 0], [0, 1]]);
  assert.deepEqual(g.rows[1].top, [[0, 0], [1, 1]]); assert.deepEqual(g.rows[2].bottom, [[0, 0], [1, 0]], 'the side lane folds into the main lane at the fork point'); assert.deepEqual(g.rows[3].top, [[0, 0]]);
  // First parent: the merge's second parent opens no lane.
  const fp = layoutGraph([{sha: 'm', parents: ['b', 's']}, {sha: 'b', parents: ['a']}, {sha: 'a', parents: []}], {firstParent: true}); assert.equal(fp.lanes, 1); assert.ok(fp.rows[0].merge);
});
test('graph: lanes beyond the cap are clipped and reported', () => {
  const rows = [{sha: 'h', parents: ['a', 'b', 'c', 'd']}, {sha: 'a', parents: []}]; const g = layoutGraph(rows, {maxLanes: 2}); assert.ok(g.clipped); assert.equal(g.lanes, 2);
});
test('paging: the since cursor is used only where it is exact; merges drop duplicates', () => {
  assert.ok(cursorExact({firstParent: true, branch: ''})); assert.ok(!cursorExact({firstParent: false, branch: ''})); assert.ok(!cursorExact({firstParent: true, branch: 'dev'}));
  assert.deepEqual(mergeCommits([{sha: 'a'}], [{sha: 'a'}, {sha: 'b'}]).map(c => c.sha), ['a', 'b']);
});
test('commit detail: totals, and the patch split per file with line kinds', () => {
  const v = commitView({summary: {sha: 'abc', files: [{path: 'a.rs', insertions: 2, deletions: 1, binary: false}, {path: 'i.png', insertions: 0, deletions: 0, binary: true}], truncated: true}, patch: 'diff --git a/a.rs b/a.rs\nindex 1..2\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1,2 @@\n-old\n+new\n+more\n ctx\ndiff --git a/i.png b/i.png\nBinary files differ\n'});
  assert.equal(v.ins, 2); assert.equal(v.del, 1); assert.ok(v.truncated); const f = splitPatch(v.patch); assert.deepEqual(f.map(x => x.path), ['a.rs', 'i.png']);
  assert.deepEqual(f[0].lines.map(l => l.k), ['meta', 'meta', 'meta', 'meta', 'hunk', 'del', 'add', 'add', 'ctx']); assert.equal(diffKind('<script>'), 'ctx'); assert.equal(commitView(null).patch, '');
});
test('branches: remote rows are inferred from upstream names; card worktree branches are recognised', () => {
  const g = groupBranches([{name: 'main', current: true, upstream: 'origin/main'}, {name: 'feature/x'}, {name: 'origin/main'}, {name: 'origin'}, {name: 'up/dev'}, {name: 'entropy/card-1234-ab', worktree: '/w'}]);
  assert.deepEqual(g.local.map(b => b.name), ['main', 'entropy/card-1234-ab', 'feature/x', 'up/dev']); assert.deepEqual(g.remote.map(b => b.name), ['origin/main', 'origin']);
  assert.equal(cardOfBranch('entropy/card-1234-ab'), 'card-1234-ab'); assert.equal(cardOfBranch('feature/x'), ''); assert.equal(branchOptions([{name: 'a', current: true, head: 'h'}])[0].sub, 'current | h');
});
test('stash refs, override payload and the dirty refusal', () => {
  assert.equal(stashRef({index: 2}), 'stash@{2}'); const w = withPositions([{index: 0, sha: 'a'}, {index: 0, sha: 'b'}]); assert.deepEqual(w.map(s => s.index), [0, 1]); assert.ok(indexMismatch(w)); assert.ok(!indexMismatch(withPositions([{index: 0}, {index: 1}])));
  assert.deepEqual(overridePayload({model: 'm', skills: ['s'], tool_allow: ['read'], revision: 3}, {worktree: true, base: 'dev'}), {model: 'm', provider: null, skills: ['s'], tool_allow: ['read'], credential_scope: null, worktree: true, base_branch: 'dev', revision: 3});
  assert.deepEqual(overridePayload(null, {worktree: false, base: ''}).base_branch, null);
  assert.equal(dirtyRefusal('the worktree has 2 uncommitted file(s); commit or stash them, or pass force'), 2);
});

// CD-2: the controller sends null when it does not count lines. Null is unknown, never +0 -0.
test('line counts: null is unknown; numbers are shown; a history row with 0/0 from an older controller is unknown', () => {
  assert.deepEqual(commitStat({insertions: 3, deletions: 1}), {known: true, ins: 3, del: 1});
  assert.deepEqual(commitStat({insertions: 0, deletions: 0}), {known: true, ins: 0, del: 0});
  assert.equal(commitStat({insertions: null, deletions: null}).known, false);
  assert.equal(commitStat({insertions: 2, deletions: null}).known, false);
  assert.equal(commitStat({}).known, false);
  assert.equal(commitStat({insertions: 0, deletions: 0}, {history: true}).known, false);
  assert.equal(commitStat({insertions: 4, deletions: 0}, {history: true}).known, true);
});
test('commit view: a file with null counts is unknown, and the totals are unknown too', () => {
  const v = commitView({summary: {sha: 'm', files: [{path: 'a.rs', insertions: null, deletions: null, binary: false}, {path: 'b.rs', insertions: 2, deletions: 0, binary: false}]}, patch: ''});
  assert.equal(v.files[0].ins, null); assert.equal(v.files[0].del, null); assert.equal(v.files[1].ins, 2); assert.equal(v.ins, null); assert.equal(v.del, null);
  const w = commitView({summary: {sha: 'n', files: [{path: 'b.rs', insertions: 2, deletions: 1, binary: false}, {path: 'i.png', insertions: null, deletions: null, binary: true}]}, patch: ''});
  assert.equal(w.ins, 2); assert.equal(w.del, 1, 'a binary file has no line count and does not make the totals unknown');
});
test('patch paths: the set of files that have patch lines, so a row without lines has no Diff target', () => {
  assert.deepEqual([...patchPaths('diff --git a/x.rs b/x.rs\n@@ -1 +1 @@\n-a\n+b\n')], ['x.rs']); assert.equal(patchPaths('').size, 0);
});
test('fold: a diff longer than the limit is folded', () => {
  assert.equal(DIFF_FOLD, 400); assert.ok(foldDiff(401)); assert.ok(!foldDiff(400));
});
