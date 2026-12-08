const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, NO_SPEND} = require('./_shared.cjs');

async function openSettings(t, {role = 'admin', settings = {}, patch} = {}) {
  const fake = controller(t.page, 'auto-dispatch');
  await fake.route('GET /api/auth/state', r => json(r, {
    required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role},
  }));
  const state = {auto_triage: true, auto_dispatch: true, auto_review_profile: null, ...settings};
  const writes = [];
  await fake.route(['GET /api/projects/{project}/settings', 'PATCH /api/projects/{project}/settings'], async r => {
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
  const region = t.page.getByRole('region', {name: 'Auto-dispatch', exact: true});
  return {region, choice: region.getByRole('checkbox', {name: 'Start Ready cards automatically'}), save: region.getByRole('button', {name: 'Save auto-dispatch'}), writes};
}

module.exports = suite('auto-dispatch', [
  {name: 'auto-dispatch is on by default and an admin can switch it off and on by keyboard', needs: ['project'], viewports: ['desktop', 'mobile'], fn: async t => {
    const {region, choice, save, writes} = await openSettings(t);
    await choice.waitFor({timeout: 3000});
    assert.ok(await choice.isChecked());
    assert.ok(await save.isDisabled());
    const note = region.getByRole('button', {name: 'About auto-dispatch'});
    await note.click();
    assert.match(await region.getByRole('tooltip').innerText(), /on by default.*Ready card.*Review/is);
    await t.page.keyboard.press('Escape');
    await choice.focus();
    await t.page.keyboard.press('Space');
    await t.page.keyboard.press('Tab');
    assert.ok(await save.evaluate(el => el === document.activeElement));
    assert.deepEqual(writes, []);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`auto-dispatch-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await region.getByText('Auto-dispatch saved.').waitFor();
    assert.equal(await choice.isChecked(), false);
    assert.ok(await save.isDisabled());
    assert.deepEqual(writes, [{auto_dispatch: false}]);
    await choice.check();
    await save.click();
    await t.page.getByText('Auto-dispatch saved.').waitFor();
    assert.ok(await choice.isChecked());
    assert.deepEqual(writes, [{auto_dispatch: false}, {auto_dispatch: true}]);
  }},
  ...['viewer', 'operator'].map(role => ({
    name: `auto-dispatch is read-only for ${role}`, needs: ['project'], fn: async t => {
      const {choice, save, writes} = await openSettings(t, {role, settings: {auto_dispatch: false}});
      await choice.waitFor({timeout: 3000});
      assert.equal(await choice.isChecked(), false);
      assert.ok(await choice.isDisabled());
      assert.ok(await save.isDisabled());
      assert.deepEqual(writes, []);
    },
  })),
  {name: 'auto-dispatch says so when the controller does not report it', needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'auto-dispatch');
    await fake.route(['GET /api/projects/{project}/settings'], r => json(r, {
      project_id: r.params.project, publish_policy: 'patch_only', enforced_by: 'controller', plan_mode: false, repo_map_budget: null,
      auto_triage: true, auto_review_profile: null,
    }));
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Project workflow', exact: true}).click();
    const region = t.page.getByRole('region', {name: 'Auto-dispatch', exact: true});
    await region.getByText(/Auto-dispatch is unavailable/).waitFor();
    assert.equal(await region.getByRole('checkbox').count(), 0);
  }},
  {name: 'a rejected auto-dispatch save shows the controller error and keeps the choice unsaved', needs: ['project'], allowResourceErrors: true, fn: async t => {
    const {region, choice, save, writes} = await openSettings(t, {patch: r => json(r, {error: 'Auto-dispatch refused.'}, 403)});
    await choice.waitFor({timeout: 3000});
    await choice.uncheck();
    await save.click();
    await region.getByText('Auto-dispatch refused.').waitFor();
    assert.deepEqual(writes, [{auto_dispatch: false}]);
    assert.equal(await region.getByText('Auto-dispatch saved.').count(), 0);
  }},
  ...[[true, 'ready', true], [false, 'ready', false], [true, 'blocked', false]].map(([hold, status, shown]) => ({
    name: `a card ${hold ? 'on hold' : 'not on hold'} in ${status} ${shown ? 'says to start it with Run' : 'shows no hold note'}`, needs: ['cards'], boardMode: 'kanban', fn: async t => {
      const fake = controller(t.page, 'auto-dispatch');
      const card = {...t.data.cards[0], status, title: 'Released card', ...(hold ? {auto_dispatch_hold: true} : {})};
      await fake.json('GET /api/board', {cards: [card], decisions: []});
      await fake.route('GET /api/projects/{project}/cards', r => json(r, [card]));
      await fake.route('GET /api/cards/{card}', r => json(r, card));
      await fake.route('GET /api/cards/{card}/events', r => json(r, []));
      for (const [path, body] of Object.entries({
        children: [], attempts: [], patch: [], workspace: {card_id: card.id, file_owner: null, mode: 'shared_tree'},
        budget: {card_id: card.id, status: 'unavailable'}, spending: NO_SPEND, 'best-of': null, transcript: null,
      })) await fake.json(`GET /api/cards/${card.id}/${path}`, body);
      await fake.json(`GET /api/checks/${card.id}`, []);
      await t.open();
      await t.page.locator(`.k-card[data-card="${card.id}"]`).click();
      await t.page.getByRole('complementary', {name: 'Card inspector'}).waitFor();
      const badge = t.page.locator('[data-hold-badge]');
      const note = t.page.locator('[data-dispatch-hold]');
      if (shown) {
        await note.waitFor({timeout: 3000});
        assert.match(await note.innerText(), /On hold: start it with Run/);
        assert.equal(await badge.count(), 1);
        assert.match(await badge.innerText(), /On hold/);
      } else {
        await t.page.getByRole('heading', {name: card.title, exact: true}).waitFor();
        assert.equal(await note.count(), 0);
        assert.equal(await badge.count(), 0);
      }
    },
  })),
]);
