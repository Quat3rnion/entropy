// Stateful review and settings mocks: all writes stay inside the browser route fixtures.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm779');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const current = 'attempt-current', prior = 'attempt-prior';
const at = '2026-01-01T00:00:00Z';
const patch = `diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,3 @@
 fn calc() {
-    let result = 7;
+    let result = ${'70'.padEnd(180, '0')};
 }
`;
const reviewOf = policy => ({
  attempt_id: current, patch, truncated: false, checks: {regression: 'passed', base: 'passed'},
  attempts: [{id: prior, number: 1}, {id: current, number: 2}],
  comments: [{id: 'old', attempt_id: prior, author: 'Rae', created_at: at, path: 'src/lib.rs', side: 'new', line: 2,
    body: 'This belongs to the first attempt.', outdated: true, resolved_at: null}],
  history: [{kind: 'review.changes_requested', at, attempt_id: prior, reviewer: 'Rae', summary: 'Use a different result.'}],
  publish_policy: policy, publish_requested: null, manual_rework: false,
});

async function mock(t, {role = 'operator', policy = 'patch_only', refuse = false} = {}) {
  const fixture = t.data.cards.find(c => c.status === 'review');
  if (!fixture) throw new Skip('needs a seeded review card');
  const card = {...fixture}, state = reviewOf(policy), calls = [], settingsWrites = [];
  const cardPath = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'rae', name: 'Rae', role}}));
  await fake(t.page).route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
    if (r.request().method() === 'PATCH') {
      settingsWrites.push(r.request().postDataJSON());
      if (refuse) return json(r, {error: 'Policy locked'}, 403);
      state.publish_policy = settingsWrites.at(-1).publish_policy;
    }
    return json(r, {project_id: card.project_id, publish_policy: state.publish_policy, enforced_by: 'controller', auto_triage: false, auto_review_profile: null});
  }, {url: '**/api/projects/*/settings'});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${cardPath}`});
  await fake(t.page).route(['POST /api/cards/{card}/review/approve', 'GET /api/cards/{card}/review/comments', 'POST /api/cards/{card}/review/comments', 'PATCH /api/cards/{card}/review/comments/{id}', 'POST /api/cards/{card}/review/request-changes'], r => {
    const method = r.request().method(), action = new URL(r.request().url()).pathname.slice(`${cardPath}/review/`.length);
    if (method === 'GET') return json(r, state);
    const payload = r.request().postDataJSON();
    calls.push({method, action, payload});
    if (method === 'POST' && action === 'comments') {
      const added = {id: `new-${calls.length}`, line: null, ...payload, author: 'Rae', created_at: at, resolved_at: null};
      state.comments.push(added);
      return json(r, added);
    }
    if (method === 'PATCH') {
      const row = state.comments.find(row => `comments/${row.id}` === action);
      row.resolved_at = payload.resolved ? at : null;
      return json(r, row);
    }
    if (action === 'request-changes') {
      state.history.push({kind: 'review.changes_requested', attempt_id: current, at, reviewer: 'Rae', summary: payload.summary});
      state.manual_rework = true; card.status = 'todo';
      return json(r, card);
    }
    assert.equal(action, 'approve');
    state.publish_requested = {attempt_id: current, policy: state.publish_policy, secondary_publication: payload.secondary_publication};
    for (const comment of state.comments) comment.resolved_at = at;
    return json(r, card);
  }, {url: `**${cardPath}/review/**`});
  return {card, state, calls, settingsWrites};
}

async function inspect(t, card) {
  await t.open(); await t.openDrawer(card.title);
  await t.inspect('Decision');
  const review = t.page.getByRole('region', {name: 'Review', exact: true});
  await review.locator('summary').filter({hasText: 'Candidate diff'}).waitFor();
  return review;
}

async function settings(t) {
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  return t.page.getByRole('region', {name: 'Publication policy', exact: true});
}

module.exports = suite('m779', [
  {name: 'm779 changed evidence clears a secondary branch choice and preserves primary approval', needs: ['cards'], fn: async t => {
    const {card, state, calls} = await mock(t, {policy: 'approval'});
    state.checks.candidate_revision = 'a'.repeat(40);
    await fake(t.page).json('GET /api/projects/{project}/forge/upstreams', [
      {platform: 'gitlab', host: 'git.example.com', repository: 'team/app', roles: ['publish_target'], id: 'secondary-1',
        repository_key: 'upstream:gitlab:git.example.com/team/app', credential_stored: true}]);
    const r = await inspect(t, card), picker = r.getByRole('combobox', {name: 'Secondary destination'});
    await picker.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await picker.click();
    await t.page.getByRole('option', {name: /git.example.com\/team\/app/}).waitFor();
    await picker.press('Enter');
    await r.getByText(/Push branch only on/).waitFor();
    state.checks.candidate_revision = 'b'.repeat(40);
    await r.getByRole('textbox', {name: 'General comment', exact: true}).fill('Check the new commit.');
    await r.getByRole('button', {name: 'Add general comment'}).click();
    await r.getByRole('combobox', {name: 'Publication action'}).waitFor({state: 'detached'});
    assert.equal(await picker.inputValue(), '');
    await r.getByRole('button', {name: 'Approve', exact: true}).click();
    await r.getByRole('button', {name: 'Confirm publication request'}).click();
    await r.getByText('Approved: waiting for publish (Human approval).').waitFor();
    assert.deepEqual(calls.at(-1).payload, {attempt_id: current, publish_policy: 'approval', note: ''});
  }},
  {name: 'm779 secondary approval confirms one verified target instead of auto-merge', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {card, state, calls} = await mock(t, {policy: 'auto_merge'});
    const candidate_revision = 'abcde12345'.repeat(4);
    state.checks.candidate_revision = candidate_revision;
    const target = {platform: 'github', host: 'github.com', repository: 'team/app', roles: ['publish_target'],
      id: 'secondary-1', repository_key: 'upstream:github:github.com/team/app', credential_stored: true};
    await fake(t.page).json('GET /api/projects/{project}/forge/upstreams', [target,
      {...target, id: 'secondary-2', roles: ['mirror'], repository: 'team/other', repository_key: 'upstream:github:github.com/team/other'}]);
    const r = await inspect(t, card), picker = r.getByRole('combobox', {name: 'Secondary destination'});
    await picker.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await picker.click();
    await picker.fill('team/');
    const list = t.page.getByRole('listbox', {name: 'Secondary destination'});
    await list.getByText(target.host + '/' + target.repository).waitFor();
    assert.equal(await list.getByRole('option').count(), 1);
    await picker.press('Enter');
    const action = r.getByRole('combobox', {name: 'Publication action'});
    await action.selectOption('draft_pr');
    const approve = r.getByRole('button', {name: 'Approve', exact: true});
    await approve.scrollIntoViewIfNeeded();
    await approve.press('Enter');
    assert.equal(calls.length, 0);
    const confirmation = r.getByRole('button', {name: 'Confirm draft PR'});
    await confirmation.waitFor();
    assert.match(await r.innerText(), new RegExp(`github.com/team/app.*${candidate_revision}`, 's'));
    await noOverflow(t);
    await confirmation.evaluate(el => Promise.all(el.getAnimations().map(a => a.finished)));
    await t.shot(`m779-secondary-${t.vpName}.png`);
    await confirmation.press('Enter');
    await r.getByText(/waiting for publish.*github.com\/team\/app/i).waitFor();
    assert.deepEqual(calls[0].payload, {attempt_id: current, publish_policy: 'auto_merge', note: '',
      secondary_publication: {upstream_id: target.id, repository_key: target.repository_key, candidate_revision, action: 'draft_pr'}});
  }},
  {name: 'm779 keyboard inline and general comments, unresolved list, outdated history and request changes', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t), r = await inspect(t, card);
    const line = r.getByRole('button', {name: 'Comment on src/lib.rs:2', exact: true});
    const toggle = r.getByText('Candidate diff', {exact: true});
    const hint = r.getByText('Select a line number to add a comment.');
    await toggle.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`m779-collapsed-${t.vpName}.png`);
    assert.equal(await line.isVisible(), false);
    assert.equal(await hint.isVisible(), false);
    await r.getByText(/Candidate checks: regression passed, base passed/).waitFor();
    await r.getByRole('textbox', {name: 'General comment', exact: true}).waitFor();
    await r.getByRole('button', {name: 'Request changes', exact: true}).waitFor();
    await r.getByRole('button', {name: 'Approve', exact: true}).waitFor();
    const disclosure = r.locator('summary').filter({hasText: 'Candidate diff'});
    await disclosure.press('Enter');
    await hint.waitFor();
    await noOverflow(t);
    await t.shot(`m779-expanded-${t.vpName}.png`);
    await line.focus(); await line.press('Enter');
    const draft = r.getByRole('textbox', {name: 'Comment on src/lib.rs:2'});
    await draft.waitFor();
    assert.equal(await draft.evaluate(el => el === document.activeElement), true);
    await draft.fill('Keep the result small.');
    await disclosure.press('Space');
    await draft.waitFor({state: 'hidden'});
    await disclosure.press('Enter');
    assert.equal(await draft.inputValue(), 'Keep the result small.');
    assert.equal(calls.length, 0);
    await r.getByRole('button', {name: 'Add inline comment'}).click();
    const thread = r.locator('[data-review-thread="src/lib.rs:2"]');
    await thread.getByText('Keep the result small.').waitFor();
    assert.deepEqual(calls[0].payload, {attempt_id: current, path: 'src/lib.rs', side: 'new', line: 2, body: 'Keep the result small.'});
    await thread.getByRole('button', {name: 'Resolve', exact: true}).click();
    await thread.getByRole('button', {name: 'Unresolve', exact: true}).click();
    await thread.getByRole('button', {name: 'Resolve', exact: true}).waitFor();
    await r.getByRole('textbox', {name: 'General comment', exact: true}).fill('Add a test.');
    await r.getByRole('button', {name: 'Add general comment'}).click();
    const backlog = r.getByRole('list', {name: 'Unresolved comments'});
    await backlog.getByText(/Add a test/).waitFor();
    await r.getByText('Attempt 1', {exact: true}).click();
    await r.locator('[data-review-comment=old]').getByText('Outdated', {exact: true}).waitFor();
    await noOverflow(t);
    await t.shot(`m779-review-${t.vpName}.png`);
    await r.getByRole('textbox', {name: 'Summary', exact: true}).fill('Review again.');
    await r.getByRole('button', {name: 'Request changes', exact: true}).click();
    await r.getByText(/This card stays in Todo/).waitFor();
    assert.deepEqual(calls.at(-1).payload, {attempt_id: current, summary: 'Review again.'});
  }},
  {name: 'm779 publish approval requires confirmation and displays the recorded pending policy', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t, {policy: 'draft_pr'}), r = await inspect(t, card);
    await r.getByRole('button', {name: 'Approve', exact: true}).click();
    assert.equal(calls.length, 0);
    await r.getByRole('button', {name: 'Confirm publication request'}).click();
    await r.getByText('Approved: waiting for publish (Draft PR or MR).').waitFor();
    assert.deepEqual(calls[0].payload, {attempt_id: current, publish_policy: 'draft_pr', note: ''});
  }},
  {name: 'm779 viewer can read review but cannot add or decide', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t, {role: 'viewer'}), r = await inspect(t, card);
    await r.getByText('The operator role is required to review this card.').waitFor();
    assert.equal(await r.getByRole('button').count(), 0);
    await r.getByText('Attempt 1', {exact: true}).click();
    await r.getByText('This belongs to the first attempt.').waitFor();
    assert.equal(calls.length, 0);
  }},
  {name: 'm779 admin can save a project publication mode and reads the new value', needs: ['cards'], fn: async t => {
    const {settingsWrites} = await mock(t, {role: 'admin'}), r = await settings(t);
    await r.getByText('patch_only', {exact: true}).waitFor();
    await r.getByRole('combobox', {name: 'Publication mode'}).selectOption('approval');
    assert.match(await r.innerText(), /Unsaved changes/);
    await r.getByRole('button', {name: 'Reset'}).click();
    assert.equal(await r.getByRole('combobox', {name: 'Publication mode'}).inputValue(), 'patch_only');
    await r.getByRole('combobox', {name: 'Publication mode'}).selectOption('approval');
    await r.getByRole('button', {name: 'Save publication policy'}).click();
    await r.getByText('approval', {exact: true}).waitFor();
    await r.getByText('Saved', {exact: true}).waitFor();
    assert.deepEqual(settingsWrites, [{publish_policy: 'approval'}]);
  }},
  {name: 'm779 refused publication mode preserves the choice and shows an inline error', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    await mock(t, {role: 'admin', refuse: true});
    const r = await settings(t), mode = r.getByRole('combobox', {name: 'Publication mode'});
    await mode.selectOption('approval');
    await r.getByRole('button', {name: 'Save publication policy'}).click();
    await r.getByRole('alert').waitFor({timeout: 2500});
    assert.match(await r.getByRole('alert').innerText(), /Policy not saved.*Policy locked/);
    assert.equal(await mode.inputValue(), 'approval');
    await r.getByRole('button', {name: 'Reset'}).click();
    assert.equal(await r.getByRole('alert').count(), 0);
  }},
  {name: 'm779 operator can read publication mode but cannot change it', needs: ['cards'], fn: async t => {
    const {settingsWrites} = await mock(t), r = await settings(t);
    await r.getByText('patch_only', {exact: true}).waitFor();
    await r.getByText('Only admins can change this policy.').waitFor();
    assert.equal(await r.getByRole('combobox').count(), 0);
    assert.equal(settingsWrites.length, 0);
  }},
]);
