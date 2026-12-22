const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm778');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const PR = 'https://github.com/owner/repo/pull/12';
const CHECK = {name: 'Unit tests', url: 'https://github.com/owner/repo/actions/runs/1', status: 'running'};

module.exports = suite('m778', [
  {name: 'm778 live forge checklist and final result', viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true, fn: async t => {
    await t.page.addInitScript(() => {
      const fetch = window.fetch.bind(window), enc = new TextEncoder();
      window.fetch = (url, opts) => {
        if (!String(url).endsWith('/api/chat/stream')) return fetch(url, opts);
        const body = new ReadableStream({start(controller) {
          window.__forgeEvent = (name, data) => controller.enqueue(enc.encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`));
        }});
        return Promise.resolve(new Response(body, {headers: {'Content-Type': 'text/event-stream'}}));
      };
    });
    H.fakeChat(t);
    await H.chatOpen(t);
    await H.composer(t).fill('Wait for CI'); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => window.__forgeEvent);
    const emit = (name, data) => t.page.evaluate(([n, d]) => window.__forgeEvent(n, d), [name, data]);
    await emit('tool_call', {id: 'pr-wait', name: 'forge_wait', arguments: {pr: 12, for: 'checks'}});
    await emit('forge_wait', {id: 'pr-wait', pr: 12, url: PR, state: 'open', checks: {passed: 0, failed: 0, pending: 1, total: 1}, check_details: [CHECK]});
    const row = t.page.locator('[data-tool-call=forge_wait][data-family=forge]');
    await row.locator('summary').first().click();
    const live = row.locator('[data-forge-check=running]');
    await live.waitFor();
    assert.equal(await live.getByRole('link').getAttribute('href'), CHECK.url);
    await emit('tool_result', {id: 'pr-wait', name: 'forge_wait', output: JSON.stringify({
      pr: 12, url: PR, state: 'open', outcome: 'checks_failed',
      checks: [{...CHECK, status: 'failure', started_at: '2026-01-01T12:00:00Z', finished_at: '2026-01-01T12:00:05Z'}],
      failing_checks: [{name: CHECK.name, url: CHECK.url, log_tail: 'assertion failed'}],
    })});
    const final = row.locator('[data-forge-check=failure]');
    await final.waitFor();
    assert.match(await final.innerText(), /5 s/);
    await final.getByText('Log tail').click();
    assert.match(await final.innerText(), /assertion failed/);
  }},
  {name: 'm778 parked board card links to its PR and inspector names its wait', viewports: ['desktop'], needs: ['project', 'cards'], allowResourceErrors: true, fn: async t => {
    const id = t.data.cards.find(c => c.status !== 'archived').id;
    const wait = {pr: 12, url: PR, for: 'checks', checks: {passed: 3, total: 5, failed: 0, pending: 2}};
    const parked = c => ({...c, status: 'blocked', waiting_on_forge: wait});
    await fake(t.page).route(['GET /api/board'], async r => {
      const response = await r.fetch();
      const body = await response.json();
      return json(r, {...body, cards: body.cards.map(c => c.id === id ? parked(c) : c)});
    }, {url: /\/api\/board\?/});
    await fake(t.page).route(['GET /api/cards/{card}'], async r => json(r, parked(await (await r.fetch()).json())), {url: new RegExp(`/api/cards/${id}$`)});
    await t.open({view: 'board'});
    await t.page.getByRole('button', {name: 'Kanban', exact: true}).click();
    await t.revealColumn('blocked');
    const tile = t.page.locator(`[data-card="${id}"]`);
    const badge = tile.locator('..').locator('[data-forge-wait]');
    assert.equal(await badge.getAttribute('href'), PR);
    assert.match(await badge.innerText(), /Waiting on PR #12\s*·\s*3\/5 checks/);
    await tile.click();
    await t.page.getByText('Wait condition: checks.').waitFor();
  }},
]);
