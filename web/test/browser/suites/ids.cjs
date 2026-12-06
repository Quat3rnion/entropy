const {suite, assert, VIEWS} = require('../lib.cjs');
const {explanation} = require('./_shared.cjs');

// Free-text fields (not comboboxes, checkboxes, radios or numbers) with their accessible label.
const textFields = p => p.evaluate(() => [...document.querySelectorAll('input:not([type=checkbox]):not([type=radio]):not([type=number]):not([type=hidden]), textarea')]
  .filter(e => e.getAttribute('role') !== 'combobox' && e.offsetParent !== null)
  .map(e => ({type: e.type || 'textarea', label: (e.closest('label')?.textContent || e.getAttribute('aria-label') || e.placeholder || '').replace(/\s+/g, ' ').trim()})));
const ID_WORDS = /\bIDs?\b|identifier|session id|run id|card id|project id|owner id|effect key|\bkey\b/i;
const comboLabels = p => p.evaluate(() => [...document.querySelectorAll('input[role=combobox]')].map(e => ({label: (document.querySelector(`label[for="${e.id}"]`)?.textContent || '').replace(/\s+/g, ' ').trim(), disabled: e.disabled, hint: (e.closest('.combo')?.querySelector('.hint')?.textContent || '').trim()})));
const norm = s => s.replace(/\s+/g, ' ').trim();

