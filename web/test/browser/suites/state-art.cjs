const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');

const sizes = ['desktop', 'mobile'];
async function open(t, options) {
  const theme = t.vpName === 'desktop' ? 'dark' : 'light';
  await t.page.addInitScript(theme => {
    localStorage.setItem('entropy.operator.v2', JSON.stringify({theme, themeFollow: false, boardMode: 'list'}));
  }, theme);
  await t.open(options);
  assert.equal(await t.page.locator('html').getAttribute('data-theme'), theme);
}

async function check(t, message, name) {
  const state = t.page.locator('.empty, .chat-empty').filter({hasText: message});
  await state.waitFor();
  await state.scrollIntoViewIfNeeded();
  await t.shot(`${name}-${message}-${t.vpName}.png`);
  const image = state.locator('img');
  assert.equal(await image.count(), 1, message);
  assert.equal(await t.page.locator('.empty img, .chat-empty img').count(), 1);
  assert.equal(await image.getAttribute('alt'), '');
  assert.match(await image.getAttribute('src'), new RegExp(`/${name}(-[\\w-]+)?\\.svg`));
  await image.evaluate(img => img.decode());
  assert.ok(await image.evaluate(img => {
    const r = img.getBoundingClientRect();
    return img.naturalWidth > 0 && r.width > 0 && r.left >= 0 && r.right <= innerWidth &&
      img.parentElement.scrollWidth <= img.parentElement.clientWidth && document.documentElement.scrollWidth <= innerWidth;
  }), `${message}: broken or overflowing illustration`);
}

module.exports = suite('state-art', [
  {name: 'empty board', viewports: sizes, needs: ['project'], noWaitRows: true, fn: async t => {
    await controller(t.page, 'state-art').json('GET /api/board', {cards: [], decisions: []});
    await open(t);
    await check(t, 'No cards yet', 'board');
  }},
  {name: 'first project', viewports: sizes, noWaitRows: true, fn: async t => {
    const fake = controller(t.page, 'state-art');
    await fake.json('GET /api/projects', []);
    await fake.json('GET /api/projects/summary', []);
    await open(t, {view: 'projects', project: ''});
    await check(t, 'No projects yet', 'beacon');
  }},
  {name: 'populated board and projects only illustrate a filter miss', viewports: sizes, needs: ['cards'], fn: async t => {
    await open(t);
    for (const [field, message] of [['#search', 'No cards match'], ['#pj-q', 'No project matches']]) {
      if (field === '#pj-q') await t.go('projects');
      const input = t.page.locator(field);
      assert.equal(await t.page.locator('.empty img').count(), 0);
      await input.fill('state-art-unmatched-query');
      await check(t, message, 'search');
      assert.ok(await input.evaluate(el => document.activeElement === el));
      await input.fill('');
      await t.page.locator('.empty img').waitFor({state: 'detached'});
    }
  }},
  {name: 'new chat and notifications', viewports: sizes, needs: ['project'], fn: async t => {
    await controller(t.page, 'state-art').json('GET /api/notifications', []);
    await open(t, {view: 'chat'});
    await check(t, 'No messages yet', 'chat');
    await t.go('settings');
    await t.page.locator('.cc-nav').getByRole('button', {name: /^Notifications/}).click();
    await check(t, 'No notifications', 'inbox');
    await t.page.getByLabel('Unread only').focus();
    await t.page.keyboard.press('Space');
    await check(t, 'Nothing unread', 'complete');
  }},
  {name: 'plans and project knowledge', viewports: sizes, needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'state-art');
    await fake.json('GET /api/projects/{project}/plans', []);
    for (const key of ['plans', 'notes', 'todos']) await fake.json(`GET /api/knowledge/${key}`, []);
    await fake.json('GET /api/knowledge/search', {notes: [], todos: [], plans: []});
    await open(t, {view: 'plans'});
    await check(t, 'No agent-drafted plans', 'plans');
    await t.go('knowledge');
    await check(t, 'No handwritten plans', 'plans');
    for (const key of ['todos', 'notes']) {
      await t.page.locator(`#kn-${key}`).click();
      await check(t, `No ${key}`, 'plans');
    }
    await t.page.getByLabel('Search project knowledge').fill('missing');
    await check(t, 'No notes match', 'search');
  }},
  {name: 'sessions, search and traces', viewports: sizes, needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'state-art');
    for (const key of ['sessions', 'sessions/search']) await fake.json(`GET /api/${key}`, []);
    await fake.json('GET /api/traces/summaries', {sessions: [], total: 0, limit: 50, offset: 0});
    await open(t, {view: 'sessions'});
    await check(t, 'No sessions', 'sessions');
    await t.page.locator('#sess-q').fill('missing');
    await check(t, 'No sessions match', 'search');
    await t.page.locator('#st-traces').click();
    await check(t, 'No traces', 'sessions');
  }}
]);
