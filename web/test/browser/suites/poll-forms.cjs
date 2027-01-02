// Unsaved input in the card inspector survives the 5 s board and card poll. Every poll answers with new, equal objects, as the controller
// does. All answers are mocked; nothing is written.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, emptyCardRead} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const fake = t => controller(t.page, 'poll-forms');

const at = '2026-12-01T10:00:00Z', ID = 'card-poll';
const spec = {needs: ['project'], allowResourceErrors: true, noWaitRows: true};
const both = ['desktop', 'mobile'];
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});

// One card in the board. `st` counts the reads; `st.card` can change between two polls.
async function board(t, over = {}, {role = 'operator'} = {}) {
  const project = t.data.projectId, st = {board: 0, card: 0, dialogs: []};
  st.row = {id: ID, project_id: project, title: 'Keep the typed text', body: 'Poll fixture', status: 'ready', priority: 1, dependencies: [], created_at: at, ...over};
  const F = fake(t);
  t.page.on('dialog', d => { st.dialogs.push(d.message()); return d.dismiss(); });
  await F.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await F.route(['GET /api/board'], r => { st.board++; return json(r, {cards: [st.row], decisions: []}); }, {url: /\/api\/board\?/});
  await F.route(['GET /api/projects/{project}/cards'], r => json(r, [st.row]), {url: new RegExp(`/api/projects/${project}/cards(\\?.*)?$`)});
  await F.route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children',
    'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => {
    const empty = emptyCardRead(r); if (empty) return empty;
    const p = new URL(r.request().url()).pathname;
    if (p.endsWith('/' + ID)) { st.card++; return json(r, st.row); }
    return json(r, /\/(events|patch|attempts|children)$/.test(p) ? [] : /\/(best-of|transcript)$/.test(p) ? null : {});
  }, {url: new RegExp(`/api/cards/${ID}(/[a-z-]+)?(\\?.*)?$`)});
  await F.route(['GET /api/checks/{card}'], r => json(r, []), {url: `**/api/checks/${ID}`});
  // n whole polls: the board and the card were read again, and their dependent reads had time to answer.
  st.polls = async (n = 1) => {
    const to = {board: st.board + n, card: st.card + n}, end = Date.now() + 9000 * n;
    while (st.board < to.board || st.card < to.card) {
      if (Date.now() > end) throw new Error(`no ${n} poll(s) in time: ${JSON.stringify({now: [st.board, st.card], to})}`);
      await t.page.waitForTimeout(100);
    }
    await t.page.waitForTimeout(500);
  };
  st.open = async () => { await t.open({view: 'board'}); await t.openDrawer(st.row.title); };
  return st;
}
const show = el => el.evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'}));
async function pick(t, combo, text) {
  await show(combo); await t.page.waitForTimeout(150); // a scroll after the list opened closes it by design (README)
  await combo.click(); await combo.fill(text);
  await t.page.getByRole('option').filter({hasText: text}).first().waitFor();
  await combo.press('Enter');
}
// The same view in both modes. A click from the page changes the theme without moving the focus or closing a dialog.
async function lightShot(t, file) {
  if (!process.env.SHOT_DIR) return;
  const mode = name => t.page.evaluate(n => { [...document.querySelectorAll('button')].find(b => b.textContent.trim() === n)?.click(); return document.documentElement.dataset.theme; }, name);
  await t.shot(file.replace('.png', '-dark.png'));
  await mode('Light'); await t.page.waitForTimeout(250); await t.shot(file.replace('.png', '-light.png'));
  await mode('Dark'); await t.page.waitForTimeout(100);
}

