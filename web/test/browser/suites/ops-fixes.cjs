// UI review fixes for the Ops views (Sessions, Runs, Broadcast, Conversations). Every controller read is mocked with page.route, so
// the read-only pass writes nothing. OP numbers refer to the UI review findings (t_5b2775d8).
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'ops-fixes');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow} = H;

const now = () => new Date().toISOString();
const SESS = (P, id, goal, o = {}) => ({id, agent: 'worker', project: P, profile_id: 'general', goal, status: 'running', created_at: now(), updated_at: now(), ...o});
const USAGE = o => ({records: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0, cache_write_tokens: 0, cost: null, api_equivalent_cost: null, latency_ms: 0, ...o});

async function mockSessions(t, sessions, usage) {
  await fake(t.page).route(['GET /api/sessions'], r => json(r, sessions));
  await fake(t.page).route(['GET /api/usage'], r => json(r, usage));
  for (const s of sessions) for (const u of ['transcript', 'injections'])
    await fake(t.page).route(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], r => json(r, []), {url: `**/api/sessions/${s.id}/${u}`});
}

module.exports = suite('ops-fixes', [
  {name: 'ops sessions: rows name the project (OP-17), the count matches the rows (OP-19), one empty usage line (OP-18), row actions keep the goal readable on a phone (OP-22)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, name = (t.data.projects.find(p => p.id === P) || {}).name || P;
    const goal = 'Review scheduler hardening notes';
    await mockSessions(t, [SESS(P, 'ses-ops-1', goal), SESS(P, 'ses-ops-2', 'Second session'), SESS('prj-other-ops', 'ses-ops-3', 'Other project session')], USAGE());
    await t.open({view: 'sessions'});
    await t.page.locator('#sl-h').waitFor();
    await t.page.locator('select').filter({has: t.page.locator('option[value=all]')}).first().selectOption('all');
    const row = t.page.locator('[data-session-row="ses-ops-1"]'); await row.waitFor();
    const sub = await row.locator('.rowbtn .sub').first().innerText();
    assert.ok(sub.includes(name), `the row names the project: ${sub}`); assert.doesNotMatch(sub, /project [0-9a-f]{8}\b/);
    // OP-19: a project filter changes the count with the rows.
    assert.equal(await t.page.locator('[data-sessions-count]').innerText(), '3');
    await H.pick(t, 'Project filter', name);
    await t.page.waitForFunction(() => document.querySelector('[data-sessions-count]')?.textContent === '2');
    assert.equal(await t.page.locator('[data-session-row]').count(), 2);
    // OP-22: on a phone the actions sit under the goal, and Pin has the tone of Archive.
    assert.equal(await row.locator('.pin').isVisible(), false);
    await row.locator('summary').press('Enter');
    const m = await row.evaluate(r => { const title = r.querySelector('.title'), btn = r.querySelector('.rowbtn').getBoundingClientRect(), acts = r.querySelector('.acts').getBoundingClientRect();
      const pin = getComputedStyle(r.querySelector('.pin')).color, arch = getComputedStyle(r.querySelector('.acts .btn:not(.pin)')).color;
      return {titleW: title.clientWidth, below: acts.top >= btn.bottom - 1, pin, arch}; });
    assert.equal(m.pin, m.arch, 'Pin and Archive have different tones');
    if (t.vp.width < 560) { assert.ok(m.below, 'row actions stay beside the goal on a phone'); assert.ok(m.titleW >= 200, `the goal has only ${m.titleW}px on a phone`); }
    // OP-18: a session without usage says so once and shows no zero tiles.
    await row.locator('.rowbtn').click(); await t.page.locator('#us-h').waitFor();
    const usage = t.page.locator('section[aria-labelledby=us-h]');
    await usage.locator('[data-usage-empty]').waitFor();
    assert.equal(await usage.getByRole('group', {name: 'Usage of this session'}).count(), 0);
    assert.equal(((await t.page.locator('#st-panel').innerText()).match(/no usage/gi) ?? []).length, 1, 'the detail says "no usage" more than once');
    await noOverflow(t); await t.shot(`ops-sessions-${t.vpName}.png`);
  }},
  {name: 'ops session cost shows the currency (OP-3)', needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId;
    await mockSessions(t, [SESS(P, 'ses-ops-c', 'Costed session')], USAGE({records: 2, input_tokens: 1000, output_tokens: 200, cost: 0.0123, latency_ms: 900}));
    await t.open({view: 'sessions'}); await t.page.locator('[data-session-row="ses-ops-c"] .rowbtn').click();
    const tile = t.page.getByRole('group', {name: 'Usage of this session'}).locator('[data-tile=cost]'); await tile.waitFor();
    assert.match(await tile.innerText(), /\$0\.01\b/);
  }},
  {name: 'ops runs: a stalled run is marked stalled in the list and in the selected run (OP-4); broadcast names the signed-in sender and the project (OP-17, OP-21)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const P = t.data.projectId, name = (t.data.projects.find(p => p.id === P) || {}).name || P, at = new Date(Date.now() - 15 * 60e3).toISOString();
    const cardId = t.data.cards[0]?.id || 'card-ops-stalled';
    await fake(t.page).route(['GET /api/projects/{project}/stalled'], r => json(r, [{card_id: cardId, title: 'Stalled card', attempt_id: 'attempt-ops', last_seen: at, reason: 'stopped sending heartbeats'}]));
    await fake(t.page).route(['GET /api/runs'], r => json(r, [{id: 'run-ops-1', card_id: cardId, attempt_id: 'attempt-ops', worker: 'w1', state: 'active', terminal: null, failures: 0, last_heartbeat: at}]));
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'ada', name: 'ada', role: 'admin'}}));
    await t.open({view: 'sessions'}); await t.page.locator('#st-runs').click();
    await t.page.locator('#rn-h').waitFor();
    const scope = t.page.locator('section[aria-labelledby=rn-h] select'); await scope.selectOption('all');
    const mark = t.page.locator('section[aria-labelledby=rn-h] [data-stalled]'); await mark.waitFor();
    assert.match(await mark.innerText(), /stalled/);
    await t.page.locator('section[aria-labelledby=rn-h] .rowbtn').first().click();
    await t.page.locator('section[aria-labelledby=rl-h] [data-stalled]').waitFor();
    await noOverflow(t); await t.shot(`ops-runs-${t.vpName}.png`);
    await t.page.locator('#st-broadcast').click();
    assert.match(await t.page.locator('[data-broadcast-sender]').innerText(), /^ada\b/);
    assert.ok((await t.page.locator('section[aria-labelledby=bc-h]').innerText()).includes(`Project scope: ${name}.`));
  }},
  {name: 'ops conversations: copy has its spaces (OP-12) and the thread list refreshes without Refresh (OP-14)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    await fake(t.page).route(['GET /api/messages/hub'], r => json(r, {error: 'not found'}, 404));
    let threads = [];
    await fake(t.page).route(['GET /api/messages', 'GET /api/messages/threads'], r => json(r, new URL(r.request().url()).pathname.endsWith('/threads') ? threads : []), {url: /\/api\/messages(\/threads)?(\?.*)?$/});
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: [{name: 'reader', model: 'm', tool_allow: [], scope: 'global'}], global: {name: 'orchestrator', model: 'm', tool_allow: []}}), {url: /\/api\/agents\?project=/});
    await t.open({view: 'conversations'});
    const empty = t.page.locator('[data-cv-empty]'); await empty.waitFor();
    assert.match(await empty.innerText(), /yet\. Press New message/);
    threads = [{root_id: 7, channel: null, participants: ['reader'], last_at: now(), count: 3, unread_count: 1, subject: 'Polled thread'}];
    const th = t.page.locator('[data-thread="7"]'); await th.waitFor({timeout: 8000});
    assert.match(await th.innerText(), /3 messages · /);
    await t.shot(`ops-conversations-${t.vpName}.png`);
  }}
]);
