import {test} from 'node:test';
import assert from 'node:assert/strict';
import {queueRows, cardProjects, queueItem, cardTitles, cancelText} from '../src/lib/queue.js';

const I = (id, kind, target_id, project_id = 'prj-a', enqueued_at = '2026-12-01T10:00:00.000000000Z') => ({id, provider_id: 'prv-1', kind, target_id, project_id, enqueued_at});
const SCHED = [{id: 'sch-p', project_id: 'prj-a', target: {type: 'prompt', text: 'Summarise   the open\nreview cards for the standup and list blockers please'}},
  {id: 'sch-c', project_id: 'prj-a', target: {type: 'card', id: 'card-1'}}, {id: 'sch-old', project_id: 'prj-a', card_id: 'card-2'}, {id: 'sch-none', project_id: 'prj-a'}];
const ctx = {schedules: SCHED, cards: cardTitles([[{id: 'card-1', title: 'Fix login'}], [{id: 'card-9', title: 'Other project card'}]]), projectName: id => ({'prj-a': 'Alpha'})[id] ?? ''};

test('queueRows: items kept in controller (drain) order; rows with items but no depth stay; malformed items are dropped', () => {
  const r = queueRows([{provider_id: 'prv-1', depth: 2, items: [I('q2', 'schedule', 'sch-c'), {kind: 'x'}, I('q1', 'schedule', 'sch-p')]}, {provider_id: 'prv-2', depth: 0, items: [I('q3', 'card', 'card-1')]}, {provider_id: 'prv-3', depth: 0, items: []}], [{id: 'prv-1', name: 'Main'}]);
  assert.deepEqual(r.map(x => [x.provider_id, x.items.map(i => i.id)]), [['prv-1', ['q2', 'q1']], ['prv-2', ['q3']]]);
  assert.equal(queueRows([{provider_id: 'prv-1', depth: 1}])[0].items, null);
});

test('cardProjects: only projects whose cards name an item, each once', () => {
  const rows = queueRows([{provider_id: 'p', depth: 4, items: [I('a', 'card', 'card-1', 'prj-a'), I('b', 'schedule', 'sch-c', 'prj-a'), I('c', 'schedule', 'sch-p', 'prj-b'), I('d', 'card', 'c', 'prj-c'), I('e', 'schedule', 'sch-gone', 'prj-d')]}]);
  assert.deepEqual(cardProjects(rows, SCHED), ['prj-a', 'prj-c']);
  assert.deepEqual(cardProjects(rows, null), ['prj-a', 'prj-c']);
  assert.deepEqual(cardProjects([{items: null}], SCHED), []);
});

test('queueItem: a scheduled prompt is named by its text, a scheduled card by the card title, with the project name and time', () => {
  const p = queueItem(I('q1', 'schedule', 'sch-p'), ctx);
  assert.equal(p.kindLabel, 'scheduled prompt'); assert.equal(p.name, '\u201cSummarise the open review cards for the standup and list bl\u2026\u201d'); assert.equal(p.project, 'Alpha'); assert.equal(p.at, '2026-12-01T10:00:00.000000000Z'); assert.equal(p.missing, false);
  const c = queueItem(I('q2', 'schedule', 'sch-c'), ctx);
  assert.deepEqual([c.kindLabel, c.name, c.ref, c.missing], ['scheduled card', 'Fix login', '1', false]);
  const old = queueItem(I('q3', 'schedule', 'sch-old'), ctx);
  assert.deepEqual([old.name, old.ref, old.missing], ['A card whose title is not loaded', '2', true]);
});

test('queueItem: never a raw id as the name; says what is missing', () => {
  assert.equal(queueItem(I('q', 'schedule', 'sch-gone'), ctx).name, 'A schedule that no longer exists');
  assert.equal(queueItem(I('q', 'schedule', 'sch-none'), ctx).name, 'A schedule with no target');
  assert.equal(queueItem(I('q', 'schedule', 'sch-p'), {...ctx, schedules: null}).name, 'A schedule (the schedule list is not loaded)');
  const card = queueItem(I('q', 'card', 'card-9', 'prj-b'), ctx); assert.deepEqual([card.kindLabel, card.name, card.project], ['card', 'Other project card', 'b']);
  const odd = queueItem(I('q', 'webhook', 'wh-1', ''), ctx); assert.deepEqual([odd.name, odd.project, odd.missing], ['A webhook item', 'no project', true]);
  for (const x of [queueItem(I('q', 'card', 'card-zz'), ctx), queueItem(I('q', '', 'x'), ctx)]) assert.ok(!/card-zz|^x$/.test(x.name), x.name);
});

test('cancelText: removed or already gone', () => {
  assert.equal(cancelText({id: 'q', removed: true}, 'Fix login'), 'Cancelled Fix login.');
  assert.equal(cancelText({id: 'q', removed: false}, 'Fix login'), 'Fix login was no longer queued: it had already run or been removed.');
});
