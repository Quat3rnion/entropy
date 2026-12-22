const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm780');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const url = 'https://github.com/example/project/pull/17';
const sha = 'a'.repeat(40);

async function mock(t, initial, role = 'operator') {
  const seed = t.data.cards.find(c => c.status === 'review');
  if (!seed) throw new Skip('needs a seeded review card');
  const pub = {number: 17, url, policy: 'approval', forge: 'GitHub', state: initial, candidate_revision: sha};
  const card = {...seed, status: 'review', publish: pub};
  const calls = [], path = `/api/cards/${card.id}`;
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'reviewer', name: 'Rae', role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: t.data.cards.map(c => c.id === card.id ? card : c), decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**${path}`});
  await fake(t.page).route(['POST /api/cards/{card}/publish/abandon', 'POST /api/cards/{card}/publish/retry'], r => {
    const action = r.request().url().split('/').at(-1);
    calls.push({action, payload: r.request().postDataJSON()});
    pub.state = action === 'retry' ? 'requested' : 'abandoned';
    pub.reason = null;
    return json(r, pub);
  }, {url: `**${path}/publish/*`});
  return {card, pub, calls};
}

async function openPublish(t, card) {
  if (await t.page.locator('.k-card').count()) {
    await t.page.locator(`[data-card="${card.id}"]`).click();
  } else {
    await t.openDrawer(card.title);
  }
  await t.inspect('Publish');
  return t.page.getByRole('region', {name: 'Publication', exact: true});
}

module.exports = suite('m780', [
  {name: 'm780 secondary publication reports its branch and target without a merge or release', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {card, pub} = await mock(t, 'secondary_published');
    pub.number = pub.url = null;
    pub.branch = 'entropy/candidate';
    pub.secondary_publication = {upstream_id: 'second', repository_key: 'upstream:github:github.com/team/app', action: 'branch', candidate_revision: sha};
    await t.open();
    const region = await openPublish(t, card);
    await region.locator('[data-publish-state]').waitFor();
    assert.match(await region.innerText(), /Branch published to secondary/);
    assert.match(await region.innerText(), /github.com\/team\/app/);
    assert.match(await region.innerText(), /entropy\/candidate/);
    assert.equal(await region.getByRole('button').count(), 0);
    await noOverflow(t);
  }},
  {name: 'm780 board PR badge, live checklist, review wait and merged SHA', viewports: ['desktop', 'mobile'], needs: ['cards'], boardMode: 'kanban', fn: async t => {
    const {card, pub} = await mock(t, 'waiting_on_checks');
    pub.check_details = [{name: 'CI test', status: 'running', url: `${url}/checks`}];
    await t.open();
    await t.revealColumn('review');
    const badge = t.page.getByRole('link', {name: 'PR #17 · merging', exact: true});
    await badge.waitFor();
    assert.equal(await badge.getAttribute('href'), url);
    const region = await openPublish(t, card);
    await region.getByText('Waiting on checks', {exact: true}).waitFor();
    await region.getByRole('list', {name: 'Forge checks'}).getByText('Running').waitFor();
    assert.equal(await region.getByRole('link', {name: 'PR #17', exact: true}).getAttribute('href'), url);
    await noOverflow(t);
    pub.state = 'waiting_for_review';
    await region.getByText('Waiting for review', {exact: true}).waitFor();
    pub.state = 'merged'; pub.merge_commit = 'b'.repeat(40);
    await region.getByText(pub.merge_commit, {exact: true}).waitFor();
    // The card must still render, or an unrendered column would hide the badge too.
    await t.revealColumn('review');
    await t.page.locator(`[data-card="${card.id}"]`).waitFor();
    await badge.waitFor({state: 'hidden'});
  }},
  {name: 'm780 failed publish shows its reason and requires two-step retry or abandon', needs: ['cards'], fn: async t => {
    const {card, pub, calls} = await mock(t, 'failed');
    pub.reason = 'PR #17: checks failed.';
    await t.open();
    const region = await openPublish(t, card);
    await region.getByText(pub.reason, {exact: true}).waitFor();
    await region.getByRole('button', {name: 'Retry publish', exact: true}).click();
    assert.deepEqual(calls, []);
    await region.getByRole('button', {name: 'Confirm retry publish', exact: true}).click();
    await region.getByText('Publication requested', {exact: true}).waitFor();
    await region.getByRole('button', {name: 'Abandon publish', exact: true}).click();
    assert.equal(calls.length, 1);
    await region.getByRole('button', {name: 'Confirm abandon publish', exact: true}).click();
    await region.getByText('Publication abandoned', {exact: true}).waitFor();
    assert.deepEqual(calls, [{action: 'retry', payload: {confirm: true}}, {action: 'abandon', payload: {confirm: true}}]);
  }},
  {name: 'm780 viewer can inspect publication but cannot retry or abandon', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t, 'failed', 'viewer');
    await t.open();
    const region = await openPublish(t, card);
    await region.getByText('Only operators can retry or abandon publication.').waitFor();
    assert.equal(await region.getByRole('button').count(), 0);
    assert.deepEqual(calls, []);
  }},
]);
