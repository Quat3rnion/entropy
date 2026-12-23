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

test('feed settings use the mode; older boolean settings map to it and the boolean is not sent back', async () => {
  const {feedForm, FEED_MODES, guideReason, FEED_FORGES, ANYONE_WARNING} = await import('../src/lib/forgeFeed.js');
  const base = {enabled: true, interval_seconds: 60, people: []};
  assert.deepEqual(feedForm({...base, mode: 'anyone', allowlist_enabled: false}), {...base, mode: 'anyone'});
  assert.equal(feedForm({...base, allowlist_enabled: true}).mode, 'listed'); assert.equal(feedForm({...base, allowlist_enabled: false}).mode, 'collaborators');
  assert.deepEqual(FEED_MODES.map(m => m.id), ['collaborators', 'listed', 'anyone']);
  assert.equal(FEED_FORGES, 'Entropy reads this activity from GitHub and GitLab only.'); assert.doesNotMatch(JSON.stringify(FEED_MODES), /Gitea|Forgejo/); assert.match(ANYONE_WARNING, /stranger can start paid runs/);
  assert.match(guideReason('collaborators'), /write access/); assert.match(guideReason('listed'), /not on the list/); assert.ok(guideReason('').length);
});
