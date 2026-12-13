// 1.06: long component actions use scoped busy keys instead of the global ui.busy lock. A slow rebuild,
// drain or draft must not disable unrelated controls, and a second press on the same target must not
// start a second effect. The template and script checks parse each caller with the Svelte compiler; the
// render checks compile CardAutoRun and CardPlan for the server and read the disabled state they render.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {registerHooks} from 'node:module';
import {parse, compile, compileModule} from 'svelte/compiler';

const CALLERS = ['CardAutoRun', 'CardPlan', 'QueuedWork', 'PlansView', 'HubComposer', 'ConversationsView', 'Goals',
  'PluginsView', 'EnvironmentsPanel', 'HostsView', 'RecipesView'];
const source = name => readFileSync(new URL(`../src/components/${name}.svelte`, import.meta.url), 'utf8');

function walk(node, visit) {
  if (!node || typeof node !== 'object') return;
  if (Array.isArray(node)) { node.forEach(n => walk(n, visit)); return; }
  if (typeof node.type === 'string') visit(node);
  for (const [key, value] of Object.entries(node)) {
    if (key === 'parent' || key === 'metadata') continue;
    if (value && typeof value === 'object') walk(value, visit);
  }
}
const member = (node, object, property) => node.type === 'MemberExpression' && !node.computed &&
  node.object.type === 'Identifier' && node.object.name === object && node.property.name === property;
const ast = name => parse(source(name), {modern: true});
const line = (name, offset) => source(name).slice(0, offset).split('\n').length;

for (const name of CALLERS) {
  test(`${name}: controls and effects do not read the global ui.busy lock`, () => {
    const hits = [];
    walk(ast(name), node => { if (member(node, 'ui', 'busy')) hits.push(line(name, node.start)); });
    assert.deepEqual(hits, [], `ui.busy is read at lines ${hits.join(', ')}`);
  });

  test(`${name}: every submit names a scoped key and a progress label`, () => {
    const calls = [];
    walk(ast(name), node => {
      if (node.type !== 'CallExpression' || node.callee.type !== 'Identifier' || node.callee.name !== 'submit') return;
      const options = node.arguments[3];
      const keys = options?.type === 'ObjectExpression' ? options.properties.map(p => p.key?.name) : [];
      calls.push({at: line(name, node.start), key: keys.includes('key'), label: keys.includes('label')});
    });
    assert.ok(calls.length, 'the component has no submit call');
    assert.deepEqual(calls.filter(c => !c.key || !c.label), [], 'a submit call has no {key, label} options');
  });

  // The compiler accepts an undeclared name as a global, so a dropped store import only fails at run time.
  test(`${name}: every store name it uses is imported`, () => {
    const tree = ast(name), imported = new Set();
    for (const node of tree.instance.content.body) if (node.type === 'ImportDeclaration') node.specifiers.forEach(s => imported.add(s.local.name));
    const used = new Set();
    walk(tree, node => { if (node.type === 'Identifier' && ['ui', 'submit', 'isBusy'].includes(node.name)) used.add(node.name); });
    assert.deepEqual([...used].filter(id => !imported.has(id)), []);
  });

  // With several scoped actions running at once, ui.failure can hold another action's error by the time this one reads it.
  test(`${name}: an action reports its own error, not the shared ui.failure`, () => {
    const hits = [];
    walk(ast(name), node => { if (member(node, 'ui', 'failure')) hits.push(line(name, node.start)); });
    assert.deepEqual(hits, [], `ui.failure is read at lines ${hits.join(', ')}`);
  });
}

// Server-render the card controls. The store module and components compile for the server, so runes are plain values.
const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format: 'module', shortCircuit: true, source: 'export async function clearPush() {}'};
    if (url.startsWith('file:') && (url.endsWith('.svelte') || url.endsWith('.svelte.js'))) {
      const filename = fileURLToPath(url), text = readFileSync(filename, 'utf8');
      const out = url.endsWith('.svelte') ? compile(text, {generate: 'server', filename}) : compileModule(text, {generate: 'server', filename});
      return {format: 'module', shortCircuit: true, source: out.js.code};
    }
    return next(url, context);
  }
});
const {render} = await import('svelte/server');
const {ui} = await import('../src/lib/store.svelte.js');
const CardAutoRun = (await import('../src/components/CardAutoRun.svelte')).default;
const CardPlan = (await import('../src/components/CardPlan.svelte')).default;
hooks.deregister();

const html = (Component, props) => render(Component, {props}).body;
// The opening tag of each button whose text matches, with whether it is disabled.
const buttons = (body, text) => [...body.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)]
  .filter(m => text.test(m[2])).map(m => /\sdisabled(?:=|\s|$)/.test(m[1]));
function reset() { ui.busy = false; ui.pending = {}; ui.moving = {}; }

test('CardAutoRun: a run on another card or an unrelated lock leaves Run automatically enabled; the same card disables it', () => {
  reset();
  const card = {id: 'card-a', title: 'Alpha', status: 'ready'};
  assert.deepEqual(buttons(html(CardAutoRun, {card}), /^(Run automatically|Running\.\.\.)$/), [false]);
  ui.busy = true;
  assert.deepEqual(buttons(html(CardAutoRun, {card}), /^(Run automatically|Running\.\.\.)$/), [false], 'a global lock from another action blocks the run');
  ui.busy = false;
  ui.pending['card:card-b'] = {label: 'Running Beta', started: 0, project: ''};
  assert.deepEqual(buttons(html(CardAutoRun, {card}), /^(Run automatically|Running\.\.\.)$/), [false], 'a run on another card blocks this card');
  ui.pending['card:card-a'] = {label: 'Running Alpha', started: 0, project: ''};
  assert.deepEqual(buttons(html(CardAutoRun, {card}), /^(Run automatically|Running\.\.\.)$/), [true], 'a second run on the same card is offered');
  reset();
});

test('CardPlan: approval controls follow the card key, not the global lock', () => {
  reset();
  const card = {id: 'card-a', title: 'Alpha', status: 'plan_ready', plan: {state: 'proposed', revision: 2, draft: {steps: ['one'], files: [], checks: []}}};
  const approve = () => buttons(html(CardPlan, {card}), /^(Approve and run|Approve plan only|Edit plan)$/);
  assert.deepEqual(approve(), [false, false, false]);
  ui.busy = true;
  assert.deepEqual(approve(), [false, false, false], 'a global lock from another action blocks plan approval');
  ui.busy = false;
  ui.pending['card:card-b'] = {label: 'Running Beta', started: 0, project: ''};
  assert.deepEqual(approve(), [false, false, false], 'a run on another card blocks plan approval');
  ui.pending['card:card-a'] = {label: 'Running Alpha', started: 0, project: ''};
  assert.deepEqual(approve(), [true, true, true], 'approval is offered while the same card has an action in flight');
  reset();
});
