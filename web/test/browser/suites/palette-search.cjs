// 2.07: the command palette searches every card of the board before it limits the list. A unique match at position 81 opens by
// keyboard, a search with no match says so, a long result list says how many matches are hidden, and choosing a card from the
// palette still asks before it discards an unsaved inspector draft. The board is MOCKED in the browser; nothing is written.
const {suite, assert, Skip} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'palette-search');
const {json} = require('./_shared.cjs');

// Owner metadata is not under test. An empty summary keeps an older scratch controller (no /api/board/meta) from logging a 404.
const noMeta = t => fake(t.page).route(['GET /api/board/meta'], r => json(r, {project: t.data.projectId, total: 0, cards: {}}));
// 100 cards. Position 81 (index 80) is a real card of the scratch controller, so its detail reads are real; the others are fillers.
async function bigBoard(t) {
  const real = t.data.cards.find(c => c.status !== 'archived');
  if (!real) throw new Skip('needs an open card');
  const cards = Array.from({length: 100}, (_, i) => i === 80 ? real : {...real, id: `card-pal-${i + 1}`, title: `Scoped item ${i + 1}`, status: 'todo', dependencies: []});
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards, decisions: []}), {url: /\/api\/board\?/});
  await noMeta(t);
  return {real, cards};
}
async function openPalette(t) {
  await t.page.keyboard.press('Control+k'); await t.page.locator('.palette').waitFor();
  assert.equal(await t.page.evaluate(() => document.activeElement.getAttribute('role')), 'combobox', 'the palette did not take focus');
}
const options = t => t.page.locator('#pal-list [role=option]');
const cardOptions = async t => (await options(t).allInnerTexts()).filter(l => l.startsWith('Card: '));

module.exports = suite('palette-search', [
  {name: '2.07 palette: a unique card at position 81 is found and opens by keyboard; a missing match is honest', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {real} = await bigBoard(t);
    await t.open();
    await openPalette(t);
    await t.page.keyboard.type(real.title);
    assert.deepEqual(await cardOptions(t), [`Card: ${real.title}`], 'the card at position 81 is not in the palette');
    // Move to the card option by keyboard only, then open it.
    const labels = await options(t).allInnerTexts();
    for (let i = 0; i < labels.indexOf(`Card: ${real.title}`); i++) await t.page.keyboard.press('ArrowDown');
    assert.equal(await t.page.locator('#pal-list li.on').innerText(), `Card: ${real.title}`);
    await t.page.keyboard.press('Enter'); await t.page.locator('.palette').waitFor({state: 'detached'});
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'}); await drawer.waitFor();
    await t.page.waitForFunction(title => document.getElementById('insp-title')?.textContent === title, real.title);
    await t.shot(`palette-81-${t.vpName}.png`);
    // No match: one honest row, no card and nothing selectable.
    await openPalette(t);
    await t.page.keyboard.type('zz no card has this title 2.07');
    assert.deepEqual(await options(t).allInnerTexts(), ['No matching command']);
    assert.equal(await t.page.locator('#pal-list [aria-selected=true]').count(), 0, 'the empty state is selectable');
    assert.equal(await t.page.locator('[data-pal-more]').count(), 0, 'the empty state claims hidden matches');
    await t.page.keyboard.press('Enter'); assert.equal(await t.page.locator('.palette').count(), 1, 'Enter on no match closed the palette');
    await t.page.keyboard.press('Escape'); await t.page.locator('.palette').waitFor({state: 'detached'});
  }},
  {name: '2.07 palette: a long result list is bounded and says how many matches are not shown', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    await bigBoard(t);
    await t.open(); await openPalette(t);
    await t.page.keyboard.type('Scoped item');
    const shown = (await cardOptions(t)).length;
    assert.ok(shown > 0 && shown < 99, `the list is not bounded: ${shown} options`);
    const more = t.page.locator('[data-pal-more]');
    assert.equal(await more.innerText(), `${shown} of 99 matches shown. Type more to narrow the list.`);
    assert.equal(await t.page.getByRole('combobox', {name: 'Command'}).getAttribute('aria-describedby'), 'pal-more', 'the input does not announce the hidden matches');
    await t.shot(`palette-more-${t.vpName}.png`);
    await t.page.keyboard.type(' 99');
    assert.deepEqual(await cardOptions(t), ['Card: Scoped item 99']);
    assert.equal(await more.count(), 0, 'the note stayed after the list fit');
  }},
  {name: '2.07 palette: choosing a card keeps an unsaved workflow draft when the operator cancels', viewports: ['desktop'], needs: ['cards'], fn: async t => {
    const open = t.data.cards.filter(c => c.status !== 'archived'); if (open.length < 2) throw new Skip('needs two open cards');
    const seen = []; let accept = false;
    t.page.on('dialog', d => { seen.push(d.message()); return accept ? d.accept() : d.dismiss(); });
    await noMeta(t); await t.open(); await t.openDrawer(open[0].title); await t.inspect('Workflow');
    const drawer = t.page.getByRole('complementary', {name: 'Card inspector'}), check = drawer.getByRole('textbox', {name: 'New check name'});
    await check.fill('palette-draft-2.07');
    await openPalette(t); await t.page.keyboard.type(open[1].title);
    assert.deepEqual(await cardOptions(t), [`Card: ${open[1].title}`]);
    const labels = await options(t).allInnerTexts();
    for (let i = 0; i < labels.indexOf(`Card: ${open[1].title}`); i++) await t.page.keyboard.press('ArrowDown');
    await t.page.keyboard.press('Enter'); await t.page.waitForTimeout(200);
    assert.equal(seen.length, 1, 'choosing a card did not ask about the draft'); assert.match(seen[0], /workflow form/);
    assert.equal(await drawer.locator('#insp-title').innerText(), open[0].title, 'the card changed after Cancel');
    assert.equal(await check.inputValue(), 'palette-draft-2.07', 'the draft was lost after Cancel');
    // Discard: the chosen card opens.
    accept = true;
    await openPalette(t); await t.page.keyboard.type(open[1].title);
    for (let i = 0; i < labels.indexOf(`Card: ${open[1].title}`); i++) await t.page.keyboard.press('ArrowDown');
    await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(title => document.getElementById('insp-title')?.textContent === title, open[1].title);
    assert.equal(seen.length, 2);
  }}
]);
