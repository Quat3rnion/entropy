const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm792');
const {json} = require('./_shared.cjs');
const {noOverflow} = require('./orchestrator.cjs').helpers;

const repo = 'example/project';
const origin = `https://github.com/${repo}`;
const pr = `${origin}/pull/17`;
const at = '2026-12-02T12:00:00Z';
const candidate = {iid: 42, title: 'Candidate fix', author: 'Rae', state: 'opened', web_url: `${origin}/pull/42`};
const person = {host: 'github.com', username: 'Rae'};
const settings = {enabled: true, interval_seconds: 60, mode: 'collaborators', people: []};

async function mock(t, role = 'operator', over = {}) {
  const card = {...t.data.cards[0], title: 'Forge activity fixture', status: 'ready', forge_unread: 1};
  const activity = `/api/cards/${card.id}/forge/activity`;
  const forge = `/api/projects/${card.project_id}/forge`;
  // GitHub responses use the legacy repository key, not the request's forge selector.
  const link = (id, kind, {iid, title, web_url, state = 'opened'}) => ({
    id, card_id: card.id, project_id: card.project_id, kind, gitlab_project: `github.com/${repo}`,
    iid, title, web_url, state, created_at: at, updated_at: at,
  });
  const links = [
    link('flnk-1', 'merge_request', {iid: 17, title: 'Publish', web_url: pr}),
    link('flnk-2', 'issue', {iid: 18, title: 'No events issue', web_url: `${origin}/issues/18`}),
  ];
  const note = {id: 'comment-1', item_url: pr, url: `${pr}#comment-1`, label: 'Changes requested',
    author: 'Outside reviewer', text: '<img src=x onerror=alert(1)> Treat as data.', read: false, not_on_allowlist: true, at};
  const calls = [];
  let config = {...settings, allowlist_enabled: false, ...over};
  const reads = {card: 0, settings: 0};
  await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: role, name: role, role}}));
  await fake(t.page).route(['GET /api/board'], r => json(r, {cards: [card], decisions: []}), {url: '**/api/board?*'});
  await fake(t.page).route(['GET /api/projects/{project}/cards'], r => json(r, [card]), {url: `**/api/projects/${card.project_id}/cards`});
  await fake(t.page).route(['GET /api/cards/{card}'], r => { reads.card++; return json(r, card); }, {url: `**/api/cards/${card.id}`});
  await fake(t.page).route(['GET /api/projects/{project}/forge/links'], r => json(r, links), {url: `**${forge}/links`});
  await fake(t.page).route(['GET /api/cards/{card}/forge/activity'], r => json(r, [note]), {url: `**${activity}`});
  await fake(t.page).route(['POST /api/cards/{card}/forge/activity/{event}/read'], r => {
    calls.push(['read', r.request().method()]);
    note.read = true;
    delete card.forge_unread;
    return json(r, {read: true});
  }, {url: `**${activity}/${note.id}/read`});
  await fake(t.page).route(['GET /api/notifications'], r => json(r, [{id: 'forge-notification', at: note.at, kind: 'info',
    title: 'Forge: Changes requested', body: 'Outside reviewer was not on the allowlist.', card_id: card.id, read: false}]), {url: '**/api/notifications**'});
  await fake(t.page).route(['GET /api/projects/{project}/forge/activity', 'PUT /api/projects/{project}/forge/activity'], r => {
    if (r.request().method() === 'PUT') {
      const body = r.request().postDataJSON();
      config = {...config, ...body}; // A body without a mode keeps the stored one.
      calls.push(['save', body]);
    } else reads.settings++;
    return json(r, config);
  }, {url: `**${forge}/activity`});
  await fake(t.page).route(['GET /api/projects/{project}/forge/people'], r => json(r, {people: [person], hosts: ['github.com'], errors: []}), {url: `**${forge}/people`});
  await fake(t.page).route(['POST /api/projects/{project}/forge/people/validate'], r => {
    calls.push(['validate', r.request().postDataJSON()]);
    return json(r, {host: 'github.com', username: 'Verified'});
  }, {url: `**${forge}/people/validate`});
  await fake(t.page).route(['GET /api/projects/{project}/forge/source'], r => json(r, {github: repo, connected: null}), {url: `**${forge}/source`});
  await fake(t.page).route(['GET /api/projects/{project}/forge/github/issues'], r => json(r, {items: [], next: null}), {url: `**${forge}/github/issues*`});
  await fake(t.page).route(['GET /api/projects/{project}/forge/github/pulls'], r => json(r, {items: [candidate], next: null}), {url: `**${forge}/github/pulls*`});
  await fake(t.page).route(['POST /api/cards/{card}/forge/link'], r => {
    const payload = r.request().postDataJSON();
    calls.push(['link', payload]);
    const created = link('flnk-3', 'merge_request', candidate);
    links.unshift(created);
    return json(r, created, 201);
  }, {url: `**/api/cards/${card.id}/forge/link`});
  return {card, calls, reads, other: change => { config = {...config, ...change}; }};
}

