// 2.08-2.09: the card's current decision comes first, missing input and failures say what to do next, read errors can be retried,
// and a publication action gives one scoped receipt. Every write is a browser fixture, so the read-only pass sends nothing to the controller.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'card-decisions');
const {json, emptyCardRead} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const at = '2026-12-01T10:00:00Z';
const VP = ['desktop', 'mobile'];
const drawer = t => t.page.getByRole('complementary', {name: 'Card inspector'});
const focused = (t, selector) => t.page.evaluate(s => !!document.activeElement?.closest(s), selector);
const top = locator => locator.evaluate(el => el.getBoundingClientRect().top);

async function planCard(t) {
  const card = {...t.data.cards[0], status: 'plan_ready', title: 'Plan decision fixture', allowed_actions: ['cancel']};
  card.plan = {state: 'ready', revision: 1, draft: {steps: ['Change the sum'], files: ['app.rs'], checks: ['Run the unit tests']}};
  const calls = [], path = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
  await fake(t.page).route(['GET /api/cards/{card}/run-stream'], r => r.fulfill({status: 204}), {url: `**${path}/run-stream`});
  await fake(t.page).route(['POST /api/cards/{card}/plan/approve', 'POST /api/cards/{card}/plan/reject'], r => {
    calls.push([r.request().url().split('/').at(-1), r.request().postDataJSON()]);
    card.status = 'todo'; card.plan = {...card.plan, state: 'approved', revision: 2, approval_comment: ''};
    return json(r, {status: card.status, card_state: card.status, error: null});
  }, {url: `**${path}/plan/*`});
  return {card, calls};
}

async function triageCard(t, kind, detail, allowed = ['specify', 'block', 'cancel']) {
  const card = {...t.data.cards[0], status: allowed.includes('specify') ? 'triage' : 'todo', title: 'Triage fixture', allowed_actions: allowed};
  const path = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
  await fake(t.page).route(['GET /api/cards/{card}/events'], r => json(r, [
    {kind: 'auto_triage.claimed', detail: 'Automatic triage started.', seq: 1, card_id: card.id, at},
    {kind: `auto_triage.${kind}`, detail, seq: 2, card_id: card.id, at},
  ]), {url: `**${path}/events`});
  await t.open(); await t.openDrawer(card.title);
  return {card, region: t.page.getByRole('region', {name: 'Automatic triage', exact: true})};
}

async function publicationCard(t, {refuse = false} = {}) {
  const seed = t.data.cards.find(c => c.status === 'review');
  if (!seed) throw new Skip('needs a seeded review card');
  const pub = {number: 17, url: 'https://github.com/example/project/pull/17', policy: 'approval', forge: 'GitHub', state: 'failed',
    candidate_revision: 'a'.repeat(40), reason: 'PR #17: checks failed.'};
  const card = {...seed, status: 'review', publish: pub}, calls = [], path = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: t.data.cards.map(c => c.id === card.id ? card : c), decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
  await fake(t.page).route(['POST /api/cards/{card}/publish/abandon', 'POST /api/cards/{card}/publish/retry'], r => {
    const action = r.request().url().split('/').at(-1);
    calls.push({action, payload: r.request().postDataJSON()});
    if (refuse) return json(r, {error: 'Publication changed on the forge. Reload and check the PR.'}, 409);
    pub.state = action === 'retry' ? 'requested' : 'abandoned'; pub.reason = null;
    return json(r, pub);
  }, {url: `**${path}/publish/*`});
  await t.open(); await t.openDrawer(card.title); await t.inspect('Publish');
  return {card, pub, calls, region: t.page.getByRole('region', {name: 'Publication', exact: true})};
}

