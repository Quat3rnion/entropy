import {test} from 'node:test';
import assert from 'node:assert/strict';
import {feedGroups, pollIntervalValid} from '../src/lib/forgeFeed.js';

test('activity is grouped by linked item without discarding unread or historical items', () => {
  const first = 'https://github.com/example/project/pull/17';
  const second = 'https://example.org/group/project/-/issues/18';
  const linked = [{id: 'l1', web_url: 'https://github.com/Example/Project/pull/17', title: 'Publish'},
    {id: 'l2', web_url: second, title: 'Empty issue'}];
  const events = [{id: 'e1', item_url: first, not_on_allowlist: true, read: false},
    {id: 'e2', item_url: first, read: true},
    {id: 'e3', item_url: 'https://github.com/example/project/issues/5', read: false}];
  const groups = feedGroups(linked, events);
  assert.deepEqual(groups.map(g => [g.title, g.events.map(e => e.id), g.unread]),
    [['Publish', ['e1', 'e2'], 1], ['Empty issue', [], 0], ['Forge item', ['e3'], 1]]);
  assert.equal(groups[0].events[0].not_on_allowlist, true);
  assert.equal(groups[0].url, first);
});

test('polling interval accepts whole seconds from 15 to 3600', () => {
  for (const value of [undefined, 0, 14, 15.5, 3601]) assert.equal(pollIntervalValid(value), false);
  for (const value of [15, 60, 3600]) assert.equal(pollIntervalValid(value), true);
});
