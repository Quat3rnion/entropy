import test from 'node:test';
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';

// Exercise store actions without a DOM or the browser-only push worker.
const hooks = registerHooks({
  load(url, context, next) {
    if (url.endsWith('/webPush.js')) return {format:'module', shortCircuit:true, source:'export async function clearPush() {}'};
    return next(url, context);
  }
});
globalThis.$state = value => value;
const {ui, openProject, closeProject, refreshSessions, signOut, submit, selectCard} = await import('../src/lib/store.svelte.js');
hooks.deregister();

test('cancel preserves the current destination and only discarded records are reset', async () => {
  const {registerDraft} = await import('../src/lib/unsaved.js');
  globalThis.location = new URL('https://fixture.invalid/');
  globalThis.history = {replaceState() {}};
  let record = 'unsaved', note = 'also unsaved';
  const release = registerDraft({scope:'card', label:'workflow', dirty:() => !!record, discard:() => record = ''});
  const stop = registerDraft({scope:'view', label:'goal', dirty:() => !!note, discard:() => note = ''});
  const original = ui.view;
  globalThis.confirm = () => false;
  ui.view = 'memory';
  openProject('other');
  selectCard('other');
  assert.equal(ui.view, original);
  assert.equal(ui.project, '');
  assert.equal(ui.selected, '');
  assert.equal(record, 'unsaved');
  globalThis.confirm = () => true;
  ui.tab = 'workflow';
  assert.equal(record, '');
  assert.equal(note, 'also unsaved');
  release(); stop();
});

test('a pending rebuild excludes duplicates but not another card review', async () => {
  const rebuild = Promise.withResolvers();
  let calls = 0;
  const start = () => submit(() => { calls++; return rebuild.promise; }, 'Rebuilt.', 'dev', {key:'env:dev', label:'Rebuilding dev'});
  const pending = start();
  assert.equal(await submit(async () => {}, 'Reviewed.', 'another card'), true);
  assert.equal(await start(), false);
  assert.equal(calls, 1);
  rebuild.resolve();
  assert.equal(await pending, true);
  assert.equal(ui.receipts.length, 2);
});

test('late session titles and errors cannot cross project generations or logout', async () => {
  globalThis.location = new URL('https://fixture.invalid/');
  globalThis.history = {replaceState() {}};
  const pending = [];
  globalThis.fetch = async path => {
    if (path.startsWith('/api/sessions?')) return new Promise(resolve => pending.push(resolve));
    return Response.json(path.includes('/board?') ? {cards:[]} : []);
  };
  openProject('A');
  openProject('B');
  openProject('A');
  const current = refreshSessions();
  pending[3](Response.json([{id:'current'}]));
  await current;
  pending[0](Response.json([{id:'old A'}]));
  pending[1](Response.json({error:'old B'}, {status:503}));
  pending[2](Response.json([{id:'superseded'}]));
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(ui.sessions, [{id:'current'}]);
  assert.equal(ui.sessionsError, '');
  const late = refreshSessions();
  await signOut();
  pending[4](Response.json([{id:'private'}]));
  await late;
  assert.equal(ui.sessions, null);
  const closing = refreshSessions();
  closeProject();
  pending[5](Response.json({error:'closed'}, {status:503}));
  await closing;
  assert.equal(ui.sessionsError, '');
});
