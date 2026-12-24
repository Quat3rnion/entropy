import test from 'node:test';
import assert from 'node:assert/strict';
import {eventCost, eventPath, citationOptions, storedFactText} from '../src/lib/eventMemory.js';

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

test('a masked fact is compared with the sent text in one forward scan', () => {
  const M = '[redacted]', same = (stored, sent) => storedFactText(stored, sent) === sent;
  for (const [stored, sent] of [[`key ${M} end`, 'key abc end'], [M, 'x'], [`${M}${M}`, 'xy'], [`a ${M} b ${M} c`, 'a b b b c'], [`a.*${M}`, 'a.*key'], [`a ${M}\n${M}`, 'a 1\n2'], [`a ${M.toUpperCase()}`, 'a 1'], ['plain', 'plain']]) assert.ok(same(stored, sent), stored);
  // Each mask needs a character, the parts keep their order, and the ends do not overlap.
  for (const [stored, sent] of [[`key ${M} end`, 'other'], [M, ''], [`${M}${M}`, 'x'], [`ab${M}ba`, 'aba'], [`ab${M}ba`, 'abba'], [`a${M}b${M}c`, 'a1c1b'], [`a${M}b${M}c`, 'a1bc'], [`a.*${M}`, 'abckey'], ['plain', 'other']]) assert.equal(storedFactText(stored, sent), stored, `${stored} / ${sent}`);
  const stored = `${Array(12).fill(M).join(' a ')} b!`, long = ' a '.repeat(700), start = performance.now();
  assert.equal(storedFactText(stored, `${long} c!`), stored); assert.equal(storedFactText(`${Array(12).fill(M).join(' a ')} z ${M}`, long), `${Array(12).fill(M).join(' a ')} z ${M}`);
  assert.ok(performance.now() - start < 500);
});