module.exports = suite('card-decisions', [
  // ---- 2.08 ----
  {name: '2.08 a plan-ready card shows its decision before the detail tabs and approves once by keyboard', viewports: VP, needs: ['cards'], fn: async t => {
    const {calls} = await planCard(t);
    await t.open(); await t.openDrawer('Plan decision fixture');
    const plan = drawer(t).getByRole('region', {name: 'Plan', exact: true});
    await plan.getByText('The card waits for plan approval.', {exact: false}).waitFor();
    const tabs = drawer(t).getByRole('tablist', {name: 'Card detail'});
    assert.ok(await top(plan) < await top(tabs), 'the plan decision is above the card detail tabs');
    const approve = plan.getByRole('button', {name: 'Approve and run'});
    const box = await approve.boundingBox();
    assert.ok(box && box.y + box.height <= t.vp.height, `Approve and run is visible without scrolling (bottom ${box && box.y + box.height})`);
    await noOverflow(t); await t.shot(`decisions-plan-${t.vpName}.png`);
    await approve.focus(); await t.page.keyboard.press('Enter');
    await plan.getByText('Approved plan, revision 2.').waitFor();
    assert.deepEqual(calls, [['approve', {revision: 1, comment: ''}]]);
    assert.ok(await focused(t, '[data-card-plan]'), 'focus stays on the plan after the decision');
  }},
  {name: '2.08 split form names missing fields and keeps the form for a retry after a refusal', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const card = {...t.data.cards[0], status: 'draft', parent_id: undefined};
    const path = `**/api/cards/${card.id}/children`, sent = [];
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: [{name: 'writer'}]}), {url: '**/api/agents?project=*'});
    await fake(t.page).route(['GET /api/cards/{card}/children', 'POST /api/cards/{card}/children'], r => {
      if (r.request().method() !== 'POST') return json(r, []);
      sent.push(r.request().postDataJSON());
      return json(r, {error: 'The project is paused.'}, 409);
    }, {url: path});
    await t.open(); await t.openDrawer(card.title);
    await drawer(t).getByRole('button', {name: 'Split into child cards'}).click();
    const form = t.page.getByRole('form', {name: 'Child card assignments'});
    const create = form.getByRole('button', {name: 'Create child cards'});
    const problem = form.locator('[data-split-problem]');
    await problem.getByText('Child 1 needs a title, a goal, a deliverable and an owner.', {exact: true}).waitFor();
    assert.equal(await create.isEnabled(), false);
    const described = await create.getAttribute('aria-describedby');
    assert.ok(described && await problem.getAttribute('id') === described, 'Create names the reason it is disabled');
    const row = form.getByRole('group', {name: 'Child 1'});
    await row.getByRole('textbox', {name: 'Title'}).fill('Update parser');
    await row.getByRole('textbox', {name: 'Goal'}).fill('Keep comments');
    assert.match(await problem.innerText(), /Child 1 needs a deliverable and an owner\./);
    await row.getByRole('textbox', {name: 'Deliverable'}).fill('Parser notes');
    const owner = row.getByRole('combobox', {name: 'Owner'});
    await owner.scrollIntoViewIfNeeded();
    await owner.fill('wri');
    // Keyboard choice. ArrowDown opens the list again if a phone scroll closed it (Combo behavior, plan item 2.16), then Enter picks.
    await owner.press('ArrowDown'); await owner.press('Enter');
    await problem.waitFor({state: 'detached'});
    assert.equal(await create.isEnabled(), true);
    await t.shot(`decisions-split-${t.vpName}.png`);
    await create.focus(); await t.page.keyboard.press('Enter');
    await form.locator('[data-row-error]').getByText('The project is paused.', {exact: false}).waitFor();
    assert.equal(sent.length, 1, 'one press sends one request');
    assert.equal(await row.getByRole('textbox', {name: 'Title'}).inputValue(), 'Update parser', 'the refusal keeps the typed rows');
    await t.page.waitForTimeout(5600); // a board poll must not resend the refused request
    assert.equal(sent.length, 1);
    assert.equal(await create.isEnabled(), true, 'the operator can retry');
    await noOverflow(t);
  }},
  ...[['failed', 'Automatic triage returned an invalid result. Specify this card manually.'], ['clarification', 'Clarify and specify this card manually: which target?']].map(([kind, detail]) => ({
    name: `2.08 triage ${kind} offers Specify and moves focus to its goal field`, viewports: VP, needs: ['cards'], fn: async t => {
      const {region} = await triageCard(t, kind, detail);
      const go = region.getByRole('button', {name: 'Specify this card'});
      await go.waitFor();
      await t.shot(`decisions-triage-${kind}-${t.vpName}.png`);
      await go.focus(); await t.page.keyboard.press('Enter');
      const specify = drawer(t).getByRole('region', {name: 'Specify', exact: true});
      await specify.waitFor();
      await t.page.waitForFunction(() => document.activeElement?.closest('section[aria-label="Specify"]') && document.activeElement.tagName === 'TEXTAREA');
      assert.equal(await drawer(t).getByRole('tab', {name: /^Workflow/}).getAttribute('aria-selected'), 'true');
      await noOverflow(t);
    },
  })),
  {name: '2.08 triage result offers no Specify when the controller does not allow it', needs: ['cards'], fn: async t => {
    const {region} = await triageCard(t, 'failed', 'Automatic triage returned an invalid result. Specify this card manually.', ['block', 'cancel']);
    await region.getByText('Planning failed', {exact: true}).waitFor();
    assert.equal(await region.getByRole('button', {name: 'Specify this card'}).count(), 0);
  }},
  // ---- 2.09: retryable reads ----
  {name: '2.09 a failed card detail read offers Retry, which reads again and clears the error', viewports: VP, needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const card = t.data.cards.find(c => c.status !== 'archived');
    let fail = true, reads = 0;
    await fake(t.page).route(['GET /api/cards/{card}/attempts'], r => { reads++; return fail ? json(r, {error: 'store busy'}, 503) : json(r, []); }, {url: `**/api/cards/${card.id}/attempts`});
    await t.open(); await t.openDrawer(card.title);
    const banner = drawer(t).locator('[data-detail-errors]');
    await banner.waitFor();
    assert.match(await banner.innerText(), /attempts: store busy/);
    const retry = banner.getByRole('button', {name: 'Retry'});
    await t.shot(`decisions-read-error-${t.vpName}.png`);
    fail = false; const before = reads;
    await retry.focus(); await t.page.keyboard.press('Enter');
    await banner.waitFor({state: 'detached', timeout: 3000});
    assert.ok(reads > before, 'Retry reads the card again');
  }},
  {name: '2.09 a failed knowledge read in the inspector offers Retry', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const card = t.data.cards.find(c => c.status !== 'archived');
    let fail = true;
    await fake(t.page).route(['GET /api/knowledge/artifacts'], r => fail ? json(r, {error: 'index offline'}, 503) : json(r, []), {url: /\/api\/knowledge\/artifacts\?/});
    await t.open(); await t.openDrawer(card.title); await t.inspect('Knowledge');
    const alert = drawer(t).locator('[data-artifact-error]');
    await alert.waitFor();
    assert.match(await alert.innerText(), /index offline/);
    fail = false;
    await alert.getByRole('button', {name: 'Retry'}).click();
    await drawer(t).getByText(/No artifacts are linked to this card/).waitFor();
  }},
  {name: '2.09 checkpoint restore: a failed diff read is retryable and a refused restore keeps Confirm for an explicit retry', viewports: VP, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const project = t.data.projectId, session = 'ses-208';
    const card = {id: 'card-208', project_id: project, title: 'Card restore retry', body: '', status: 'review', priority: 1, dependencies: [], created_at: at};
    const entries = [{index: 1, role: 'user', text: 'Edit the notes', at}, {index: 3, role: 'tool', at, text: '{"name":"attributed_edit","arguments":{"path":"notes.txt"},"output":"recorded notes.txt"}'}, {index: 2, role: 'assistant', text: 'Notes updated.', at}];
    const result = {restored: ['notes.txt'], kept: [], conflicts: []};
    let diffFails = 1, restoreFails = 1; const calls = [];
    await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: /\/api\/board\?/});
    await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: new RegExp(`/api/projects/${project}/cards(\\?.*)?$`)});
    await fake(t.page).route(['GET /api/cards/{card}', 'GET /api/cards/{card}/attempts', 'GET /api/cards/{card}/best-of', 'GET /api/cards/{card}/budget', 'GET /api/cards/{card}/children', 'GET /api/cards/{card}/events', 'GET /api/cards/{card}/patch', 'GET /api/cards/{card}/transcript', 'GET /api/cards/{card}/workspace', 'GET /api/cards/{id}/spending'], r => {
      const empty = emptyCardRead(r); if (empty) return empty;
      const p = new URL(r.request().url()).pathname;
      if (p.endsWith('/transcript')) return json(r, {session: {id: session, agent: 'orchestrator', project, profile_id: 'general', goal: 'Attempt', status: 'completed', created_at: at, updated_at: at}, runs: [session], entries});
      return json(r, p.endsWith('/card-208') ? card : /\/(events|patch|attempts)$/.test(p) ? [] : p.endsWith('/best-of') ? null : {});
    }, {url: /\/api\/cards\/card-208(\/[a-z-]+)?$/});
    await fake(t.page).route(['GET /api/checks/{card}'], r => json(r, []), {url: '**/api/checks/card-208'});
    await fake(t.page).route(['GET /api/checkpoints'], r => json(r, [{id: 'cp-208', session_id: session, message_index: null, step: 0, changed: ['notes.txt'], card_id: card.id, attempt_id: 'attempt-208'}]), {url: '**/api/checkpoints?card=card-208'});
    await fake(t.page).route(['GET /api/checkpoints/{id}/diff'], r => { calls.push('diff'); return diffFails-- > 0 ? json(r, {error: 'checkout locked'}, 503) : json(r, {...result, diff: '-edited\n+original\n'}); }, {url: '**/api/checkpoints/cp-208/diff'});
    await fake(t.page).route(['POST /api/checkpoints/{id}/restore'], r => { calls.push(r.request().postDataJSON()); return restoreFails-- > 0 ? json(r, {error: 'files changed since the preview'}, 409) : json(r, result); }, {url: '**/api/checkpoints/cp-208/restore'});
    await t.open({view: 'board'}); await t.openDrawer(card.title);
    await t.inspect('Execution'); const transcript = t.page.locator('[data-card-transcript]');
    const zen = transcript.getByRole('button', {name: 'Zen'}); await zen.waitFor();
    if (await zen.getAttribute('aria-pressed') === 'false') await zen.click();
    await transcript.locator('[data-zen-group]').getByRole('button', {name: /Show the steps/}).click();
    await transcript.locator('[data-zen-group]').getByRole('button', {name: 'Restore to before this'}).click();
    const dialog = t.page.getByRole('dialog', {name: 'Restore to before this'});
    const readError = dialog.locator('[data-diff-error]');
    await readError.waitFor();
    assert.match(await readError.innerText(), /checkout locked/);
    assert.equal(await dialog.getByRole('button', {name: 'Confirm restore'}).count(), 0, 'nothing to confirm without a diff');
    await t.shot(`decisions-restore-read-${t.vpName}.png`);
    await readError.getByRole('button', {name: 'Retry'}).click();
    const confirm = dialog.getByRole('button', {name: 'Confirm restore'});
    await confirm.waitFor();
    await confirm.click();
    await dialog.locator('[data-restore-error]').getByText(/files changed since the preview/).waitFor();
    assert.equal(await dialog.getByText('Restore complete.').count(), 0, 'a refusal is never reported as success');
    assert.deepEqual(calls, ['diff', 'diff', {force: false}]);
    await confirm.click();
    await dialog.getByText('Restore complete.').waitFor();
    assert.deepEqual(calls, ['diff', 'diff', {force: false}, {force: false}]);
    await noOverflow(t);
  }},
  // ---- 2.09: scoped receipts ----
  {name: '2.09 publication retry gives one scoped receipt and a refresh does not resend it', viewports: VP, needs: ['cards'], fn: async t => {
    const {card, calls, region} = await publicationCard(t);
    await region.getByText('PR #17: checks failed.', {exact: true}).waitFor();
    const retry = region.getByRole('button', {name: 'Retry publish', exact: true});
    await retry.focus(); await t.page.keyboard.press('Enter');
    await t.page.keyboard.press('Enter'); // the armed confirm button keeps focus
    const receipt = region.locator('[data-publish-receipt]');
    await receipt.waitFor();
    assert.match(await receipt.innerText(), /Retry publish accepted\. Publication requested/);
    assert.equal(await receipt.getAttribute('role'), 'status');
    assert.deepEqual(calls.map(c => c.action), ['retry']);
    await t.shot(`decisions-publish-receipt-${t.vpName}.png`);
    await t.page.waitForTimeout(5600); // one board poll
    assert.equal(calls.length, 1, 'a poll does not resend');
    await t.inspect('Details');
    const log = drawer(t).getByRole('list', {name: 'Action log of this tab'});
    assert.equal(await log.getByText('Retry publish accepted.', {exact: false}).count(), 1, 'one action, one receipt');
    await t.page.reload(); await t.page.waitForLoadState('networkidle').catch(() => {});
    await t.page.waitForTimeout(800);
    assert.equal(calls.length, 1, 'a reload does not resend');
    assert.ok(card.publish.state === 'requested');
  }},
  {name: '2.09 a refused publication action shows the refusal and no success receipt', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const {calls, region} = await publicationCard(t, {refuse: true});
    await region.getByRole('button', {name: 'Abandon publish', exact: true}).click();
    await region.getByRole('button', {name: 'Confirm abandon publish', exact: true}).click();
    await region.getByRole('alert').getByText(/Publication changed on the forge/).waitFor();
    assert.equal(await region.locator('[data-publish-receipt]').count(), 0);
    assert.equal(calls.length, 1);
    await t.inspect('Details');
    const log = drawer(t).getByRole('list', {name: 'Action log of this tab'});
    await log.getByText(/Publication changed on the forge/).waitFor();
    assert.equal(await log.getByText('accepted', {exact: true}).count(), 0);
  }},
]);
