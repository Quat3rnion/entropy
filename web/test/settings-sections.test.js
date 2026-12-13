import {test} from 'node:test';
import assert from 'node:assert/strict';
import {CC_GROUPS, CC_SECTIONS, CC_SUBSECTIONS, sectionTopics, subsectionFor} from '../src/lib/settingsSections.js';

test('every Control Center section is listed once, and every subsection belongs to a section', () => {
  const ids = CC_SECTIONS.map(s => s.id);
  assert.equal(new Set(ids).size, ids.length);
  assert.equal(ids.length, CC_GROUPS.reduce((n, g) => n + g[3].length, 0));
  for (const [heading, , section] of CC_SUBSECTIONS) assert.ok(ids.includes(section), `${heading} names unknown section ${section}`);
});

test('a search that names one panel lands on that panel; the section name alone lands on the section', () => {
  assert.equal(subsectionFor('project', ['run', 'budget']), 'run-budget-settings');
  assert.equal(subsectionFor('project', ['repository', 'map']), 'repo-map-settings');
  assert.equal(subsectionFor('project', ['project', 'workflow']), undefined);
  assert.equal(subsectionFor('project', ['budget', 'nonsense']), undefined);
  assert.equal(subsectionFor('health', ['run', 'budget']), undefined);
});

test('Project workflow search words include its panels', () => {
  for (const word of ['run budget', 'repository map', 'worker sandbox']) assert.match(sectionTopics('project').toLowerCase(), new RegExp(word));
  assert.match(sectionTopics('providers'), /OAuth/);
});
