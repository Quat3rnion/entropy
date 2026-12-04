const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm782');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

module.exports = suite('m782', [
  {name: 'm782 split a card with searchable profile owners and show child states', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status === 'draft') ?? {...t.data.cards[0], status: 'draft'};
    const path = `**/api/cards/${card.id}/children`;
    let rows = [], sent;
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: [{name: 'writer'}, {name: 'reviewer'}]}), {url: '**/api/agents?project=*'});
    await fake(t.page).route(['GET /api/cards/{card}/children', 'POST /api/cards/{card}/children'], r => {
      if (r.request().method() !== 'POST') return json(r, rows);
      sent = r.request().postDataJSON().children;
      rows = sent.map((spec, i) => ({card_id: `child-${i}`, ...spec, status: i === 0 ? 'draft' : 'review'}));
      return json(r, rows, 201);
    }, {url: path});
    await t.open();
    await t.openDrawer(card.title);
    await t.page.getByRole('button', {name: 'Split into child cards'}).click();
    const form = t.page.getByRole('form', {name: 'Child card assignments'});
    const create = form.getByRole('button', {name: 'Create child cards'});
    assert.equal(await create.isEnabled(), false);
    await form.getByRole('button', {name: 'Add child card'}).click();
    for (const [i, name, title] of [[0, 'writer', 'Update parser'], [1, 'reviewer', 'Write notes']]) {
      const row = form.getByRole('group', {name: `Child ${i + 1}`});
      await row.getByRole('textbox', {name: 'Title'}).fill(title);
      await row.getByRole('textbox', {name: 'Goal'}).fill(`Goal for ${title}`);
      await row.getByRole('textbox', {name: 'Deliverable'}).fill(`Deliverable for ${title}`);
      const owner = row.getByRole('combobox', {name: 'Owner'});
      await owner.scrollIntoViewIfNeeded();
      await owner.fill(name.slice(0, 3));
      assert.equal(await create.isEnabled(), false);
      await t.page.getByRole('option', {name}).click();
    }
    await create.click();
    const list = t.page.getByRole('list', {name: 'Child cards'});
    await list.getByRole('button', {name: 'Update parser'}).waitFor();
    assert.equal(await list.getByText('review', {exact: true}).count(), 1);
    assert.deepEqual(sent.map(row => row.owner), ['writer', 'reviewer']);
    await noOverflow(t);
    await t.shot(`m782-split-${t.vpName}.png`);
  }},
  {name: 'm782 empty owner list does not accept a typed ID', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const card = {...t.data.cards[0], status: 'draft'};
    await fake(t.page).route(['GET /api/cards/{card}'], r => json(r, card), {url: `**/api/cards/${card.id}`});
    await fake(t.page).route(['GET /api/cards/{card}/children'], r => json(r, []), {url: `**/api/cards/${card.id}/children`});
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: []}), {url: '**/api/agents?project=*'});
    await t.open();
    await t.openDrawer(card.title);
    await t.page.getByRole('button', {name: 'Split into child cards'}).click();
    await t.page.getByText('No agent profiles for this project.').waitFor();
    assert.equal(await t.page.getByRole('form', {name: 'Child card assignments'}).getByRole('combobox', {name: 'Owner'}).isEnabled(), false);
  }},
]);
