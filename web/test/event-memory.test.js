import test from 'node:test';
import assert from 'node:assert/strict';
import {eventCost, eventPath, citationOptions} from '../src/lib/eventMemory.js';

test('event memory uses scoped routes and never renders unknown cost as zero', () => {
  assert.equal(eventPath('project/a', 'team#1'), '/projects/project%2Fa/profiles/team%231/event-memory');
  assert.equal(eventPath('project/a', ''), '/projects/project%2Fa/event-memory');
  assert.equal(eventCost(null), 'Unknown');
  assert.equal(eventCost(0), '$0.00');
});

test('citations select only loaded live events, not summaries or tombstones', () => {
  assert.deepEqual(citationOptions([
    {seq: 7, kind: 'message'},
    {seq: 9, kind: 'purged'},
    {seq: 7, kind: 'episode'}
  ]), [{value: '7', label: '#7 · message', sub: ''}]);
});