module.exports = suite('ids', [
  {name: 'no free-text field in any view, tab or rail mode asks for an id', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const seen = new Set(), add = async where => { for (const f of await textFields(t.page)) seen.add(`${where}: ${f.label || '(unlabelled)'} [${f.type}]`); };
    await t.open(); await add('board');
    for (const v of VIEWS) { await t.go(v); await t.page.waitForTimeout(250); await add(v); }
    await t.go('sessions'); for (const id of ['traces', 'runs', 'broadcast', 'sessions']) { await t.page.locator('#st-' + id).click(); await t.page.waitForTimeout(150); await add('sessions/' + id); }
    await t.go('knowledge'); for (const id of ['notes', 'todos', 'plans', 'artifacts']) { await t.page.locator('#kn-' + id).click(); await t.page.waitForTimeout(150); await add('knowledge/' + id); }
    await t.go('settings'); for (const s of ['Health', 'Security', 'Project location', 'Project workflow', 'Agents', 'Tool permissions', 'Providers', 'Usage', 'Display', 'Access', 'Schedules', 'Notifications', 'Runtime']) { await t.page.locator('.cc-nav').getByRole('button', {name: s}).click(); await t.page.waitForTimeout(100); await add('settings/' + s); }
    await t.go('board'); await t.openCreateForm(); for (const m of ['Create empty project', 'Enroll existing checkout', 'Clone from SSH remote']) { await t.createForm().getByRole('button', {name: m}).click(); await add('rail/' + m); }
    const unl = [...seen].filter(x => /\(unlabelled\)/.test(x)); assert.deepEqual(unl, [], 'unlabelled text fields');
    // A plugin setting that names a host environment variable (such as "API key environment variable") is a name, not an ID.
    const bad = [...seen].filter(x => { const l = x.split(': ').slice(1).join(': '); return ID_WORDS.test(l) && !/environment variable \[text\]$/i.test(l); });
    assert.deepEqual(bad, [], 'id-like text fields');
    assert.equal(await t.page.getByText(/Open (an existing project )?by (project )?ID/i).count(), 0);
    assert.equal(await t.page.locator('input[type=password]').count(), 0);
    console.log(`#   ${seen.size} distinct free-text fields checked`);
  }},
  {name: 'the project list in the rail offers exactly the controller projects (name and short id)', needs: ['project'], fn: async t => {
    await t.open(); await t.openRail(); const o = await t.rail().locator('.proj-item').allInnerTexts(); assert.equal(o.length, t.data.projects.length);
    for (const p of t.data.projects) assert.ok(o.some(x => norm(x).includes(p.name || '') && x.includes(p.id.replace(/^prj-/, '').slice(0, 8))), `missing ${p.name} ${p.id}`);
  }},
  {name: 'the card select and dependency select offer exactly the cards of the open project', needs: ['cards'], fn: async t => {
    await t.open(); await t.combo('Open a card').click(); let o = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts();
    assert.equal(o.length, t.data.cards.length); for (const c of t.data.cards) assert.ok(o.some(x => norm(x).startsWith(norm(c.title))), 'missing card ' + c.title);
    await t.page.keyboard.press('Escape'); await t.page.locator('details.disclosure > summary').first().click(); await t.page.getByRole('group', {name: 'Start in'}).getByRole('button', {name: 'Draft'}).click();
    await t.combo('Depends on (cards in this project)').click(); o = await t.page.locator('ul[role=listbox] > li[role=option]').allInnerTexts(); assert.equal(o.length, t.data.cards.length);
    await t.page.keyboard.type('zzzz'); await t.page.keyboard.press('Enter'); assert.equal(await t.page.locator('.chip-sel').count(), 0, 'text that matched nothing became a dependency');
  }},
  {name: 'a card id typed into the card select cannot be submitted as a value', needs: ['cards'], fn: async t => {
    await t.open(); const c = t.combo('Open a card'); await c.click(); await c.fill('card-not-a-real-card-id'); await t.page.keyboard.press('Enter');
    assert.equal(await t.page.getByRole('complementary', {name: 'Card inspector'}).count(), 0, 'inspector opened for an unloaded id');
  }},
  {name: 'sessions are chosen from the loaded list, with one search box and no ID entry (OP-7)', fn: async t => {
    await t.open({view: 'sessions'});
    assert.equal(await t.page.getByRole('combobox', {name: 'Session', exact: true}).count(), 0, 'a second session search came back');
    assert.equal(await t.page.locator('input[type=search]#sess-q').count(), 1);
    if (t.data.sessions.length) {
      const row = t.page.locator('[data-session-row] .rowbtn').first(); await row.waitFor(); await row.click();
      await t.page.locator('#sd-h').waitFor(); assert.equal(await row.getAttribute('aria-pressed'), 'true');
    } else { await t.page.getByRole('heading', {name: 'No sessions'}).waitFor(); }
  }},
  {name: 'run select: lists runs or is disabled with a reason; the run id is shown read-only', fn: async t => {
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click(); await t.page.waitForTimeout(500); const c = t.combo('Run');
    if (t.data.runs.length) {
      assert.ok(!(await c.isDisabled())); await c.click(); await t.page.keyboard.press('ArrowDown'); await t.page.keyboard.press('Enter');
      const dd = t.page.locator('dt:text-is("Run ID") + dd'); await dd.waitFor(); assert.match(await dd.innerText(), /read-only/); assert.equal(await dd.locator('input').count(), 0);
    } else { assert.ok(await c.isDisabled()); assert.match(await t.page.locator('.combo').filter({has: c}).locator('.hint').innerText(), /No worker run has been recorded/); }
  }},
  {name: 'broadcast recipients and new-session agent are selects fed by the controller', fn: async t => {
    await t.open({view: 'sessions'}); await t.page.locator('#st-broadcast').click(); const r = t.combo('Recipients');
    if (t.data.agents.length || t.data.global || t.data.runs.length || t.data.sessions.length) { assert.ok(!(await r.isDisabled())); await r.click(); assert.ok(await t.page.locator('ul[role=listbox] > li[role=option]').count() >= 1); await t.page.keyboard.press('Escape'); }
    else assert.ok(await r.isDisabled());
    assert.ok(await t.page.getByRole('button', {name: 'Send broadcast'}).isDisabled(), 'Send broadcast must stay disabled with no recipient');
    assert.equal(await t.page.getByRole('textbox', {name: /recipient|sender|channel/i}).count(), 0);
    await t.page.locator('#st-sessions').click(); await t.page.getByRole('button', {name: 'New session'}).click(); const a = t.combo('Agent');
    assert.ok(await a.count() === 1); await t.page.getByRole('textbox', {name: 'Goal'}).fill('x'); assert.ok(await t.page.getByRole('button', {name: 'Create session'}).isDisabled(), 'Create session is enabled without an agent chosen');
  }},
  {name: 'knowledge: plan, note and artifact-owner are selects', needs: ['project'], fn: async t => {
    await t.open({view: 'knowledge'}); await t.page.locator('#kn-artifacts').click(); assert.equal(await t.combo('Plan').count(), 1);
    await t.page.getByRole('button', {name: 'Card', exact: true}).click(); assert.equal(await t.combo('Card').count(), 1);
    await t.page.locator('#kn-notes').click(); assert.equal(await t.combo('Edit an existing note').count(), 1);
    await t.page.locator('#kn-todos').click(); assert.equal(await t.combo('Plan (optional; empty means standalone)').count(), 1);
  }},
  {name: 'Publish tab has no effect-key field and says why', needs: ['cards'], fn: async t => {
    await t.open(); await t.openDrawer(); await t.page.getByRole('tablist', {name: 'Card detail'}).getByRole('tab', {name: 'Publish'}).click();
    await explanation(t.page, 'About publishing', /Effect records \(idempotency keys\) cannot be looked up here/); assert.equal(await t.page.getByText('Look up an effect by key').count(), 0);
  }},
  {name: 'filters are selects or segmented buttons, not text', needs: ['cards'], fn: async t => {
    await t.open(); const f = t.page.locator('[role=search]'); assert.ok(await f.getByRole('group', {name: 'Status filter'}).count() === 1);
    assert.equal(await f.locator('select').count(), 2); assert.equal(await f.locator('input[type=search]').count(), 1, 'only the free-text card search is a text field');
  }}
]);
