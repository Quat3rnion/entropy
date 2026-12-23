const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

// `settings: {auto_retry: undefined}` is an older controller: JSON leaves the field out.
async function openSettings(t, {role = 'admin', settings = {}, patch} = {}) {
  const fake = controller(t.page, 'auto-retry');
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const state = {auto_triage: true, auto_dispatch: true, auto_retry: false, auto_retry_mark: 4242, auto_review_profile: null, ...settings};
  const writes = [];
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], r => {
    if (r.request().method() === 'PATCH') {
      const body = r.request().postDataJSON();
      writes.push(body);
      if (patch) return patch(r, body);
      Object.assign(state, body);
    }
    return json(r, {project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null, ...state});
  });
  await t.open({view: 'settings'});
  await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
  const region = t.page.getByRole('region', {name: 'Automatic retry', exact: true});
  const choice = region.getByRole('checkbox', {name: 'Retry blocked cards automatically'});
  await choice.waitFor({timeout: 5000});
  return {region, choice, save: region.getByRole('button', {name: 'Save automatic retry'}), writes};
}
async function shot(t, region, name) {
  await region.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
  assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'the page does not scroll sideways');
  await t.shot(`auto-retry-${name}-${t.vpName}.png`);
}
const NO_EFFECT = 'Auto-dispatch is off. Automatic retry has no effect until auto-dispatch is on.';

module.exports = suite('auto-retry', [
  {name: 'automatic retry is off by default, states its facts, and saves only auto_retry by keyboard', needs: ['project'], viewports: ['desktop', 'phone'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t);
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isDisabled());
    const text = await region.innerText();
    assert.match(text, /starts new model requests without you/);
    assert.match(text, /only to cards that are blocked after you turn it on/);
    assert.match(text, /attempt limit of the card ends a series/);
    assert.doesNotMatch(text, /4242|no effect/);
    await shot(t, region, 'off');
    await region.getByRole('button', {name: 'About automatic retry'}).click();
    assert.match(await region.getByRole('tooltip').innerText(), /off by default.*2 minutes.*10 minutes.*30 minutes.*unknown outcome/is);
    await shot(t, region, 'note');
    await t.page.keyboard.press('Escape');
    await choice.focus();
    await t.page.keyboard.press('Space');
    await t.page.keyboard.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    assert.deepEqual(writes, []);
    await shot(t, region, 'unsaved');
    await t.page.keyboard.press('Enter');
    await region.getByText('Automatic retry saved.').waitFor();
    assert.ok(await choice.isChecked());
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [{auto_retry: true}]);
    await choice.uncheck();
    await save.click();
    await region.getByText('Automatic retry saved.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.deepEqual(writes, [{auto_retry: true}, {auto_retry: false}]);
  }},
  {name: 'automatic retry stays visible and says it has no effect while auto-dispatch is off', needs: ['project'], viewports: ['desktop', 'phone'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t, {settings: {auto_dispatch: false}});
    await region.getByText(NO_EFFECT, {exact: true}).waitFor();
    const described = await choice.evaluate(el => el.getAttribute('aria-describedby').split(' ').map(id => document.getElementById(id)?.textContent).join(' '));
    assert.ok(described.includes(NO_EFFECT));
    assert.ok(await choice.isEnabled());
    await shot(t, region, 'dispatch-off');
    await choice.check();
    await save.click();
    await region.getByText('Automatic retry saved.').waitFor();
    assert.deepEqual(writes, [{auto_retry: true}]);
  }},
  {name: 'a controller without auto_retry is unsupported, not off', needs: ['project'], viewports: ['desktop', 'phone'], fn: async t => {
    const {region, choice, save} = await openSettings(t, {settings: {auto_retry: undefined, auto_retry_mark: undefined}});
    await region.getByText(/This controller does not support automatic retry/).waitFor();
    assert.ok(await choice.isDisabled());
    assert.ok(await choice.evaluate(el => el.indeterminate), 'the box shows no value');
    assert.equal(await save.count(), 0);
    await shot(t, region, 'unsupported');
  }},
  {name: 'a rejected automatic retry save shows the controller error and returns to the saved value', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {region, choice, save, writes} = await openSettings(t, {patch: r => json(r, {error: 'Automatic retry refused.'}, 403)});
    await choice.check();
    await save.click();
    await region.getByText('Automatic retry refused.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [{auto_retry: true}]);
    assert.equal(await region.getByText('Automatic retry saved.').count(), 0);
    await shot(t, region, 'refused');
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `automatic retry is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {choice, save, writes} = await openSettings(t, {role, settings: {auto_retry: true}});
      assert.ok(await choice.isChecked());
      assert.ok(await choice.isDisabled());
      assert.ok(await save.isDisabled());
      assert.deepEqual(writes, []);
    },
  })),
  {name: 'card history labels automatic retries and the local branch after a merge', needs: ['cards'], viewports: ['desktop', 'phone'], fn: async t => {
    const fake = controller(t.page, 'auto-retry'), card = t.data.cards[0];
    const retry = {attempt_id: 'attempt-1', retry_class: 'checks_failed', retry: 1, limit: 3, block_seq: 2};
    const base = {branch: 'main', ref: 'refs/entropy/merged/main', merge_commit: 'a'.repeat(40)};
    const rows = [
      ['publish.base_updated', {...base, tip: 'a'.repeat(40), local_branch: 'fast_forwarded'}],
      ['publish.base_kept', {...base, reason: 'A card run is using the enrolled checkout.', new_cards_start_from: 'main'}],
      ['publish.base_fetch_failed', {...base, reason: 'remote refused token=sk-abcdefghijklmnop'}],
      ['auto_review.unsent', {attempt_id: 'attempt-1', reviewer_session: 'ses-review-1'}],
      ['card.unblocked', 'ready'],
      ['auto_retry.unblocked', retry],
      ['auto_retry.unblocked', {...retry, retry_class: 'turn_limit', retry: 2}],
      ['auto_retry.unblocked', {...retry, retry_class: 'new_cause'}],
    ].map(([kind, detail], i) => ({seq: i + 1, card_id: card.id, at: card.created_at, kind, detail: typeof detail === 'string' ? detail : JSON.stringify(detail)}));
    await fake.route('GET /api/cards/{card}/events', r => json(r, rows));
    await t.open(); await t.openDrawer(card.title);
    await t.inspect(/^History/);
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    // Only the last group is open.
    await drawer.locator('details.disclosure > summary', {hasText: 'Publication'}).click();
    await drawer.locator('details.disclosure > summary', {hasText: /^Review/}).click();
    for (const text of ['Automatic retry 1 (attempt limit 3): checks failed', 'Automatic retry 2 (attempt limit 3): turn limit', 'Local branch moved to the merged commit',
      'Local branch left as it was: A card run is using the enrolled checkout.', 'Merged branch could not be fetched: remote refused token=[redacted]', 'Automatic review request not sent'])
    {
      const label = drawer.getByText(text, {exact: true});
      await label.waitFor({timeout: 3000});
      assert.ok(await label.evaluate(el => el.scrollWidth <= el.clientWidth), `${text} is not cut`);
    }
    assert.equal(await drawer.locator('.ev', {hasText: 'new_cause'}).locator('.grow').innerText(), JSON.stringify({...retry, retry_class: 'new_cause'}));
    const group = drawer.locator('details.disclosure', {hasText: 'Automatic retry 1 (attempt limit 3)'});
    await group.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`auto-retry-history-${t.vpName}.png`);
  }},
]);