// ---------- review ----------
const patchOf = n => `diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,3 +1,3 @@\n fn calc() {\n-    let result = 7;\n+    let result = ${n};\n }\n`;
async function review(t) {
  const st = await board(t, {status: 'review'});
  st.calls = [];
  st.review = {attempt_id: 'att-1', patch: patchOf(70), truncated: false, checks: {regression: 'passed', base: 'passed', candidate_revision: 'a'.repeat(40)},
    attempts: [{id: 'att-1', number: 1}], history: [], publish_policy: 'patch_only', publish_requested: null, manual_rework: false,
    comments: [{id: 'c-1', attempt_id: 'att-1', author: 'operator', created_at: at, path: null, side: null, line: null, body: 'An older comment.', outdated: false, resolved_at: null}]};
  st.next = () => { st.review = {...st.review, attempt_id: 'att-2', patch: patchOf(700), attempts: [{id: 'att-1', number: 1}, {id: 'att-2', number: 2}], checks: {...st.review.checks, candidate_revision: 'b'.repeat(40)}}; };
  await fake(t).route(['GET /api/cards/{card}/review/comments', 'POST /api/cards/{card}/review/comments', 'POST /api/cards/{card}/review/request-changes', 'POST /api/cards/{card}/review/approve'], r => {
    if (r.request().method() === 'GET') return json(r, st.fail ? {error: 'store busy'} : st.review, st.fail ? 503 : 200);
    const action = new URL(r.request().url()).pathname.split('/').pop(), payload = r.request().postDataJSON();
    st.calls.push([action, payload]);
    if (action !== 'comments') return json(r, st.row);
    const row = {id: 'c-' + (st.calls.length + 1), path: null, side: null, line: null, ...payload, author: 'operator', created_at: at, outdated: false, resolved_at: null};
    st.review = {...st.review, comments: [...st.review.comments, row]};
    return json(r, row);
  });
  await st.open(); await t.inspect('Decision');
  const region = t.page.getByRole('region', {name: 'Review', exact: true});
  await region.locator('summary').filter({hasText: 'Candidate diff'}).waitFor();
  const box = name => region.getByRole('textbox', {name, exact: true});
  return {st, region, box, general: box('General comment'), summary: box('Summary'), note: box('Approval note (optional)'), inline: box('Comment on src/lib.rs:2')};
}
async function openInline(region, inline, text) {
  const details = region.locator('details').filter({hasText: 'Candidate diff'}).first();
  if (!(await details.evaluate(d => d.open))) await details.locator('summary').press('Enter');
  await region.getByRole('button', {name: 'Comment on src/lib.rs:2', exact: true}).press('Enter');
  await inline.waitFor(); await inline.fill(text);
}

