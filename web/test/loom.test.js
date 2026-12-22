import test from 'node:test';
import assert from 'node:assert/strict';
import * as loom from '../src/lib/loom.js';

test('top-k membership requires both ranks; numeric mismatches exclude missing evidence', () => {
  const dispatch = {logits: {tokens: [
    {baseline_rank: 3, candidate_rank: 2, baseline: 0, candidate: 1},
    {baseline_rank: 2, candidate_rank: 4, baseline: 1, candidate: null},
    {baseline_rank: null, candidate_rank: 1},
    {baseline_rank: 1, candidate_rank: 1, baseline: 1, candidate: 1}
  ]}};
  const result = loom.numerics(dispatch, 2);
  assert.deepEqual(result.tokens.map(t => t.membership), ['Entered', 'Left', 'Unavailable', 'In both']);
  assert.equal(result.compared, 2);
  assert.equal(result.mismatches, 1);
  assert.equal(loom.numerics(dispatch, 1).tokens[0].membership, 'Outside both');
});

test('open a dispatch-bearing run by default, without hiding failed runs', () => {
  const failed = {id: 'a', dispatches: []}, completed = {id: 'b', dispatches: [{id: 'd'}]};
  assert.equal(loom.selectRun([failed, completed]), completed);
  assert.equal(loom.selectRun([failed, completed], 'a'), failed);
  assert.equal(loom.selectRun([failed]), failed);
});

test('GPU elapsed time uses timestamps, breaks at gaps and separates estimates', () => {
  const samples = [
    {time_ns: 20, power_w: 5, kind: 'measured'},
    {time_ns: 30, power_w: null, kind: 'measured'},
    {time_ns: 50, power_w: 7, kind: 'measured'},
    {time_ns: 55, power_w: 8, kind: 'estimated'},
    {time_ns: 60, power_w: 0, kind: 'estimated'},
    {time_ns: null, power_w: 99}
  ];
  const plot = loom.timeline(samples, 'power_w');
  assert.deepEqual(plot.domain, [0, 8]);
  assert.equal(plot.duration, 40);
  assert.deepEqual(plot.points.map(p => p?.x), [0, undefined, 75, 87.5, 100, undefined]);
  assert.deepEqual(plot.points.map(p => !!p?.connected), [false, false, false, false, true, false]);
  assert.deepEqual(loom.timeline(samples, 'temp_c').domain, []);
});

test('latency plots share an axis, keep zero and never infer a missing median', () => {
  const plot = loom.distribution({
    baseline: {range_ns: [0, 50], median_ns: 25, trials_ns: [10, null, 45]},
    candidate: {trials_ns: [20, 100]}
  });
  assert.deepEqual(plot.domain, [0, 100]);
  assert.deepEqual(plot.rows[0].samples, [10, 45]);
  assert.deepEqual(plot.rows[0].range, [0, 50]);
  assert.equal(plot.rows[1].median, null);
  assert.deepEqual(loom.distribution(null).domain, []);
  assert.equal(loom.position(5, [5, 5]), 50);
});

test('a slower guard reports a host regression independently of faster device time', () => {
  const guard = {
    kind: 'guard', host: {baseline: {median_ns: 80}, candidate: {median_ns: 100}},
    device: {baseline_ns: 30, candidate_ns: 20}
  };
  assert.equal(loom.latencyChange(guard), 'Guard regression · +25%');
  assert.equal(loom.latencyChange({kind: 'guard', host: {
    baseline: {median_ns: 100}, candidate: {median_ns: 103}
  }}), 'Slower · +3%');
  assert.equal(loom.latencyChange({...guard, kind: 'profile'}), 'Profile · nonqualifying');
  assert.equal(loom.latencyChange({host: {baseline: {median_ns: 80}, candidate: null}}), 'Unavailable');
});

test('a zero logit is evidence, a missing rank is not a top-k exit, and false is a mismatch', () => {
  const dispatch = {
    correctness: {bitwise: false, mismatches: 2},
    logits: {first_divergence: 0, tokens: [
      {step: 0, token: 'A', baseline: 0, candidate: -0.125, baseline_rank: 1, candidate_rank: 3},
      {step: 0, token: 'B', baseline: 1, candidate: null, baseline_rank: 2, candidate_rank: null}
    ]}
  };
  const result = loom.numerics(dispatch);
  assert.equal(result.bitwise, 'Mismatch');
  assert.equal(result.tokens[0].error, 0.125);
  assert.equal(result.tokens[0].rankChange, 2);
  assert.equal(result.tokens[1].error, null);
  assert.equal(result.tokens[1].rankChange, null);
  assert.equal(loom.numerics({}).bitwise, 'Unavailable');
});
