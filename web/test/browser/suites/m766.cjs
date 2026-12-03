const {suite, assert} = require('../lib.cjs');
const {json} = require('./_shared.cjs');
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
    await t.page.route(/\/api\/checkpoints\?session=/, r => json(r, [checkpoint]));
    await t.page.route('**/api/checkpoints/cp-m766/diff', r => {
      calls.push('diff');
      return json(r, {diff: '-edited\n+original\n', restored: ['notes.txt'], kept: ['manual.txt'], conflicts: ['manual.txt']});
    });
    await t.page.route('**/api/checkpoints/cp-m766/restore', r => {
      calls.push(r.request().postDataJSON());
      rewind(true);
      return json(r, {restored: ['notes.txt'], kept: ['manual.txt'], conflicts: ['manual.txt']});
    });
    await t.page.route(/\/api\/sessions\/ses-m766\/(undo|redo)$/, r => {
      const verb = r.request().url().split('/').at(-1);
      calls.push(verb); rewind(verb === 'undo');
      return json(r, {restored: ['notes.txt'], kept: [], conflicts: []});
    });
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
    await t.page.route('**/api/auth/state', r => json(r, {required: true, has_users: true, principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}}));
    await t.page.route(/\/api\/checkpoints\?session=/, () => { throw new Error('Viewer requested operator checkpoints'); });
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Rewind demo/);
    await H.conv(t).getByText('Notes updated.').waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Restore to before this'}).count(), 0);
  }},
  {name: 'm766 card attempt: restore and redo from a Zen tool group', needs: ['project'], fn: async t => {
    const project = t.data.projectId;
    const card = {id: 'card-m766', project_id: project, title: 'Card rewind demo', status: 'review', priority: 1, dependencies: [], created_at: at};
    const result = {restored: ['notes.txt'], kept: [], conflicts: []};
    await t.page.route(/\/api\/board\?/, r => json(r, {cards: [card], decisions: []}));
    await t.page.route(new RegExp(`/api/projects/${project}/cards(\\?.*)?$`), r => json(r, [card]));
    await t.page.route(/\/api\/cards\/card-m766(\/[a-z-]+)?$/, r => {
      const path = new URL(r.request().url()).pathname;
      if (path.endsWith('/transcript')) return json(r, {
        session: H.SESS(session, 'Attempt', 'completed'), runs: [session], entries: [
          entries[0], {index: 3, role: 'tool', at, text: '{"name":"attributed_edit","arguments":{"path":"notes.txt"},"output":"recorded notes.txt"}'}, entries[1],
        ],
      });
      return json(r, path.endsWith('/card-m766') ? card : /\/(events|patch|attempts)$/.test(path) ? [] : path.endsWith('/best-of') ? null : {}); // a card with no best-of batch reads null, as the controller answers
    });
    await t.page.route('**/api/checks/card-m766', r => json(r, []));
    await t.page.route('**/api/checkpoints?card=card-m766', r => json(r, [{...checkpoint, card_id: card.id, attempt_id: 'attempt-m766', message_index: null}]));
    await t.page.route('**/api/checkpoints/cp-m766/diff', r => json(r, {...result, diff: '-edited\n+original\n'}));
    await t.page.route('**/api/checkpoints/cp-m766/restore', r => json(r, result));
    await t.page.route('**/api/sessions/ses-m766/redo', r => json(r, result));
    await t.open({view: 'board'}); await t.openDrawer(card.title);
    const transcript = t.page.locator('[data-card-transcript]');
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
