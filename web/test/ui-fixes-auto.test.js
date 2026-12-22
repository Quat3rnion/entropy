// Regressions for the automation and intelligence view fixes (UI review t_4d4884c2, AI-1, AI-6, AI-7, AI-19, AI-23).
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {VIEW_TARGETS, settingsFields, settingsDraft, settingsPayload, settingsProblems, settingsDiagnostics, cursorKey, readCursor, writeCursor, syncLabel, syncText, emitRisk} from '../src/lib/catalog.js';
import {RECIPE_TEMPLATE} from '../src/lib/recipes.js';

test('AI-1: every Control Center target names a page that SettingsView renders', () => {
  const src = readFileSync(new URL('../src/components/SettingsView.svelte', import.meta.url), 'utf8');
  const pages = new Set([...src.matchAll(/section === '([a-z-]+)'/g)].map(m => m[1]));
  for (const [key, t] of Object.entries(VIEW_TARGETS)) if (t.cc) assert.ok(pages.has(t.cc), `${key} points to missing page ${t.cc}`);
  assert.equal(VIEW_TARGETS['settings:access'].cc, 'auth');
});

const SETTINGS = [
  {key: 'provider', label: 'Search provider', kind: 'select', default: 'searxng', choices: ['searxng', 'brave'], required: true, description: 'Which engine.'},
  {key: 'base_url', label: 'Base URL', kind: 'text', default: null, description: ''},
  {key: 'api_key', label: 'API key', kind: 'secret', default: null, description: ''},
  {key: 'count', label: 'Default count', kind: 'number', default: 5, description: ''},
  {key: 'safe', label: 'Safe search', kind: 'boolean', default: true, description: ''}
];

test('AI-6: the form starts from stored values, then defaults; a stored secret is never shown', () => {
  assert.deepEqual(settingsFields({manifest: {settings: SETTINGS}}).map(f => f.key), ['provider', 'base_url', 'api_key', 'count', 'safe']);
  assert.deepEqual(settingsFields({manifest: {}}), []);
  const d = settingsDraft(SETTINGS, {provider: 'brave', api_key: '[configured]'});
  assert.deepEqual(d.values, {provider: 'brave', base_url: '', api_key: '', count: '5', safe: true});
  assert.deepEqual(d.configured, {api_key: true});
  assert.equal(settingsDraft(SETTINGS, {}).values.provider, 'searxng');
});

test('AI-6: the payload keeps a configured secret by omitting it, clears empty text and types numbers', () => {
  const d = settingsDraft(SETTINGS, {api_key: '[configured]'});
  assert.deepEqual(settingsPayload(SETTINGS, d.values, d.configured), {provider: 'searxng', base_url: null, count: 5, safe: true});
  assert.deepEqual(settingsPayload(SETTINGS, {...d.values, api_key: 'new', count: '', base_url: ' https://x '}, d.configured), {provider: 'searxng', base_url: 'https://x', api_key: 'new', count: null, safe: true});
  assert.deepEqual(settingsPayload(SETTINGS, {...d.values, api_key: ''}, {}), {provider: 'searxng', base_url: null, count: 5, safe: true});
});

test('AI-6: problems mirror the controller per field; diagnostics map to fields by key and code', () => {
  const d = settingsDraft(SETTINGS, {});
  assert.deepEqual(settingsProblems(SETTINGS, d.values, d.configured), {});
  assert.match(settingsProblems(SETTINGS, {...d.values, provider: ''}, {}).provider, /required/);
  assert.match(settingsProblems(SETTINGS, {...d.values, provider: 'bing'}, {}).provider, /one of: searxng, brave/);
  assert.match(settingsProblems(SETTINGS, {...d.values, count: 'x'}, {}).count, /number/);
  assert.equal(settingsProblems([{key: 's', label: 'S', kind: 'secret', required: true}], {s: ''}, {s: true}).s, undefined);
  const err = {detail: {error: 'invalid plugin', diagnostics: [{key: 'provider', code: 'invalid_choice'}, {key: 'old', code: 'unknown_setting'}, {code: 'invalid_config'}]}};
  const m = settingsDiagnostics(SETTINGS, err);
  assert.match(m.fields.provider, /one of/);
  assert.equal(m.other.length, 2); assert.match(m.other[0], /old/); assert.match(m.other[1], /object/);
  assert.deepEqual(settingsDiagnostics(SETTINGS, new Error('x')), {fields: {}, other: []});
});

test('AI-7: the registry cursor survives a reload in storage, and the label is honest without one', () => {
  const mem = new Map(), storage = {getItem: k => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v), removeItem: k => mem.delete(k)};
  assert.equal(readCursor(storage, 'mcp-registry'), null);
  writeCursor(storage, 'mcp-registry', 'abc:1'); assert.equal(readCursor(storage, 'mcp-registry'), 'abc:1'); assert.equal(mem.get(cursorKey('mcp-registry')), 'abc:1');
  writeCursor(storage, 'mcp-registry', null); assert.equal(readCursor(storage, 'mcp-registry'), null);
  assert.equal(readCursor(null, 'x'), null); assert.doesNotThrow(() => writeCursor({setItem() { throw new Error('quota'); }}, 'x', 'y'));
  assert.equal(syncLabel({syncing: true}), 'Syncing...');
  assert.equal(syncLabel({next: 'abc', state: 'ready'}), 'Sync the next page');
  assert.equal(syncLabel({next: null, state: 'ready'}), 'Sync the first page again');
  assert.equal(syncLabel({next: null, state: 'empty'}), 'Sync now');
});

test('AI-19: the sync result says the counts once and never shows the raw cursor', () => {
  const t = syncText({known: true, fetched: 50, stored: 50, next: 'agency.extremely/agency:0.1.1', error: ''});
  assert.equal(t.match(/50/g).length, 2); assert.doesNotMatch(t, /agency/);
});

test('AI-23: emitting to enabled plugins that can block or fetch needs a confirmation that names them', () => {
  const p = (id, caps, on = true) => ({manifest: {id, name: id.toUpperCase(), capabilities: caps}, enabled: on, trusted: on});
  assert.deepEqual(emitRisk([p('a', ['hooks:observe']), p('b', ['hooks:control']), p('c', ['http:fetch'], false), p('d', ['http:fetch'])]).map(x => x.name), ['B', 'D']);
  assert.deepEqual(emitRisk(null), []);
});

test('AI-11: a new library recipe starts from a template with a parameter', () => {
  assert.match(RECIPE_TEMPLATE, /^name = /m); assert.match(RECIPE_TEMPLATE, /\[parameters\.[a-z]+\]/); assert.match(RECIPE_TEMPLATE, /\{\{[a-z]+\}\}/);
});
