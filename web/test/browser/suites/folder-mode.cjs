// A project folder without a Git commit: each function that needs Git says so where the operator selects it, and the review
// shows the changes in the folder. Every answer that differs from the scratch controller is a browser fixture.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'folder-mode');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const settingsWithoutGit = t => fake(t.page).route(['GET /api/projects/{project}/settings'], async r => {
  const real = await r.fetch();
  return json(r, {...await real.json(), git_base: false});
});

const patch = 'diff --git a/backup.sh b/backup.sh\n--- a/backup.sh\n+++ b/backup.sh\n@@ -1 +1 @@\n-echo old\n+echo new\n';
const notice = 'Checks ran in the project folder, not in a clean copy. The controller does not show changes outside the project folder, in ignored files, or in files over 2 MiB.';

async function review(t, text, change = {}) {
  const fixture = t.data.cards.find(c => c.status === 'review');
  if (!fixture) throw new Skip('needs a seeded review card');
  const state = {attempt_id: 'attempt-1', patch: text, truncated: false,
    checks: {regression: 'passed', base: 'not_run', shared_tree: 'not_run', workspace: 'folder', candidate_revision: 'folder-1', notice},
    attempts: [{id: 'attempt-1', number: 1}], comments: [], history: [], publish_policy: 'patch_only', publish_requested: null, manual_rework: false};
  Object.assign(state, change);
  await fake(t.page).route(['GET /api/cards/{card}/review/comments'], r => json(r, state), {url: `**/api/cards/${fixture.id}/review/**`});
  await t.open(); await t.openDrawer(fixture.title); await t.inspect('Workflow');
  const region = t.page.getByRole('region', {name: 'Review', exact: true});
  await region.locator('[data-folder-notice], [data-check-notice]').waitFor();
  return region;
}

module.exports = suite('folder-mode', [
  {name: 'folder mode: the review shows the files before and after, says where checks ran and completes without publication', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const region = await review(t, patch);
    assert.match(await region.locator('[data-folder-notice]').innerText(), /not in a clean copy/);
    await region.getByRole('heading', {name: 'Changes in the project folder (before and after)'}).click();
    await region.getByText('echo new').first().waitFor();
    assert.match(await region.locator('[data-local-completion]').innerText(), /leaves the files in the project folder[\s\S]*nothing to publish/);
    await region.locator('[data-folder-notice]').scrollIntoViewIfNeeded();
    await t.shot(`folder-review-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'folder mode: a review without file changes says so', needs: ['cards'], fn: async t => {
    const region = await review(t, '');
    await region.getByRole('heading', {name: 'Changes in the project folder (before and after)'}).click();
    await region.locator('[data-folder-unchanged]').waitFor();
    await region.locator('[data-folder-unchanged]').scrollIntoViewIfNeeded();
    await t.shot('folder-review-unchanged.png');
  }},
  {name: 'folder mode: an incomplete comparison is not shown as no changes', needs: ['cards'], fn: async t => {
    const region = await review(t, '', {checks: {regression: 'not_run', base: 'not_run', workspace: 'folder', changes: 'incomplete', candidate_revision: 'folder-1', notice: 'Older steps of this card expired. Their changes are not shown.'}});
    await region.getByRole('heading', {name: 'Changes in the project folder (before and after)'}).click();
    assert.match(await region.locator('[data-folder-unchanged]').innerText(), /could not be compared completely/);
  }},
  {name: 'a candidate without a check says so and offers no publication', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const region = await review(t, patch, {publish_policy: 'draft_pr', checks: {regression: 'not_run', base: 'not_run', unchecked: true, candidate_revision: 'a'.repeat(40), notice: 'No check is set for this project, and the project root has no Cargo.toml. Nothing was run.'}});
    assert.match(await region.locator('[data-check-notice]').innerText(), /Nothing was run/);
    assert.match(await region.locator('[data-publish-unchecked]').innerText(), /Set a check command/);
    assert.equal(await region.getByRole('button', {name: /^Approve/}).count(), 0);
    await region.locator('[data-publish-unchecked]').scrollIntoViewIfNeeded(); await t.shot(`unchecked-publish-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'folder mode: the card says that a worktree and best-of need a Git commit', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const card = t.data.cards.find(c => ['ready', 'todo'].includes(c.status));
    if (!card) throw new Skip('needs a ready or todo card');
    await settingsWithoutGit(t);
    await t.open(); await t.openDrawer(card.title); await t.inspect('Workspace');
    const note = t.page.locator('[data-worktree-nogit], [data-worktree-nodir]'); await note.first().waitFor();
    if (await t.page.locator('[data-worktree-nodir]').count()) throw new Skip('the project has no directory');
    assert.match(await note.innerText(), /needs a Git repository with a commit[\s\S]*commit the project folder/);
    assert.equal(await t.page.locator('[data-worktree-provision]').count(), 0);
    await note.scrollIntoViewIfNeeded(); await t.shot(`folder-worktree-${t.vpName}.png`); await noOverflow(t);
    await t.inspect('Workflow');
    const bestOf = t.page.locator('[data-best-of-nogit]'); await bestOf.waitFor();
    await bestOf.scrollIntoViewIfNeeded(); await t.shot(`folder-best-of-${t.vpName}.png`);
  }},
  {name: 'a card that runs its check says Checking with the command on the board and in the inspector', viewports: ['desktop', 'mobile'], needs: ['project', 'cards'], fn: async t => {
    const seed = t.data.cards.find(c => c.status !== 'archived');
    if (!seed) throw new Skip('needs a card');
    const card = {...seed, status: 'running', checking: {command: 'sh check.sh'}};
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, t.data.cards.map(c => c.id === card.id ? card : c)));
    await t.open(); await t.openDrawer(card.title);
    const mark = t.page.locator('[data-checking]', {hasText: 'sh check.sh'}); await mark.waitFor();
    await mark.scrollIntoViewIfNeeded(); await t.shot(`checking-${t.vpName}.png`); await noOverflow(t);
  }},
  {name: 'folder mode: the project settings say that publication and the reviewer need a Git commit', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await settingsWithoutGit(t);
    await t.open({view: 'settings'}); await t.page.locator('.cc-nav').getByRole('button', {name: 'Project workflow'}).click();
    for (const selector of ['[data-publish-nogit]', '[data-reviewer-nogit]']) {
      const note = t.page.locator(selector); await note.waitFor(); await note.scrollIntoViewIfNeeded();
      assert.match(await note.innerText(), /needs a Git repository with a commit/);
      await t.shot(`folder-${selector.slice(6, -7)}-${t.vpName}.png`);
    }
    await noOverflow(t);
  }},
]);
