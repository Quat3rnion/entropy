const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm784');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow, composer} = H;

const spend = {known_usd: 8, priced_calls: 1, unpriced_calls: 2};
const cardRoutes = async (t, extra = {}) => {
  const card = t.data.cards.find(c => c.status !== 'archived');
  const project = t.data.projectId;
  let row = {spend, limits: {limit_usd: 10}, warning: true, paused: 'Project limit reached ($10.00 USD).', ...extra};
  let allowed = 0;
  await fake(t.page).route(['GET /api/projects/{id}/spending/cards'], r => json(r, {[card.id]: row}), {url: `**/api/projects/${project}/spending/cards`});
  await fake(t.page).route(['GET /api/cards/{id}/spending', 'PUT /api/cards/{id}/spending'], r => {
    if (r.request().method() === 'PUT') row = {...row, limits: r.request().postDataJSON()};
    return json(r, row);
  }, {url: `**/api/cards/${card.id}/spending`});
  await fake(t.page).route(['POST /api/cards/{id}/spending/resume'], r => {
    assert.equal(r.request().method(), 'POST');
    allowed++;
    row = {...row, paused: null, unsaved_child_edits: false};
    return json(r, {resumed: true});
  }, {url: `**/api/cards/${card.id}/spending/resume`});
  return {card, current: () => row, allowed: () => allowed};
};

module.exports = suite('m784', [
  {name: 'm784 show partial spend and resume once from the card inspector', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {card, current, allowed} = await cardRoutes(t);
    await t.open();
    await t.page.getByText('Spending paused', {exact: true}).waitFor();
    await t.openDrawer(card.title); await t.advancedOptions();
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    await drawer.locator('[data-card-context]').getByText('at least $8.00, 2 calls unpriced').waitFor();
    const form = drawer.getByRole('form', {name: 'Card spending limit'});
    await form.getByRole('textbox', {name: 'Card limit (USD)'}).fill('12');
    await form.getByRole('button', {name: 'Save card limit'}).click();
    await t.page.locator('.live > .note.ok').filter({hasText: 'Spending limits saved.'}).waitFor();
    assert.equal(current().limits.limit_usd, 12);
    await noOverflow(t);
    await t.shot(`m784-card-${t.vpName}.png`);
    await drawer.getByRole('button', {name: 'Resume once'}).click();
    await drawer.getByRole('button', {name: 'Allow one request'}).click();
    await drawer.locator('[data-spending-paused]').waitFor({state: 'hidden'});
    assert.equal(allowed(), 1);
  }},
  {name: 'm784 save lifetime and daily project limits and the unpriced policy', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const {projectId} = t.data;
    let limits = {limit_usd: null, daily_limit_usd: null, block_unpriced: false};
    await fake(t.page).route(['GET /api/projects/{id}/spending', 'PUT /api/projects/{id}/spending'], r => {
      if (r.request().method() === 'PUT') limits = r.request().postDataJSON();
      return json(r, {limits, spend, daily_spend: spend});
    }, {url: `**/api/projects/${projectId}/spending`});
    await t.open({view: 'settings'});
    await t.page.getByRole('button', {name: 'Spending limits', exact: true}).click();
    const form = t.page.getByRole('form', {name: 'Project spending limits'});
    await form.getByRole('textbox', {name: 'Project limit (USD)', exact: true}).fill('20');
    await form.getByRole('textbox', {name: 'Daily project limit (USD)', exact: true}).fill('4.50');
    await form.getByRole('checkbox', {name: 'Pause on unpriced calls when a limit applies'}).check();
    await form.getByRole('button', {name: 'Save project limits'}).click();
    await t.page.locator('.live > .note.ok').filter({hasText: 'Spending limits saved.'}).waitFor();
    assert.deepEqual(limits, {limit_usd: 20, daily_limit_usd: 4.5, block_unpriced: true});
    await noOverflow(t);
    await t.shot(`m784-project-${t.vpName}.png`);
  }},
  {name: 'm784 viewer can read but cannot change limits or resume', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const {card} = await cardRoutes(t);
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}}));
    await t.open();
    await t.openDrawer(card.title); await t.advancedOptions();
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    await drawer.getByRole('textbox', {name: 'Card limit (USD)'}).waitFor();
    assert.equal(await drawer.getByRole('textbox', {name: 'Card limit (USD)'}).isEnabled(), false);
    assert.equal(await drawer.getByRole('button', {name: 'Resume once'}).isEnabled(), false);
  }},
  {name: 'm784 confirm the loss of pending child edits before changing its limit or resuming', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const {card, current, allowed} = await cardRoutes(t, {unsaved_child_edits: true});
    await t.open();
    await t.openDrawer(card.title); await t.advancedOptions();
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'});
    await drawer.getByRole('textbox', {name: 'Card limit (USD)'}).fill('12');
    await drawer.getByRole('button', {name: 'Save card limit'}).click();
    const dialog = t.page.getByRole('dialog');
    await dialog.getByText("This child's unsaved edits will be discarded.").waitFor();
    assert.equal(current().limits.limit_usd, 10);
    await dialog.getByRole('button', {name: 'Cancel'}).click();
    await drawer.getByRole('button', {name: 'Resume once'}).click();
    await dialog.getByText("This child's unsaved edits will be discarded.").waitFor();
    assert.equal(allowed(), 0);
    await dialog.getByRole('button', {name: 'Resume once and discard edits'}).click();
    await drawer.locator('[data-spending-paused]').waitFor({state: 'hidden'});
    assert.equal(allowed(), 1);
  }},
  {name: 'm784 show chat spend beside context and display a project refusal', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const project = t.data.projectId;
    await fake(t.page).route(['GET /api/context'], r => json(r, {
      scope: 'chat', scope_id: project, model: 'Fixed rates', tokens: 800, window: 10000,
      recorded_at: '2026-01-01T00:00:00Z'
    }), {url: `**/api/context?project=${project}`});
    await fake(t.page).route(['GET /api/projects/{id}/spending/chat'], r => json(r, {spend}), {url: `**/api/projects/${project}/spending/chat`});
    await fake(t.page).route(['POST /api/chat/stream'], r => r.fulfill({
      status: 200, contentType: 'text/event-stream',
      body: 'event: error\ndata: "Project limit ($8.00 USD): recorded spend is at least $8.00, 2 calls unpriced. An operator can raise the limit."\n\n'
    }));
    await t.open({view: 'chat'});
    const bar = t.page.locator('[data-composer-toolbar]');
    await bar.locator('[data-context-meter]').waitFor();
    await H.details(t); await bar.getByText('at least $8.00, 2 calls unpriced', {exact: true}).waitFor(); await t.page.keyboard.press('Escape');
    await composer(t).fill('Try to send');
    await bar.getByRole('button', {name: 'Send'}).click();
    await t.page.locator('[data-stream-error]').filter({hasText: 'An operator can raise the limit.'}).waitFor();
    await bar.getByRole('button', {name: 'Send'}).waitFor();
    await noOverflow(t);
    await t.shot(`m784-chat-${t.vpName}.png`);
  }},
]);