module.exports = suite('poll-forms', [
  {...spec, name: 'poll-forms review: typed comments, summary, note and a comment edit survive polls, and one sent comment keeps the others', viewports: both, fn: async t => {
    const {st, region, general, summary, note, inline} = await review(t);
    await region.locator('[data-review-comment=c-1]').getByRole('button', {name: 'Edit'}).click();
    const edit = region.getByRole('textbox', {name: 'Edit comment'});
    await edit.fill('An edited comment.');
    await general.fill('General text'); await summary.fill('Summary text'); await note.fill('Note text');
    await openInline(region, inline, 'Inline text');
    await st.polls(2);
    const values = async () => ({edit: await edit.inputValue(), general: await general.inputValue(), summary: await summary.inputValue(), note: await note.inputValue()});
    assert.ok(await inline.isVisible(), 'the inline comment form closed');
    assert.equal(await inline.inputValue(), 'Inline text');
    assert.ok(await inline.evaluate(e => e === document.activeElement), 'the poll moved the focus');
    assert.deepEqual(await values(), {edit: 'An edited comment.', general: 'General text', summary: 'Summary text', note: 'Note text'});
    assert.equal(await region.locator('[data-review-draft]').count(), 0, 'a poll of the same candidate shows a note');
    await show(inline); await lightShot(t, `poll-review-typed-${t.vpName}.png`);
    // One comment is sent: only its own field is cleared.
    await region.getByRole('button', {name: 'Add inline comment'}).click();
    await region.locator('[data-review-thread="src/lib.rs:2"]').getByText('Inline text').waitFor();
    assert.deepEqual(st.calls, [['comments', {attempt_id: 'att-1', path: 'src/lib.rs', side: 'new', line: 2, body: 'Inline text'}]]);
    assert.deepEqual(await values(), {edit: 'An edited comment.', general: 'General text', summary: 'Summary text', note: 'Note text'});
    // The unsaved text is part of the leave question. Cancel keeps it.
    await t.page.locator('#insp-checks').click(); await t.page.waitForTimeout(200);
    assert.equal(st.dialogs.length, 1, 'leaving the tab did not ask'); assert.match(st.dialogs[0], /review form/);
    assert.equal(await summary.inputValue(), 'Summary text');
    await H.noOverflow(t);
  }},
  {...spec, name: 'poll-forms review: a new attempt keeps the typed text, blocks sending, and moves it only on request', viewports: both, fn: async t => {
    const {st, region, general, summary, inline} = await review(t);
    await general.fill('General text'); await summary.fill('Summary text');
    await openInline(region, inline, 'Inline text');
    st.next(); await st.polls(1);
    const banner = region.locator('[data-review-draft]');
    await banner.waitFor({timeout: 3000});
    assert.match(await banner.innerText(), /A new attempt is ready for review\.[\s\S]*written for attempt 1[\s\S]*Comment on src\/lib\.rs:2: Inline text/);
    assert.equal(await general.inputValue(), 'General text'); assert.equal(await summary.inputValue(), 'Summary text');
    for (const name of ['Add general comment', 'Request changes', 'Approve']) assert.ok(await region.getByRole('button', {name, exact: true}).isDisabled(), `${name} is active for a candidate that the text was not written for`);
    assert.equal(await inline.count(), 0, 'the inline text is attached to a line of the new diff');
    assert.ok(await banner.evaluate(e => e === document.activeElement), 'the focus of the closed inline form is lost');
    await st.polls(1); assert.equal(await banner.count(), 1, 'the next poll attached the text silently');
    await show(banner); await lightShot(t, `poll-review-new-attempt-${t.vpName}.png`);
    await H.noOverflow(t);
    assert.deepEqual(st.calls, []);
    await banner.getByRole('button', {name: 'Use my text for attempt 2'}).press('Enter');
    await banner.waitFor({state: 'detached'});
    assert.equal(await general.inputValue(), 'General text\n\nsrc/lib.rs:2: Inline text');
    assert.ok(await general.evaluate(e => e === document.activeElement));
    await region.getByRole('button', {name: 'Add general comment'}).click();
    await region.locator('[data-review-comment]').filter({hasText: 'Inline text'}).waitFor();
    assert.deepEqual(st.calls, [['comments', {attempt_id: 'att-2', body: 'General text\n\nsrc/lib.rs:2: Inline text'}]]);
    assert.equal(await summary.inputValue(), 'Summary text');
  }},
  {...spec, name: 'poll-forms review: a new revision of the attempt asks too; Discard clears; empty forms follow a new candidate without a note', viewports: ['desktop'], fn: async t => {
    const {st, region, summary} = await review(t), banner = region.locator('[data-review-draft]');
    await summary.fill('Summary text');
    st.review = {...st.review, checks: {...st.review.checks, candidate_revision: 'c'.repeat(40)}};
    await st.polls(1); await banner.waitFor({timeout: 3000});
    assert.match(await banner.innerText(), /The candidate changed\.[\s\S]*revision aaaaaaaa/);
    await banner.getByRole('button', {name: 'Discard my text'}).click();
    await banner.waitFor({state: 'detached'}); assert.equal(await summary.inputValue(), '');
    st.next(); await st.polls(1);
    await region.getByText('Attempt 2 (current)').waitFor(); assert.equal(await banner.count(), 0);
    await summary.fill('For attempt 2'); assert.equal(await banner.count(), 0);
    await region.getByRole('button', {name: 'Request changes', exact: true}).click();
    await t.page.waitForFunction(() => ![...document.querySelectorAll('textarea')].some(e => e.value === 'For attempt 2'));
    assert.deepEqual(st.calls, [['request-changes', {attempt_id: 'att-2', summary: 'For attempt 2'}]]);
  }},
  {...spec, name: 'poll-forms review: a failed read and a card that leaves review keep the text', viewports: ['desktop'], fn: async t => {
    const {st, region, summary} = await review(t);
    await summary.fill('Summary text');
    st.fail = true; await st.polls(1);
    await region.getByText(/Review unavailable\. store busy/).waitFor();
    assert.equal(await summary.inputValue(), 'Summary text');
    st.fail = false; st.row = {...st.row, status: 'todo'}; await st.polls(1);
    const banner = region.locator('[data-review-draft]'); await banner.waitFor({timeout: 6000});
    assert.match(await banner.innerText(), /was not sent[\s\S]*Summary: Summary text/);
    st.row = {...st.row, status: 'review'}; await st.polls(1);
    await summary.waitFor(); assert.equal(await summary.inputValue(), 'Summary text');
    assert.deepEqual(st.calls, []);
  }},
  // ---------- restore dialog ----------
  {...spec, name: 'poll-forms transcript: the restore dialog stays open over polls, also while the restore runs, and shows the result', viewports: both, fn: async t => {
    const st = await board(t, {status: 'review'}), session = 'ses-poll', F = fake(t);
    const entries = [{index: 1, role: 'user', text: 'Edit the notes', at}, {index: 3, role: 'tool', at, text: '{"name":"attributed_edit","arguments":{"path":"notes.txt"},"output":"recorded notes.txt"}'}, {index: 2, role: 'assistant', text: 'Notes updated.', at}];
    const result = {restored: ['notes.txt'], kept: [], conflicts: []};
    let lists = 0, diffs = 0, release; const sent = [], held = new Promise(res => { release = res; });
    await F.route({op: 'GET /api/cards/{card}/transcript', params: {card: ID}}, r => json(r, {session: {id: session, agent: 'orchestrator', project: st.row.project_id, profile_id: 'general', goal: 'Attempt', status: 'completed', created_at: at, updated_at: at}, runs: [session], entries}));
    await F.route(['GET /api/checkpoints'], r => { lists++; return json(r, [{id: 'cp-poll', session_id: session, message_index: null, step: 0, changed: ['notes.txt'], card_id: ID, attempt_id: 'att-1'}]); }, {url: /\/api\/checkpoints\?card=/});
    await F.route(['GET /api/checkpoints/{id}/diff'], r => { diffs++; return json(r, {...result, diff: '-edited\n+original\n'}); });
    await F.route(['POST /api/checkpoints/{id}/restore'], async r => { sent.push(r.request().postDataJSON()); await held; return json(r, result); });
    await st.open(); await t.inspect('Attempts');
    const transcript = t.page.locator('[data-card-transcript]'), open = transcript.getByRole('button', {name: 'Restore to before this'});
    await open.waitFor(); await open.click();
    const dialog = t.page.getByRole('dialog', {name: 'Restore to before this'}), confirm = dialog.getByRole('button', {name: 'Confirm restore'});
    await confirm.waitFor();
    await st.polls(1);
    assert.ok(await confirm.isVisible(), 'the poll closed the dialog');
    await lightShot(t, `poll-restore-${t.vpName}.png`);
    await confirm.click(); await st.polls(1);
    assert.equal(await dialog.count(), 1, 'the dialog closed while the restore ran');
    release(); await dialog.getByText('Restore complete.').waitFor();
    await st.polls(1);
    assert.ok(await dialog.getByText('Restore complete.').isVisible(), 'the result is gone');
    assert.deepEqual(sent, [{force: false}]);
    assert.equal(diffs, 1); assert.equal(lists, 1, 'each poll reads the checkpoints again');
    await t.page.keyboard.press('Escape'); await dialog.waitFor({state: 'detached'});
    assert.ok(await open.isVisible());
  }},
  // ---------- run settings, schedule, owner profile ----------
  {...spec, name: 'poll-forms worktree: unsaved run settings survive polls and are saved together', viewports: both, fn: async t => {
    const st = await board(t), F = fake(t), puts = []; let reads = 0;
    const branch = (name, current = false) => ({name, current, head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree: null});
    await F.route('GET /api/projects', async r => json(r, (await (await r.fetch()).json()).map(p => ({...p, directory: p.directory || '/srv/mock-checkout'}))));
    await F.route('GET /api/git/branches', r => json(r, [branch('main', true), branch('dev')]));
    await F.route(['GET /api/cards/{card}/execution', 'PUT /api/cards/{card}/execution'], r => {
      if (r.request().method() === 'GET') { reads++; return json(r, {card_id: ID, worktree: false, base_branch: null, plan_mode: null, revision: 1}); }
      puts.push(r.request().postDataJSON()); return json(r, {...puts.at(-1), card_id: ID, revision: 2});
    });
    await st.open(); await t.inspect('Workspace');
    const w = t.page.locator('[data-card-worktree]'), use = w.locator('[data-override-worktree]'), base = t.combo('Base branch'), mode = w.getByRole('combobox', {name: 'Plan mode', exact: true}), save = w.locator('[data-override-save]');
    await use.waitFor(); const first = reads; // the closed budget form of the Overview reads them too
    await use.check(); await pick(t, base, 'dev'); await mode.selectOption('on');
    await st.polls(2);
    assert.deepEqual([await use.isChecked(), await base.inputValue(), await mode.inputValue()], [true, 'dev', 'on']);
    assert.ok(await save.isEnabled()); assert.equal(reads, first, 'each poll reads the settings again');
    await show(base); await lightShot(t, `poll-run-settings-${t.vpName}.png`);
    await save.click(); await w.getByText('Saved.', {exact: true}).waitFor();
    assert.deepEqual([puts[0].worktree, puts[0].base_branch, puts[0].plan_mode], [true, 'dev', true]);
  }},
  {...spec, name: 'poll-forms worktree: failed reads offer Retry', viewports: ['desktop'], fn: async t => {
    const st = await board(t), F = fake(t); let fail = true;
    await F.route('GET /api/projects', async r => json(r, (await (await r.fetch()).json()).map(p => ({...p, directory: p.directory || '/srv/mock-checkout'}))));
    await F.route('GET /api/git/branches', r => fail ? json(r, {error: 'git is locked'}, 500) : json(r, []));
    await F.route('GET /api/cards/{card}/execution', r => fail ? json(r, {error: 'store busy'}, 503) : json(r, {card_id: ID, worktree: false, revision: 1}));
    await st.open(); await t.inspect('Workspace');
    const w = t.page.locator('[data-card-worktree]'), settings = w.locator('[data-override-error]');
    await settings.waitFor(); await w.getByText(/git is locked/).first().waitFor(); await t.shot('poll-worktree-errors-desktop.png');
    fail = false;
    await settings.getByRole('button', {name: 'Retry'}).click(); await w.locator('[data-override-worktree]').waitFor();
    await w.getByRole('alert').filter({hasText: 'branch list'}).getByRole('button', {name: 'Retry'}).click();
    await w.locator('[data-no-worktree]').waitFor();
  }},
  {...spec, name: 'card worktree: Remove says that the branch stays, and Provision uses the existing branch', viewports: both, fn: async t => {
    const st = await board(t), F = fake(t), name = `entropy/${ID}`; let tree = '/srv/wt-card';
    const branch = (n, worktree = null) => ({name: n, current: n === 'main', head: 'a', upstream: null, ahead: 0, behind: 0, last_commit_subject: 's', last_commit_at: at, last_commit_author: 'a', worktree});
    await F.route('GET /api/projects', async r => json(r, (await (await r.fetch()).json()).map(p => ({...p, directory: p.directory || '/srv/mock-checkout'}))));
    await F.route('GET /api/git/branches', r => json(r, [branch('main'), branch(name, tree)]));
    await F.route('GET /api/cards/{card}/execution', r => json(r, {card_id: ID, worktree: false, revision: 1}));
    await F.route(['GET /api/cards/{card}/worktree', 'DELETE /api/cards/{card}/worktree'], r => {
      if (r.request().method() === 'DELETE') { tree = null; return json(r, {removed: true}); }
      tree = '/srv/wt-card'; return json(r, {card_id: ID, path: tree, branch: name, base_branch: 'main', existing: false});
    });
    await st.open(); await t.inspect('Workspace');
    const w = t.page.locator('[data-card-worktree]'), note = w.locator('[data-worktree-remove-note]');
    await w.getByRole('button', {name: 'Remove worktree'}).click();
    assert.equal(await note.innerText(), `This deletes the directory. Branch ${name} and its commits stay. You can provision the worktree again from the same branch.`);
    await show(note);
    await lightShot(t, `worktree-remove-armed-${t.vpName}.png`);
    await w.getByRole('button', {name: 'Confirm remove'}).click();
    const none = w.locator('[data-no-worktree]'); await none.waitFor();
    assert.match(await none.innerText(), new RegExp(`^Worktree removed\\. Branch ${name} stays\\. Provisioning checks out the existing branch`));
    const again = w.getByRole('button', {name: 'Provision from the existing branch'}); await again.waitFor();
    await st.polls(1); assert.match(await none.innerText(), /^Worktree removed\./, 'the poll removed the result');
    await lightShot(t, `worktree-removed-${t.vpName}.png`); await H.noOverflow(t);
    await again.click(); await w.locator('[data-worktree-path]').waitFor();
  }},
  {...spec, name: 'poll-forms schedule: the open form keeps its values over polls and the list stays', viewports: both, fn: async t => {
    const st = await board(t); let reads = 0;
    await fake(t).route(['GET /api/schedules'], r => { reads++; return json(r, [{id: 'sch-1', card_id: ID, project_id: st.row.project_id, target: {type: 'card', id: ID}, kind: {type: 'daily', time: '05:45'}, enabled: true, next_at: '2026-12-30T05:45:00Z', last_at: null}]); });
    await st.open(); await t.advancedOptions();
    const box = t.page.locator('[data-card-schedule]'), form = t.page.getByRole('form', {name: 'Schedule this card'});
    await box.locator('[data-cs-schedule]').waitFor();
    await box.getByRole('button', {name: 'Schedule this card'}).click();
    await form.getByRole('button', {name: 'Every interval'}).click();
    await form.getByLabel('Every').fill('3'); await form.getByLabel('Unit').selectOption('hours');
    await box.evaluate(e => { window.__gone = 0; new MutationObserver(() => { if (!e.querySelector('[data-cs-schedule]')) window.__gone++; }).observe(e, {childList: true, subtree: true}); });
    await st.polls(2);
    assert.equal(await form.count(), 1, 'the poll closed the form');
    assert.equal(await form.getByLabel('Every').inputValue(), '3'); assert.equal(await form.getByLabel('Unit').inputValue(), 'hours');
    assert.equal(await t.page.evaluate(() => window.__gone), 0, 'the list disappeared during a poll'); assert.equal(reads, 1);
    await show(form); await lightShot(t, `poll-schedule-${t.vpName}.png`);
    // A run that the schedule started changes the card. The list is read again and the form stays.
    st.row = {...st.row, status: 'todo'}; await st.polls(1);
    assert.equal(reads, 2); assert.equal(await form.getByLabel('Every').inputValue(), '3');
  }},
  {...spec, name: 'poll-forms owner profile: a choice survives polls; another saved owner is shown and never replaces it', viewports: both, fn: async t => {
    const st = await board(t, {status: 'draft', owner_profile: 'general'});
    const row = (id, name) => ({id, name, archived: false, description: '', avatar: '', agent: null, permissions: {default: 'deny', rules: [], order: 'last_match'}, skill_ids: [], secret_refs: []});
    await fake(t).route(['GET /api/projects/{project}/profiles'], r => json(r, {profiles: [row('general', 'general'), row('prof-build', 'Build'), row('prof-docs', 'Docs')], schedules: []}));
    await st.open(); await t.advancedOptions();
    const owner = t.combo('Owner profile'), save = t.page.getByRole('button', {name: 'Save owner profile'});
    await pick(t, owner, 'Build'); await st.polls(2);
    assert.equal(await owner.inputValue(), 'Build'); assert.ok(await save.isEnabled());
    st.row = {...st.row, owner_profile: 'prof-docs'}; await st.polls(1);
    assert.equal(await owner.inputValue(), 'Build');
    const box = t.page.locator('[data-card-profile]');
    assert.match(await box.locator('[data-draft-conflict]').innerText(), /different value was saved while you edited: Docs/);
    await show(owner); await lightShot(t, `poll-owner-${t.vpName}.png`);
    await box.getByRole('button', {name: 'Discard changes'}).click();
    await t.page.keyboard.press('Tab'); // Discard moves the focus to the field, which opens its empty search
    assert.equal(await owner.inputValue(), 'Docs'); assert.ok(await save.isDisabled());
    // An untouched field follows the saved owner.
    st.row = {...st.row, owner_profile: 'general'}; await st.polls(1); assert.equal(await owner.inputValue(), 'general');
  }},
  // ---------- links ----------
  {...spec, name: 'poll-forms links: the chosen item of a connected forge and the last result survive two polls', viewports: both, fn: async t => {
    const st = await board(t), F = fake(t); let sources = 0, lists = 0; const links = [];
    const connected = {forge: 'forgejo', instance: 'https://code.example.test', repository: 'team/app', repository_key: 'connected:forgejo:https://code.example.test/team/app'};
    const item = (iid, title) => ({iid, title, state: 'opened', author: 'rae', labels: [], web_url: `https://code.example.test/team/app/issues/${iid}`});
    await F.route('GET /api/projects/{project}/forge/source', r => { sources++; return json(r, {github: null, connected}); });
    await F.route('GET /api/projects/{project}/forge/connected/issues', r => { lists++; return json(r, {repository_key: connected.repository_key, items: [item(2, 'Fix access'), item(3, 'Second issue')], next: null}); });
    await F.route('GET /api/projects/{project}/forge/links', r => json(r, links));
    await F.route('POST /api/cards/{card}/forge/link', r => {
      const b = r.request().postDataJSON(), i = item(b.iid, 'Fix access');
      links.push({id: 'flnk-poll', card_id: ID, project_id: st.row.project_id, forge: b.forge, gitlab_project: b.repository_key, kind: b.kind, iid: b.iid, title: i.title, web_url: i.web_url, state: i.state, created_at: at, updated_at: at});
      return json(r, links[0], 201);
    });
    await st.open(); await t.inspect('Links');
    const issue = t.combo('Issue'), link = t.page.getByRole('button', {name: 'Link to this card'});
    await pick(t, issue, 'Fix access'); await st.polls(2);
    assert.equal(await issue.inputValue(), '#2 Fix access'); assert.ok(await link.isEnabled());
    assert.deepEqual([sources, lists], [1, 1], 'each poll reads the forge again');
    await show(link); await lightShot(t, `poll-links-${t.vpName}.png`);
    await link.click(); const done = t.page.getByText('Linked issue #2 to this card.', {exact: true}); await done.waitFor();
    await st.polls(1); assert.ok(await done.isVisible(), 'the poll removed the result');
    await t.page.getByRole('button', {name: 'Refresh items'}).click(); await t.page.waitForTimeout(300); assert.equal(lists, 2);
  }},
  {...spec, name: 'poll-forms links: a poll during the read of a GitHub list does not leave it on Loading', viewports: ['desktop'], fn: async t => {
    const st = await board(t), F = fake(t); let sources = 0, release; const held = new Promise(res => { release = res; });
    await F.route('GET /api/projects/{project}/forge/source', r => { sources++; return json(r, {github: 'team/app', connected: null}); });
    await F.route('GET /api/projects/{project}/forge/links', r => json(r, []));
    await F.route('GET /api/projects/{project}/forge/github/issues', async r => { await held; return json(r, {items: [{iid: 4, title: 'Slow issue', state: 'open', author: 'rae', labels: [], web_url: 'https://github.com/team/app/issues/4'}], next: null}); });
    await st.open(); await t.inspect('Links'); await t.page.getByRole('heading', {name: 'Link a GitHub item'}).waitFor();
    await st.polls(1); release(); await t.page.waitForTimeout(400);
    const issue = t.combo('issue'); assert.ok(await issue.isEnabled(), 'the list stays on Loading');
    await pick(t, issue, 'Slow issue'); await st.polls(1);
    assert.equal(await issue.inputValue(), '#4 Slow issue'); assert.equal(sources, 1);
  }},
  // ---------- conversation ----------
  {...spec, name: 'poll-forms conversation: a typed message in the card tab survives polls', viewports: ['desktop'], fn: async t => {
    const st = await board(t), F = fake(t);
    await F.route('GET /api/messages/threads', r => json(r, []));
    await F.route('GET /api/messages', r => json(r, []));
    await st.open(); await t.inspect('Conversations');
    const box = t.page.locator('[data-conversations="cvc"]');
    await box.locator('[data-new-message]').click();
    const body = box.locator('[data-compose-body]'); await body.fill('A message to the worker');
    await st.polls(1);
    assert.equal(await body.count(), 1, 'the poll closed the message form'); assert.equal(await body.inputValue(), 'A message to the worker');
  }},
  // ---------- composer ----------
  {...spec, name: 'poll-forms composer: Queue, the other ways to send and Stop stay in view on a short phone during a run', viewports: ['mobile'], fn: async t => {
    await t.page.setViewportSize({width: 360, height: 570});
    const s = H.SESS('ses-run', 'Divider review'), rows = Array.from({length: 24}, (_, i) => ({at: s.created_at, role: 'user', text: `Review note ${i}`}));
    const F = fake(t); let queued = [];
    H.fakeChat(t, {sessions: [s], transcript: {[s.id]: rows}});
    await F.route('GET /api/sessions/{session}/injections', r => json(r, queued));
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Divider review/);
    await t.page.locator('[data-stop]').waitFor({timeout: 5000});
    await H.composer(t).fill('Keep this draft\nand its second line.');
    await H.draftSaved(t); await t.page.waitForTimeout(200);
    const inView = async when => {
      const bad = await t.page.evaluate(() => {
        const foot = document.querySelector('.foot').getBoundingClientRect().top, out = [];
        for (const name of ['queue', 'queue-more', 'stop']) {
          const b = document.querySelector(`[data-${name}]`), r = b.getBoundingClientRect(), top = document.elementFromPoint(r.left + r.width / 2, r.bottom - 2);
          if (r.top < 0 || r.bottom > foot + 0.5 || r.left < 0 || r.right > innerWidth || !b.contains(top)) out.push(`${name} ${Math.round(r.top)}..${Math.round(r.bottom)}, footer ${Math.round(foot)}`);
        }
        return out;
      });
      assert.deepEqual(bad, [], `${when}: a run button is not in view`);
    };
    await t.page.evaluate(() => scrollTo(0, 0));
    await lightShot(t, 'poll-composer-360x570.png');
    await inView('at the end of the transcript');
    assert.ok((await H.conv(t).boundingBox()).height >= 80, 'the transcript has no readable height');
    await H.conv(t).evaluate(e => { e.scrollTop = 0; }); await t.page.locator('[data-jump-latest]').waitFor(); await inView('with Jump to latest');
    const covered = await t.page.evaluate(() => document.querySelector('.chat').getBoundingClientRect().bottom - document.querySelector('form.composer').getBoundingClientRect().top);
    assert.ok(covered <= 0.5, `the composer covers ${covered}px of the transcript`);
    await t.shot('poll-composer-360x570-reading.png');
    queued = [{id: 'inj-1', session_id: s.id, kind: 'queue', text: 'Check the logs after it finishes', state: 'pending', created_at: at, delivered_at: null}];
    await t.page.locator('[data-queued-id]').waitFor({timeout: 5000}); await t.page.waitForTimeout(200);
    await inView('with a queued message'); await t.shot('poll-composer-360x570-queued.png');
    await H.noOverflow(t);
    // Tab order: the text, Queue, the other ways to send, Stop.
    await H.composer(t).focus(); await t.page.keyboard.press('Tab');
    assert.ok(await t.page.locator('[data-queue]').evaluate(e => e === document.activeElement)); await t.page.keyboard.press('Tab');
    assert.ok(await t.page.locator('[data-queue-more]').evaluate(e => e === document.activeElement)); await t.page.keyboard.press('Tab');
    assert.ok(await t.page.locator('[data-stop]').evaluate(e => e === document.activeElement));
    for (const [width, height] of [[360, 800], [1440, 900]]) { await t.page.setViewportSize({width, height}); await t.page.waitForTimeout(200); await inView(`${width}x${height}`); await t.shot(`poll-composer-${width}x${height}.png`); }
  }}
]);
