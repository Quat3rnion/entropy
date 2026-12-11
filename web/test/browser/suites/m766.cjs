const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm766');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const session = 'ses-m766';
const checkpoint = {id: 'cp-m766', session_id: session, message_index: 1, step: 0, changed: ['notes.txt']};
const at = '2026-12-01T10:00:00Z';
const entries = [{index: 1, role: 'user', text: 'Edit the notes', at}, {index: 2, role: 'assistant', text: 'Notes updated.', at}];

module.exports = suite('m766', [
  {name: 'm766 chat: preview, confirm, kept edits, reverted turn, redo and slash undo', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, fn: async t => {
    const transcripts = {[session]: entries};
    const calls = [];
    const rewind = reverted => { transcripts[session] = entries.map(e => ({...e, reverted, redoable: reverted})); };
    H.fakeChat(t, {sessions: [H.SESS(session, 'Rewind demo')], transcript: transcripts});
    await fake(t.page).route(['GET /api/checkpoints'], r => json(r, [checkpoint]), {url: /\/api\/checkpoints\?session=/});
    await fake(t.page).route(['GET /api/checkpoints/{id}/diff'], r => {
      calls.push('diff');
      return json(r, {diff: '-edited\n+original\n', restored: ['notes.txt'], kept: ['manual.txt'], conflicts: ['manual.txt']});
    }, {url: '**/api/checkpoints/cp-m766/diff'});
    await fake(t.page).route(['POST /api/checkpoints/{id}/restore'], r => {
      calls.push(r.request().postDataJSON());
      rewind(true);
      return json(r, {restored: ['notes.txt'], kept: ['manual.txt'], conflicts: ['manual.txt']});
    }, {url: '**/api/checkpoints/cp-m766/restore'});
    await fake(t.page).route(['POST /api/sessions/{id}/redo', 'POST /api/sessions/{id}/undo'], r => {
      const verb = r.request().url().split('/').at(-1);
      calls.push(verb); rewind(verb === 'undo');
      return json(r, {restored: ['notes.txt'], kept: [], conflicts: []});
    }, {url: /\/api\/sessions\/ses-m766\/(undo|redo)$/});
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Rewind demo/);
    await t.page.getByRole('button', {name: 'Restore to before this'}).click();
    const dialog = t.page.getByRole('dialog', {name: 'Restore to before this'});
    const confirm = dialog.getByRole('button', {name: 'Confirm restore'});
    await confirm.waitFor();
    assert.deepEqual(calls, ['diff']);
    assert.match(await dialog.getByLabel('Restore diff').innerText(), /\+original/);
    assert.match(await dialog.innerText(), /Conflicts[\s\S]*manual.txt/);
    await confirm.click();
    await dialog.getByText('Restore complete.').waitFor();
    assert.deepEqual(calls, ['diff', {force: false}]);
    await dialog.getByRole('button', {name: 'Close'}).click();
    await t.page.locator('[data-reverted-bar]').getByRole('button', {name: 'Redo'}).click();
    await t.page.locator('[data-reverted=true]').first().waitFor({state: 'detached'});
    assert.equal(calls.at(-1), 'redo');
    await H.composer(t).fill('/undo');
    await H.composer(t).press('Enter');
    await t.page.locator('[data-reverted-bar]').waitFor();
    assert.equal(calls.at(-1), 'undo');
    await H.noOverflow(t);
  }},
  {name: 'm766 viewer chat cannot access the restore action', needs: ['project'], noWaitRows: true, fn: async t => {
    H.fakeChat(t, {sessions: [H.SESS(session, 'Rewind demo')], transcript: {[session]: entries}});
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}}));
    await fake(t.page).route(['GET /api/checkpoints'], () => { throw new Error('Viewer requested operator checkpoints'); }, {url: /\/api\/checkpoints\?session=/});
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Rewind demo/);
    await H.conv(t).getByText('Notes updated.').waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Restore to before this'}).count(), 0);
  }},
  {name: 'm766 card attempt: restore and redo from a Zen tool group', needs: ['project'], fn: async t => {
    const project = t.data.projectId;
    const card = {id: 'card-m766', project_id: project, title: 'Card rewind demo', body: '', status: 'review', priority: 1, dependencies: [], created_at: at};
    const result = {restored: ['notes.txt'], kept: [], conflicts: []};
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: /\/api\/board\?/});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: new RegExp(`/api/projects/${project}/cards(\\?.*)?$`)});
    await fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => { const empty = emptyCardRead(r); if (empty) return empty;
      const path = new URL(r.request().url()).pathname;
      if (path.endsWith('/transcript')) return json(r, {
        session: H.SESS(session, 'Attempt', 'completed'), runs: [session], entries: [
          entries[0], {index: 3, role: 'tool', at, text: '{"name":"attributed_edit","arguments":{"path":"notes.txt"},"output":"recorded notes.txt"}'}, entries[1],
        ],
      });
      return json(r, path.endsWith('/card-m766') ? card : /\/(events|patch|attempts)$/.test(path) ? [] : path.endsWith('/best-of') ? null : {}); // a card with no best-of batch reads null, as the controller answers
    }, {url: /\/api\/cards\/card-m766(\/[a-z-]+)?$/});
    await fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: '**/api/checks/card-m766'});
    await fake(t.page).route(['GET /api/checkpoints'], r => json(r, [{...checkpoint, card_id: card.id, attempt_id: 'attempt-m766', message_index: null}]), {url: '**/api/checkpoints?card=card-m766'});
    await fake(t.page).route(['GET /api/checkpoints/{id}/diff'], r => json(r, {...result, diff: '-edited\n+original\n'}), {url: '**/api/checkpoints/cp-m766/diff'});
    await fake(t.page).route(['POST /api/checkpoints/{id}/restore'], r => json(r, result), {url: '**/api/checkpoints/cp-m766/restore'});
    await fake(t.page).route(['POST /api/sessions/{id}/redo'], r => json(r, result), {url: '**/api/sessions/ses-m766/redo'});
    await t.open({view: 'board'}); await t.openDrawer(card.title);
    await t.inspect('Execution'); const transcript = t.page.locator('[data-card-transcript]');
    const zen = transcript.getByRole('button', {name: 'Zen'});
    await zen.waitFor();
    if (await zen.getAttribute('aria-pressed') === 'false') await zen.click();
    const toolGroup = transcript.locator('[data-zen-group]');
    await toolGroup.getByRole('button', {name: /Show the steps/}).click();
    await toolGroup.getByRole('button', {name: 'Restore to before this'}).click();
    const dialog = t.page.getByRole('dialog', {name: 'Restore to before this'});
    await dialog.getByRole('button', {name: 'Confirm restore'}).click();
    await dialog.getByText('Restore complete.').waitFor();
    await dialog.getByRole('button', {name: 'Redo'}).click();
    await dialog.getByText('Redo complete.').waitFor();
  }},
]);