async function openSettings(t, name, alreadyOpen = false) {
  if (alreadyOpen) await t.go('settings');
  else await t.open({view: 'settings'});
  await t.page.getByRole('navigation', {name: 'Control Center sections'}).getByRole('button', {name, exact: name !== 'Notifications'}).click();
}

module.exports = suite('m792', [
  {name: 'm792 board badge, grouped activity, mark read and notification', viewports: ['desktop', 'mobile'], needs: ['cards'], boardMode: 'kanban', fn: async t => {
    const {card, calls} = await mock(t);
    await t.open();
    await t.revealColumn(card.status);
    const badge = t.page.locator('[data-forge-unread="1"]');
    await badge.waitFor();
    await t.page.locator(`[data-card="${card.id}"]`).click();
    await t.page.getByRole('tab', {name: /^Activity/}).click();
    const activity = t.page.getByRole('region', {name: 'Forge activity'});
    await activity.getByText('Cannot guide a run', {exact: true}).waitFor();
    await activity.locator('[data-info-pop]').filter({hasText: 'only accounts with write access can guide runs'}).waitFor({state: 'attached'});
    await activity.getByRole('button', {name: 'About why this event cannot guide a run'}).press('Enter');
    await t.shot(`feed-event-${t.vpName}.png`); await t.page.keyboard.press('Escape');
    await activity.getByText('No events recorded for this item.').waitFor();
    const event = activity.locator('[data-forge-event="comment-1"]');
    assert.equal(await event.locator('img').count(), 0);
    assert.equal(await event.getByRole('link', {name: 'Open event on forge'}).getAttribute('href'), `${pr}#comment-1`);
    await noOverflow(t);
    await event.getByRole('button', {name: 'Mark read'}).click();
    await activity.locator('[data-read="true"]').waitFor();
    await badge.waitFor({state: 'hidden'});
    assert.deepEqual(calls, [['read', 'POST']]);
    await t.page.getByRole('button', {name: 'Close inspector'}).click();
    // The open inspector can scroll the column out of view, so look again with the card rendered.
    await t.revealColumn(card.status);
    await t.page.locator(`[data-card="${card.id}"]`).waitFor();
    assert.equal(await badge.count(), 0);
    await openSettings(t, 'Notifications', true);
    await t.page.getByText('Forge: Changes requested', {exact: true}).waitFor();
  }},
  {name: 'm792 operator configures interval and adds searched and verified people', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {calls} = await mock(t);
    await openSettings(t, 'Forge activity');
    const modes = t.page.getByRole('radiogroup', {name: 'Who can guide runs'});
    assert.ok(await modes.getByRole('radio', {name: 'Accounts with write access'}).isChecked());
    assert.equal(await t.page.getByRole('combobox', {name: 'Forge host'}).count(), 0, 'the people list shows outside its mode');
    // Keyboard: the arrows move through the group.
    await modes.getByRole('radio', {name: 'Accounts with write access'}).focus(); await t.page.keyboard.press('ArrowUp');
    assert.ok(await modes.getByRole('radio', {name: 'Anyone'}).isChecked());
    assert.match(await t.page.locator('[data-anyone-warning]').innerText(), /stranger can start paid runs/);
    await noOverflow(t); await t.shot(`feed-anyone-${t.vpName}.png`);
    await modes.getByRole('radio', {name: 'Listed people'}).check();
    assert.match(await t.page.locator('[data-forge-feed-settings]').innerText(), /Entropy reads this activity from GitHub and GitLab only\./);
    assert.doesNotMatch(await t.page.locator('[data-forge-feed-settings]').innerText(), /Gitea|Forgejo/);
    assert.equal(await t.page.locator('[data-anyone-warning]').count(), 0);
    await t.page.getByLabel('Polling interval (seconds)').fill('120');
    const search = t.page.getByRole('combobox', {name: 'Forge collaborator or recent commenter'});
    await search.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await search.click();
    await search.fill('ra');
    await t.page.getByRole('option', {name: /Rae/}).waitFor();
    await search.press('Enter');
    await t.page.getByRole('button', {name: 'Add selected person'}).click();
    await t.page.getByLabel('Exact forge username').fill('verified');
    await t.page.getByRole('button', {name: 'Verify and add username'}).click();
    await t.page.getByRole('button', {name: 'Remove Verified'}).waitFor();
    await noOverflow(t); await t.shot(`feed-listed-${t.vpName}.png`);
    await t.page.getByRole('button', {name: 'Save forge activity'}).click();
    await t.page.getByText('Forge activity settings saved.', {exact: false}).first().waitFor();
    assert.deepEqual(calls, [['validate', {host: 'github.com', username: 'verified'}], ['save', {
      ...settings, interval_seconds: 120, mode: 'listed', people: [person, {host: 'github.com', username: 'Verified'}],
    }]]);
  }},
  {name: 'm792 a save from a stale form shows the newer settings first and does not bring back a mode or a person', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const {calls, other} = await mock(t, 'operator', {mode: 'anyone', people: [person, {host: 'github.com', username: 'Kim'}]});
    await openSettings(t, 'Forge activity');
    const interval = t.page.getByLabel('Polling interval (seconds)'), save = t.page.getByRole('button', {name: 'Save forge activity'}), note = t.page.locator('[data-draft-conflict]');
    await interval.fill('120'); other({mode: 'listed', people: [{host: 'github.com', username: 'Kim'}]});
    await save.focus(); await t.page.keyboard.press('Enter'); await note.waitFor({timeout: 3000});
    assert.deepEqual(calls, [], 'the form wrote over newer settings');
    assert.match(await note.innerText(), /who can guide runs: Listed people; people removed: Rae\. Nothing was saved/);
    assert.equal(await interval.inputValue(), '120'); assert.ok(await t.page.getByRole('radio', {name: 'Listed people'}).isChecked());
    assert.equal(await t.page.getByRole('button', {name: 'Remove Rae'}).count(), 0); await t.page.getByRole('button', {name: 'Remove Kim'}).waitFor();
    assert.ok(await save.evaluate(el => el === document.activeElement), 'the focus left the Save button');
    await note.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'})); await noOverflow(t); await t.shot(`feed-conflict-${t.vpName}.png`);
    if (t.vpName === 'mobile') { await t.page.setViewportSize({width: 360, height: 800}); await note.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'})); await noOverflow(t); await t.shot('feed-conflict-360.png'); }
    await t.page.keyboard.press('Enter'); await t.page.getByText('Forge activity settings saved.').first().waitFor();
    assert.deepEqual(calls, [['save', {enabled: true, interval_seconds: 120, people: [{host: 'github.com', username: 'Kim'}]}]]); assert.equal(await note.count(), 0);
  }},
  {name: 'm792 a poll of the open card does not read the feed settings again', needs: ['cards'], fn: async t => {
    const {card, reads} = await mock(t); await t.open(); await t.openDrawer(card.title); await t.page.getByRole('tab', {name: /^Activity/}).click();
    const reason = t.page.locator('[data-info-pop]').filter({hasText: 'only accounts with write access can guide runs'}); await reason.waitFor({state: 'attached'});
    const n = reads.card + 2, end = Date.now() + 20000; while (reads.card < n && Date.now() < end) await t.page.waitForTimeout(100);
    assert.ok(reads.card >= n, 'no poll of the card'); await t.page.waitForTimeout(300);
    assert.equal(reads.settings, 1); assert.equal(await reason.count(), 1);
  }},
  {name: 'm792 viewer can read settings but cannot change polling or the allowlist', needs: ['cards'], fn: async t => {
    const {calls} = await mock(t, 'viewer');
    await openSettings(t, 'Forge activity');
    await t.page.locator('[data-forge-feed-settings] [data-role-need="operator"]').waitFor();
    for (const name of ['Accounts with write access', 'Listed people', 'Anyone']) assert(await t.page.getByRole('radio', {name}).isDisabled());
    assert(await t.page.getByRole('button', {name: 'Save forge activity'}).isDisabled());
    assert.deepEqual(calls, []);
  }},
  {name: 'm792 GitHub PRs are chosen from a loaded list rather than typed IDs', needs: ['cards'], fn: async t => {
    const {card, calls} = await mock(t);
    await t.open();
    await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name: /^Links/}).click();
    await t.page.getByRole('button', {name: 'Pull request', exact: true}).click();
    const pick = t.page.getByRole('combobox', {name: 'pull request', exact: true});
    await pick.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await pick.click();
    await pick.fill('999999');
    assert(await t.page.getByRole('button', {name: 'Link to this card'}).isDisabled());
    await pick.fill('Candidate');
    await t.page.getByRole('option', {name: /Candidate fix/}).waitFor();
    await pick.press('Enter');
    await t.page.getByRole('button', {name: 'Link to this card'}).click();
    await t.page.getByText('Linked pull request #42 to this card.', {exact: true}).waitFor();
    assert.deepEqual(calls, [['link', {forge: 'github', kind: 'merge_request', iid: 42}]]);
  }},
]);
