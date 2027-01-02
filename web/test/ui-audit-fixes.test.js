import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {NAV_GROUPS} from '../src/lib/nav.js';
import {CC_SECTIONS, sectionTopics, subsectionFor} from '../src/lib/settingsSections.js';
import {sanitize, DEFAULTS} from '../src/lib/prefs.js';
import {buildSrcdoc} from '../src/lib/interactions.js';
import {needsOf} from '../src/lib/cardDetail.js';

const read = rel => fs.readFileSync(new URL(rel, import.meta.url), 'utf8');

test('every navigation group stays within the 2..5 view limit', () => {
  for (const g of NAV_GROUPS) {
    assert.ok(g.views.length >= 2 && g.views.length <= 5, `${g.id} has ${g.views.length} views`);
  }
});

test('Control Center removes duplicate Plugins/Usage sections and indexes Model routes', () => {
  const ids = CC_SECTIONS.map(s => s.id);
  assert.ok(!ids.includes('plugins'));
  assert.ok(!ids.includes('usage'));
  assert.match(sectionTopics('agents'), /routes/);
  assert.equal(subsectionFor('agents', ['model', 'routes']), 'mr-h');
  assert.equal(subsectionFor('agents', ['fallback']), 'mr-h');
});

test('prefs sanitize clamps inspectorWidth and preserves queueGrouped', () => {
  assert.equal(sanitize({inspectorWidth: 200}).inspectorWidth, 380);
  assert.equal(sanitize({inspectorWidth: 1400}).inspectorWidth, 900);
  assert.equal(sanitize({inspectorWidth: 620}).inspectorWidth, 620);
  assert.equal(sanitize({}).inspectorWidth, DEFAULTS.inspectorWidth);
  assert.equal(sanitize({queueGrouped: true}).queueGrouped, true);
  assert.equal(sanitize({}).queueGrouped, false);
});

test('buildSrcdoc injects active theme color-scheme mode', () => {
  assert.match(buildSrcdoc('<p>hi</p>', {mode: 'dark'}), /color-scheme:\s*dark;/);
  assert.match(buildSrcdoc('<p>hi</p>', {mode: 'light'}), /color-scheme:\s*light;/);
  assert.match(buildSrcdoc('<p>hi</p>', {}), /color-scheme:\s*light dark;/);
});

test('card inspector review tab loads events and checks', () => {
  assert.deepEqual(needsOf('review'), ['events', 'checks']);
});

test('UI audit CSS and component invariants stay intact', () => {
  const css = read('../src/style.css');
  assert.match(css, /th\[aria-sort\] \.th-dir \{ color: var\(--accent\); \}/);
  assert.match(css, /:root:has\(\.live\.toast:not\(\.in-flow\) > \.note\) \.main/);
  const dock = read('../src/components/ChatDock.svelte');
  assert.match(dock, /@media \(max-width: 760px\)[\s\S]*\.chat-launcher \{ display: none; \}/);
  const combo = read('../src/components/Combo.svelte');
  assert.match(combo, /node\.closest\('dialog'\)/);
  const picker = read('../src/components/RulePicker.svelte');
  assert.match(picker, /node\.closest\('dialog'\)/);
});
