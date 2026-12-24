// M7.33: the Stats view. GET /api/stats, /api/pricing (+ lookup, PUT and DELETE overrides, POST refresh), /api/providers and /api/projects
// are mocked with page.route, so the read-only pass writes nothing (PUT/DELETE/POST are answered by the mock before the harness guard).
// The fixture is realistic: 30 UTC days with weekend gaps, 3 models (one unpriced), 2 projects plus unassigned work, a mixed-cost day and
// an all-unpriced day. The live test only reads: on a controller without /api/stats it checks the honest 404 state.
const {suite, assert, BASE, blockWrites} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm733');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;
const {noOverflow, pick} = H;

const DAY = 86400e3;
const iso = d => new Date(d).toISOString();
const ymd = d => iso(d).slice(0, 10);
const INFRA = {id: 'proj-infra', name: 'Infra scripts'};
const PROVIDERS = [
  {id: 'anthropic', name: 'Anthropic', kind: 'anthropic', protocol: 'anthropic', enabled: true, models: ['claude-sonnet-4-5', 'claude-haiku-4-5']},
  {id: 'openrouter', name: 'OpenRouter', kind: 'openai', protocol: 'openai', enabled: true, models: ['qwen/qwen3-coder']},
  {id: 'halogen', name: 'Halogen', kind: 'openai', protocol: 'openai', enabled: true, models: ['halogen-v2-abliterated', 'capability:web_search']}
];

// 30 UTC days ending today. Saturdays and Sundays are empty; the first weekday from day 10 on is all unpriced (cost null); every 4th day has 2 unpriced requests.
function fixture(pid, pname) {
  const today = Date.parse(ymd(Date.now()) + 'T00:00:00Z'), start = today - 29 * DAY;
  const series = [], heatmap = [], byModel = {s: [], q: [], h: []};
  let tot = {requests: 0, errors: 0, input: 0, output: 0, reasoning: 0, cache_read: 0, cache_write: 0, unpriced: 0, cost: 0};
  // The all-unpriced day is the first weekday from day 10 on, so the fixture has one whatever day of the week the test runs.
  let unpricedDay = 10; while ([0, 6].includes(new Date(start + unpricedDay * DAY).getUTCDay())) unpricedDay++;
  for (let i = 0; i < 30; i++) {
    const t = start + i * DAY, wd = new Date(t).getUTCDay(), empty = wd === 0 || wd === 6;
    const requests = empty ? 0 : 5 + (i * 3) % 11, errors = !empty && i % 9 === 0 ? 1 : 0;
    const allUnpriced = i === unpricedDay, unpriced = empty ? 0 : allUnpriced ? requests : i % 4 === 0 ? 2 : 0;
    const cost = empty ? 0 : allUnpriced ? null : +(requests * 0.031).toFixed(4);
    const p = {t: iso(t), requests, errors, input: requests * 1200, output: requests * 400, reasoning: requests * 50, cache_read: requests * 3000, cache_write: requests * 200, cost, unpriced, api_equivalent_cost: null};
    series.push(p);
    for (const k of Object.keys(tot)) if (k !== 'unpriced' && k !== 'cost') tot[k] += p[k];
    tot.unpriced += unpriced; tot.cost += cost ?? 0;
    if (requests) heatmap.push({date: ymd(t), requests, tokens: p.input + p.output + p.cache_read + p.cache_write, cost, api_equivalent_cost: null});
    const tk = p.input + p.output + p.cache_read + p.cache_write;
    byModel.s.push({t: p.t, cost: cost === null ? null : +(cost * 0.7).toFixed(4), tokens: Math.round(tk * 0.6), api_equivalent_cost: null});
    byModel.q.push({t: p.t, cost: cost === null ? null : +(cost * 0.3).toFixed(4), tokens: Math.round(tk * 0.3), api_equivalent_cost: null});
    byModel.h.push({t: p.t, cost: null, tokens: Math.round(tk * 0.1), api_equivalent_cost: null});
  }
  const total = +tot.cost.toFixed(4);
  return {
    range: {from: iso(start), to: iso(today + DAY), bucket: 'day'},
    totals: {requests: tot.requests, errors: tot.errors, error_rate: tot.errors / tot.requests, sessions: 14, cards: 9, active_days: heatmap.length, input: tot.input, output: tot.output, reasoning: tot.reasoning,
      cache_read: tot.cache_read, cache_write: tot.cache_write, cache_hit_rate: 0.6122, cache_savings: 1.874, api_equivalent_cost: null,
      cost: {input: +(total * 0.3).toFixed(4), output: +(total * 0.55).toFixed(4), cache_read: +(total * 0.1).toFixed(4), cache_write: +(total * 0.05).toFixed(4), reasoning: null, total},
      priced_requests: tot.requests - tot.unpriced, unpriced_requests: tot.unpriced, tool_calls: 412, tool_errors: 7, avg_latency_ms: 2310, avg_ttft_ms: null, output_tps: 41.3},
    series,
    series_by_model: [{model: 'Claude Sonnet 4.5', points: byModel.s}, {model: 'Qwen3 Coder', points: byModel.q}, {model: 'other', points: byModel.h}],
    by_model: [
      {provider_id: 'anthropic', provider_name: 'Anthropic', model_id: 'claude-sonnet-4-5', label: 'Claude Sonnet 4.5', requests: Math.round(tot.requests * 0.6), errors: 2, input: Math.round(tot.input * 0.6), output: Math.round(tot.output * 0.6), reasoning: 0, cache_read: Math.round(tot.cache_read * 0.6), cache_write: Math.round(tot.cache_write * 0.6),
        cost: {input: 0.9, output: 1.6, cache_read: 0.2, cache_write: 0.1, reasoning: null, total: +(total * 0.7).toFixed(4)}, priced: true, price_source: 'models.dev:anthropic/claude-sonnet-4-5', avg_latency_ms: 2600, avg_ttft_ms: 820, output_tps: 48.2},
      {provider_id: 'openrouter', provider_name: 'OpenRouter', model_id: 'qwen/qwen3-coder', label: 'Qwen3 Coder', requests: Math.round(tot.requests * 0.3), errors: 1, input: Math.round(tot.input * 0.3), output: Math.round(tot.output * 0.3), reasoning: tot.reasoning, cache_read: Math.round(tot.cache_read * 0.3), cache_write: 0,
        cost: {input: 0.3, output: 0.6, cache_read: 0.05, cache_write: null, reasoning: 0.01, total: +(total * 0.3).toFixed(4)}, priced: true, price_source: 'override', avg_latency_ms: 1900, avg_ttft_ms: null, output_tps: 35.7},
      {provider_id: 'halogen', provider_name: 'Halogen', model_id: 'halogen-v2-abliterated', label: 'halogen-v2-abliterated', requests: tot.unpriced, errors: 0, input: Math.round(tot.input * 0.1), output: Math.round(tot.output * 0.1), reasoning: 0, cache_read: Math.round(tot.cache_read * 0.1), cache_write: 0,
        cost: {input: null, output: null, cache_read: null, cache_write: null, reasoning: null, total: null}, priced: false, price_source: 'unknown', avg_latency_ms: null, avg_ttft_ms: null, output_tps: null}
    ].map(row => ({...row, api_equivalent_cost: null})),
    by_provider: [{provider_id: 'anthropic', name: 'Anthropic', requests: 140, tokens: 600000, cost: +(total * 0.7).toFixed(4), priced_share: 1}, {provider_id: 'openrouter', name: 'OpenRouter', requests: 70, tokens: 300000, cost: +(total * 0.3).toFixed(4), priced_share: 1}, {provider_id: 'halogen', name: 'Halogen', requests: tot.unpriced, tokens: 90000, cost: null, priced_share: 0}].map(row => ({...row, api_equivalent_cost: null})),
    by_project: [{project_id: pid, name: pname, requests: 150, tokens: 700000, cost: +(total * 0.8).toFixed(4), cards: 6, sessions: 9}, {project_id: INFRA.id, name: INFRA.name, requests: 60, tokens: 220000, cost: +(total * 0.2).toFixed(4), cards: 3, sessions: 4}, {project_id: null, name: null, requests: 24, tokens: 70000, cost: null, cards: 0, sessions: 1}].map(row => ({...row, api_equivalent_cost: null})),
    by_kind: [{kind: 'chat', requests: 120, tokens: 500000, cost: +(total * 0.5).toFixed(4)}, {kind: 'card', requests: 100, tokens: 450000, cost: +(total * 0.45).toFixed(4)}, {kind: 'schedule', requests: 14, tokens: 40000, cost: null}].map(row => ({...row, api_equivalent_cost: null})),
    by_agent: [{agent: 'orchestrator', requests: 120, tokens: 500000, cost: +(total * 0.5).toFixed(4)}, {agent: 'reviewer', requests: 114, tokens: 490000, cost: +(total * 0.5).toFixed(4)}].map(row => ({...row, api_equivalent_cost: null})),
    tools: [{tool: 'read', calls: 220, errors: 1}, {tool: 'shell', calls: 140, errors: 6}, {tool: 'edit', calls: 52, errors: 0}],
    heatmap, pricing: {source: 'models.dev', fetched_at: iso(Date.now() - 3600e3), last_error: null, models_known: 2143}
  };
}

// Stateful mocks. st.urls: every /api/stats query; st.puts / st.dels: override writes.
function mock(t, {stats, pricing = true, auth = null} = {}) {
  const pid = t.data.projectId, pname = (t.data.projects.find(p => p.id === pid) || {}).name || pid;
  const st = {urls: [], puts: [], dels: [], refresh: 0, lookups: [], fx: fixture(pid, pname), overrides: [{provider_id: 'openrouter', model_id: 'qwen/qwen3-coder', input: 0.2, output: 0.8, cache_read: 0.02, cache_write: null, reasoning: null, free: false}]};
  fake(t.page).route(['GET /api/stats'], r => { st.urls.push(r.request().url()); return stats === 404 ? json(r, {error: 'not found'}, 404) : json(r, stats ?? st.fx); });
  fake(t.page).route(['GET /api/projects'], r => (r.request().method() === 'GET' ? json(r, [...t.data.projects, {...INFRA, created_at: '2026-11-01T10:00:00Z'}]) : r.continue()));
  fake(t.page).route(['GET /api/providers'], r => json(r, PROVIDERS));
  if (auth) fake(t.page).route(['GET /api/auth/state'], r => json(r, auth));
  if (pricing) {
    fake(t.page).route(['GET /api/pricing'], r => json(r, {fetched_at: st.fx.pricing.fetched_at, last_error: null, providers_known: 87, models_known: 2143, overrides: st.overrides}));
    fake(t.page).route(['GET /api/pricing/lookup'], r => {
      const u = new URL(r.request().url()), p = u.searchParams.get('provider'), m = u.searchParams.get('model'); st.lookups.push(`${p}/${m}`);
      const o = st.overrides.find(x => x.provider_id === p && x.model_id === m);
      if (o) return json(r, {price: {...o}, source: 'override', priced: true});
      if (p === 'anthropic') return json(r, {price: {input: 3, output: 15, cache_read: 0.3, cache_write: 3.75, reasoning: null, free: false}, source: `models.dev:${p}/${m}`, priced: true});
      return json(r, {price: null, source: 'unknown', priced: false});
    }, {url: /\/api\/pricing\/lookup\?/});
    fake(t.page).route(['DELETE /api/pricing/overrides', 'PUT /api/pricing/overrides'], r => {
      const req = r.request(), u = new URL(req.url());
      if (req.method() === 'PUT') { const b = JSON.parse(req.postData()); st.puts.push(b); st.overrides = [...st.overrides.filter(o => !(o.provider_id === b.provider_id && o.model_id === b.model_id)), {cache_read: null, cache_write: null, reasoning: null, free: false, ...b}]; return json(r, b); }
      if (req.method() === 'DELETE') { const k = [u.searchParams.get('provider'), u.searchParams.get('model')]; st.dels.push(k.join('/')); st.overrides = st.overrides.filter(o => !(o.provider_id === k[0] && o.model_id === k[1])); return json(r, {deleted: true}); }
      return r.continue();
    });
    fake(t.page).route(['POST /api/pricing/refresh'], r => { st.refresh++; return json(r, {queued: true}, 202); });
  } else fake(t.page).route(['GET /api/pricing'], r => json(r, {error: 'not found'}, 404));
  return st;
}
const open = async (t, query = '') => { await t.open({query: query ? '&' + query : ''}); await t.go('stats'); await t.page.locator('[data-stats]').waitFor(); };
const ready = t => t.page.locator('[data-stats-summary]').waitFor({timeout: 10000});
const last = st => new URL(st.urls[st.urls.length - 1]).searchParams;
const waitQuery = async (t, st, fn, what) => { for (let i = 0; i < 40; i++) { if (st.urls.length && fn(last(st))) return last(st); await t.page.waitForTimeout(100); } assert.fail(`request query never matched: ${what}; last ${st.urls[st.urls.length - 1]}`); };
const tile = (t, k) => t.page.locator(`[data-tile=${k}]`);
// 2.04: on a phone the advanced filters are behind a disclosure. Open it when it is there and closed.
const moreFilters = t => t.page.locator('[data-stats-more]');
const showFilters = async t => { const b = moreFilters(t); if (await b.count() && await b.getAttribute('aria-expanded') === 'false') await b.click(); };

module.exports = suite('m733', [
  {name: '5.14 stats: a delayed project change never relabels the previous totals', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    const gate = Promise.withResolvers();
    await fake(t.page).route(['GET /api/stats'], async r => {
      await gate.promise;
      return json(r, {...st.fx, totals: {...st.fx.totals, requests: 73}});
    });
    try {
      const pending = t.page.waitForRequest(r => new URL(r.url()).searchParams.get('project') === INFRA.id && new URL(r.url()).pathname === '/api/stats');
      await t.page.locator(`[data-project-filter="${INFRA.id}"]`).click(); await pending;
      assert.match(await t.page.locator('[data-stats-scope]').innerText(), /Infra scripts/);
      await t.shot(`scope-pending-${t.vpName}.png`);
      assert.equal(await tile(t, 'requests').count(), 0, 'previous request total under new project');
      assert.doesNotMatch(await t.page.locator('[data-stats-scope]').innerText(), /read /);
      assert.ok(await t.page.locator('[data-stats-loading]').isVisible());
    } finally { gate.resolve(); }
    await ready(t); assert.equal(await tile(t, 'requests').locator('[data-value]').innerText(), '73');
    assert.match(await tile(t, 'cost').innerText(), /unpriced requests not included/);
  }},
  {name: '5.14 stats: tap a day to inspect, then explicitly filter', viewports: ['mobile'], needs: ['project'], fn: async t => {
    const ctx = await t.browser.newContext({viewport: t.vp, hasTouch: true, isMobile: true});
    await blockWrites(ctx, t.writes);
    try {
      const page = await ctx.newPage(), st = mock({...t, page});
      page.on('pageerror', e => t.errors.push(e.message));
      await page.goto(`${BASE}?project=${encodeURIComponent(t.data.projectId)}&view=stats`);
      const row = st.fx.heatmap.find(r => r.cost === null);
      const day = page.locator(`[data-heatmap] [data-date="${row.date}"]`); await day.waitFor();
      const before = st.urls.length; await day.tap();
      assert.equal(new URL(page.url()).searchParams.get('range'), null, 'tap applied a filter');
      assert.equal(st.urls.length, before);
      assert.match(await page.locator('[data-day-inspect]').innerText(), /unknown/);
      const rect = await day.boundingBox(); assert.ok(rect.width >= 40 && rect.height >= 40);
      if (process.env.SHOT_DIR) {
        require('node:fs').mkdirSync(process.env.SHOT_DIR, {recursive: true});
        await page.locator('[data-day-inspect]').scrollIntoViewIfNeeded();
        await page.screenshot({path: require('node:path').join(process.env.SHOT_DIR, 'day-inspect-touch.png')});
      }
      await page.getByRole('button', {name: 'Filter to this day'}).tap();
      await waitQuery({page}, st, p => p.get('from') === `${row.date}T00:00:00.000Z`, 'touch day');
    } finally { await ctx.close(); }
  }},
  {name: '5.14 stats: a late project response cannot replace the current project error', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    const gate = Promise.withResolvers(), pending = Promise.withResolvers();
    await fake(t.page).route(['GET /api/stats'], async r => {
      if (new URL(r.request().url()).searchParams.get('project') !== INFRA.id)
        return json(r, {error: 'Statistics unavailable'}, 500);
      pending.resolve(); await gate.promise; return json(r, st.fx);
    });
    try {
      await pick(t, 'Project', /Infra scripts/); await pending.promise;
      await t.page.locator('[data-this-project]').click();
      await t.page.locator('[data-stats-error]').waitFor();
      const late = t.page.waitForResponse(r => new URL(r.url()).pathname === '/api/stats' && new URL(r.url()).searchParams.get('project') === INFRA.id);
      gate.resolve(); await (await late).finished();
      await t.page.evaluate(() => new Promise(requestAnimationFrame));
      assert.match(await t.page.locator('[data-stats-error]').innerText(), /Statistics unavailable/);
      assert.equal(await tile(t, 'requests').count(), 0);
    } finally { gate.resolve(); }
  }},
  {name: 'Panel polish: a Stats poll keeps the current summary and refresh control stable', viewports: ['mobile'], needs: ['project'], fn: async t => {
    await t.page.clock.install();
    const st = mock(t);
    await open(t); await ready(t);
    let release;
    const pending = new Promise(resolve => { release = resolve; });
    await fake(t.page).route(['GET /api/stats'], async r => { await pending; return json(r, st.fx); });
    const request = t.page.waitForRequest(r => new URL(r.url()).pathname === '/api/stats', {timeout: 3500});
    await t.page.clock.fastForward(60000);
    await request;
    try {
      assert.equal(await t.page.locator('[data-stats-refresh]').innerText(), 'Refresh');
      assert.ok(await t.page.locator('[data-stats-summary]').isVisible());
      assert.equal(await t.page.locator('[data-skeleton]').count(), 0);
    } finally { release(); }
  }},
  {name: 'm733 subscription usage shows an API-equivalent estimate separately from cost', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t), {totals, by_model, by_provider, by_project, by_kind, by_agent, series, series_by_model, heatmap} = st.fx;
    totals.api_equivalent_cost = 4.5;
    Object.assign(by_model[2], {provider_id: 'codex', provider_name: 'Codex', model_id: 'gpt-5.4', label: 'GPT-5.4', api_equivalent_cost: 4.5});
    Object.assign(by_provider[2], {provider_id: 'codex', name: 'Codex', api_equivalent_cost: 4.5});
    by_model.push({...by_model[2], model_id: 'free-override', label: 'Free override', api_equivalent_cost: 0});
    for (const row of [by_project[0], by_kind[0], by_agent[0]]) Object.assign(row, {api_equivalent_cost: 4.5, cost: null});
    const i = series.findIndex(row => row.requests && row.cost === null), date = ymd(Date.parse(series[i].t));
    series[i].api_equivalent_cost = 4.5;
    series_by_model[2].points[i].api_equivalent_cost = 4.5;
    heatmap.find(row => row.date === date).api_equivalent_cost = 4.5;
    await open(t); await ready(t);
    const cost = tile(t, 'cost');
    const estimate = /API-equivalent estimate[\s:]*\$4\.50\s*\(not charged\)/i;
    assert.match(await cost.innerText(), estimate);
    assert.equal(await cost.locator('[data-value]').innerText(), `$${totals.cost.total.toFixed(2)}`);
    assert.match(await cost.locator('[data-unpriced]').innerText(), /unpriced requests not included/);
    for (const [table, id] of [['model', 'codex/gpt-5.4'], ['provider', 'codex'], ['project', t.data.projectId], ['kind', 'chat'], ['agent', 'orchestrator']]) {
      const cell = t.page.locator(`[data-stats-table="${table}"] [data-row="${id}"] td[data-label="Cost"]`);
      const text = await cell.innerText();
      assert.match(text, /unknown/); assert.match(text, estimate);
    }
    const models = t.page.locator('[data-stats-table="model"]');
    assert.match(await models.locator('[data-row="codex/free-override"]').innerText(), /API-equivalent estimate[\s:]*\$0\.00/i);
    assert.doesNotMatch(await models.locator('[data-row="anthropic/claude-sonnet-4-5"]').innerText(), /API-equivalent/i);
    assert.doesNotMatch(await t.page.locator('[data-stats-table="provider"] [data-row="anthropic"]').innerText(), /API-equivalent/i);
    await t.page.locator('[data-usage-mode]').getByRole('button', {name: 'Cost'}).click();
    for (const id of ['usage', 'bymodel']) {
      const chart = t.page.locator(`[data-stats-chart="${id}"]`), plot = chart.locator('[data-chart-plot]');
      await plot.press('Home');
      for (let n = 0; n < i; n++) await plot.press('ArrowRight');
      assert.match(await chart.locator('[data-chart-tip]').innerText(), estimate);
      await chart.locator('[data-chart-table] summary').click();
      const cell = chart.locator('[data-chart-table] tbody tr').nth(i).locator(id === 'usage' ? '[data-label="Known cost"]' : '[data-label="other"]');
      const text = await cell.innerText();
      assert.match(text, /unknown/); assert.match(text, estimate);
    }
    const hm = t.page.locator('[data-heatmap]');
    const day = hm.locator(`[data-date="${date}"]`);
    await day.focus();
    assert.match(await day.getAttribute('aria-label'), estimate);
    assert.match(await hm.locator('[data-day-inspect]').innerText(), estimate);
    await hm.locator('[data-chart-table] summary').click();
    assert.match(await hm.locator('[data-chart-table] tbody').innerText(), estimate);
    await cost.scrollIntoViewIfNeeded(); await noOverflow(t); await t.shot(`estimate-stats-${t.vpName}.png`);
  }},
  {name: 'm733 provider capability spend appears separately from models', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t);
    st.fx.by_capability = [
      {provider_id:'openrouter', provider_name:'OpenRouter', capability:'image_generate', requests:4, errors:0, unpriced_requests:0, cost:0.25},
      {provider_id:'halogen', provider_name:'Halogen', capability:'web_search', requests:1, errors:0, unpriced_requests:1, cost:null}
    ];
    await open(t); await ready(t);
    const rows = t.page.locator('[data-stats-capabilities]');
    assert.match(await rows.locator('tr[data-row="openrouter/image_generate"]').innerText(), /OpenRouter · Image generation[\s\S]*\$0\.25/);
    const unknown = rows.locator('tr[data-row="halogen/web_search"]');
    assert.match(await unknown.innerText(), /Halogen · Web search[\s\S]*unknown/);
    assert.doesNotMatch(await t.page.locator('[data-stats-models]').innerText(), /Image generation|Web search/);
    await unknown.getByRole('button', {name:'Set price'}).click();
    await t.page.locator('[data-override-form] [data-price="per_call"]').fill('0.15');
    await t.page.locator('[data-override-save]').click();
    await t.page.locator('[data-override-form]').waitFor({state: 'detached'}); // The save reads the stored overrides first.
    assert.deepEqual(st.puts.at(-1), {provider_id:'halogen', model_id:'capability:web_search', input:0, output:0, per_call:0.15});
    await noOverflow(t);
  }},
  {name: 'm733 filters: presets, kind, bucket, project, provider and model change the /api/stats query; the address keeps them across a reload', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    let q = last(st); assert.equal(q.get('project'), 'all', 'the default is all projects, not the open one'); assert.equal(q.get('range'), null);
    const span = Date.parse(q.get('to')) - Date.parse(q.get('from')); assert.ok(Math.abs(span - 7 * DAY) < 5000, 'default range is 7d: ' + span);
    assert.equal(await t.page.locator('[data-preset="7d"]').getAttribute('aria-pressed'), 'true');
    await t.page.locator('[data-preset="30d"]').click(); q = await waitQuery(t, st, p => Math.abs(Date.parse(p.get('to')) - Date.parse(p.get('from')) - 30 * DAY) < 5000, '30d');
    await t.page.locator('[data-preset="all"]').click(); q = await waitQuery(t, st, p => p.get('range') === 'all', 'range=all'); assert.equal(q.get('from'), null); assert.equal(q.get('to'), null);
    await t.page.locator('[data-stats-kind]').getByRole('button', {name: 'Chat'}).click(); await waitQuery(t, st, p => p.get('kind') === 'chat', 'kind=chat');
    await t.page.locator('[data-stats-bucket]').getByRole('button', {name: 'Week'}).click(); await waitQuery(t, st, p => p.get('bucket') === 'week', 'bucket=week');
    await pick(t, 'Project', /Infra scripts/); await waitQuery(t, st, p => p.get('project') === INFRA.id, 'project=infra');
    await t.page.locator('[data-this-project]').click(); await waitQuery(t, st, p => p.get('project') === t.data.projectId, 'This project');
    await pick(t, 'Provider', /^Anthropic/); await waitQuery(t, st, p => p.get('provider') === 'anthropic', 'provider');
    await pick(t, 'Model', /Claude Sonnet 4\.5/); const raw = st.urls[st.urls.length - 1]; await waitQuery(t, st, p => p.get('model') === 'claude-sonnet-4-5', 'model');
    // Model ids with a slash are percent-encoded.
    await t.page.locator('[data-stats-models] [data-set-price]').count();
    const s = new URLSearchParams(await t.page.evaluate(() => location.search));
    assert.equal(s.get('view'), 'stats'); assert.equal(s.get('range'), 'all'); assert.equal(s.get('kind'), 'chat'); assert.equal(s.get('bucket'), 'week'); assert.equal(s.get('sproject'), t.data.projectId); assert.equal(s.get('provider'), 'anthropic'); assert.equal(s.get('model'), 'claude-sonnet-4-5');
    const before = st.urls.length; await t.page.reload(); await t.page.locator('[data-stats]').waitFor(); await ready(t);
    q = await waitQuery(t, st, () => st.urls.length > before, 'after reload');
    assert.deepEqual([q.get('range'), q.get('kind'), q.get('bucket'), q.get('project'), q.get('provider'), q.get('model')], ['all', 'chat', 'week', t.data.projectId, 'anthropic', 'claude-sonnet-4-5']);
    assert.equal(await t.page.locator('[data-preset="all"]').getAttribute('aria-pressed'), 'true');
    assert.ok(raw.includes('/api/stats?'), raw);
    // Leaving the view removes the stats keys from the address.
    await t.go('board'); const s2 = new URLSearchParams(await t.page.evaluate(() => location.search)); assert.equal(s2.get('kind'), null); assert.equal(s2.get('range'), null);
  }},
  {name: 'm733 custom range: dates are validated (from after to disables Apply and says why); a valid range sends UTC day bounds; a heatmap day narrows to that day', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    await t.page.locator('[data-preset="custom"]').click(); const f = t.page.locator('[data-custom-from]'), to = t.page.locator('[data-custom-to]'), apply = t.page.locator('[data-custom-apply]');
    assert.ok(await apply.isDisabled(), 'Apply is enabled without dates'); assert.match(await t.page.locator('[data-stats-custom] [data-problem]').innerText(), /Choose both dates/);
    await f.fill('2026-11-20'); await to.fill('2026-11-10'); assert.ok(await apply.isDisabled()); assert.match(await t.page.locator('[data-stats-custom] [data-problem]').innerText(), /start date is after the end date/);
    const n = st.urls.length; await to.press('Enter'); await t.page.waitForTimeout(300); assert.equal(st.urls.length, n, 'an invalid range was requested');
    await to.fill('2026-11-25'); assert.ok(await apply.isEnabled()); await apply.click();
    let q = await waitQuery(t, st, p => p.get('from') === '2026-11-20T00:00:00.000Z', 'custom from'); assert.equal(q.get('to'), '2026-11-25T23:59:59.999Z', 'the end day is included');
    const s = new URLSearchParams(await t.page.evaluate(() => location.search)); assert.deepEqual([s.get('range'), s.get('from'), s.get('to')], ['custom', '2026-11-20', '2026-11-25']);
    const day = st.fx.heatmap[3].date; await t.page.locator(`[data-heatmap] [data-date="${day}"]`).click();
    await t.page.getByRole('button', {name: 'Filter to this day'}).click();
    q = await waitQuery(t, st, p => p.get('from') === `${day}T00:00:00.000Z`, 'heatmap day'); assert.equal(Date.parse(q.get('to')) - Date.parse(q.get('from')), DAY - 1);
  }},
  {name: 'm733 tiles: cost is the known subtotal with the unpriced count in warning tone; unknown values say unknown, never 0; the cost note names the price source', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t); const T = st.fx.totals;
    const c = tile(t, 'cost'); assert.match(await c.locator('[data-value]').innerText(), /^\$\d/);
    assert.match(await c.locator('[data-unpriced]').innerText(), new RegExp(`${T.unpriced_requests} unpriced requests not included`));
    assert.equal(await c.locator('[data-unpriced]').getAttribute('data-tone'), 'warn');
    assert.match(await c.innerText(), /reasoning/i, 'the class split is shown'); assert.doesNotMatch(await c.innerText(), /reasoning \$0\.00/, 'a null reasoning cost became $0');
    assert.match(await t.page.locator('[data-cost-note]').textContent(), /models\.dev[\s\S]*2,143 models known[\s\S]*unpriced/);
    assert.match(await tile(t, 'speed').innerText(), /TTFT unknown/); assert.match(await tile(t, 'speed').innerText(), /41\.3 tok\/s/); assert.match(await tile(t, 'speed').innerText(), /2\.3 s/);
    assert.match(await tile(t, 'requests').innerText(), new RegExp(`${T.requests}[\\s\\S]*${T.errors} errors`));
    assert.match(await tile(t, 'cache').innerText(), /61\.2%[\s\S]*saved \$1\.87/); assert.match(await tile(t, 'tools').innerText(), /412[\s\S]*7 errors/);
    assert.match(await tile(t, 'activity').innerText(), /14[\s\S]*9 cards[\s\S]*active days/);
    // The unpriced model's row: cost and speed unknown, price badge unknown, Set price offered.
    const row = t.page.locator('[data-stats-models] tr[data-row="halogen/halogen-v2-abliterated"]');
    assert.match(await row.innerText(), /unknown/); assert.equal(await row.locator('[data-source]').innerText(), 'unknown'); assert.equal(await row.locator('[data-set-price]').count(), 1);
    assert.equal(await t.page.locator('[data-stats-models] [data-set-price]').count(), 1, 'Set price only on unpriced models');
    assert.equal(await t.page.locator('[data-stats-models] tr[data-row="anthropic/claude-sonnet-4-5"] [data-source]').getAttribute('title'), 'models.dev:anthropic/claude-sonnet-4-5');
    await noOverflow(t); await t.shot(`m733-tiles-${t.vpName}.png`);
  }},
  {name: 'm733 charts: usage, cost by model and the calendar draw with data tables; the cost toggle marks partial and unknown buckets; tooltips on hover and focus', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    const u = t.page.locator('[data-stats-chart=usage]'); await u.waitFor();
    assert.equal(await u.locator('rect[data-series=input]').count(), st.fx.series.filter(s => s.requests).length, 'one input bar per non-empty bucket');
    for (const k of ['output', 'cache_read', 'cache_write']) assert.ok(await u.locator(`rect[data-series=${k}]`).count() > 0, k);
    await u.locator('[data-chart-table] summary').click(); const rows = u.locator('[data-chart-table] tbody tr'); assert.equal(await rows.count(), 30);
    assert.match(await u.locator('[data-chart-table] thead').innerText(), /Bucket \(UTC\)[\s\S]*Input[\s\S]*Output[\s\S]*Cache read[\s\S]*Cache write[\s\S]*Total/);
    // Hover shows a tooltip for that bucket.
    const box = await u.locator('[data-chart-plot]').boundingBox(); await t.page.mouse.move(box.x + box.width - 20, box.y + box.height / 2);
    const tip = u.locator('[data-chart-tip]'); await tip.waitFor(); assert.match(await tip.innerText(), /Input[\s\S]*Total/);
    // Cost mode: partial and unknown marks, with a legend.
    await t.page.locator('[data-usage-mode]').getByRole('button', {name: 'Cost'}).click();
    const fx = st.fx.series; assert.equal(await u.locator('[data-mark=unknown]').count(), fx.filter(s => s.cost === null && s.requests).length);
    assert.equal(await u.locator('[data-mark=partial]').count(), fx.filter(s => s.cost !== null && s.unpriced).length);
    assert.match(await u.locator('.oui-legend').innerText(), /some requests unpriced[\s\S]*cost unknown/);
    const tbl = await u.locator('[data-chart-table]').innerText(); assert.match(tbl, /unknown/); assert.match(tbl, /cost unknown: \d+ unpriced requests/); assert.match(tbl, /known subtotal; 2 unpriced requests not included/);
    const m = t.page.locator('[data-stats-chart=bymodel]'); assert.equal(await m.locator('path[fill-opacity]').count(), 3); assert.match(await m.locator('.oui-legend').innerText(), /Claude Sonnet 4\.5[\s\S]*Qwen3 Coder[\s\S]*other/);
    await m.locator('[data-chart-table] summary').click(); assert.equal(await m.locator('[data-chart-table] tbody tr').count(), 30);
    // Calendar: empty days are 0 (level 0), not missing; hover shows a tooltip.
    const hm = t.page.locator('[data-heatmap]'); assert.equal(await hm.locator('.hm-grid .hm-cell').count(), 30);
    assert.equal(await hm.locator('.hm-grid .hm-cell[data-level="0"]').count(), 30 - st.fx.heatmap.length);
    const d = st.fx.heatmap[st.fx.heatmap.length - 1]; await hm.locator(`[data-date="${d.date}"]`).hover(); const ht = hm.locator('[data-heatmap-tip]'); await ht.waitFor();
    assert.match(await ht.innerText(), new RegExp(`${d.requests} requests`)); assert.match(await hm.locator('.hm-legend').innerText(), /Less[\s\S]*More[\s\S]*30 days, UTC/);
    await t.page.locator('[data-heat-metric]').getByRole('button', {name: 'Tokens'}).click(); assert.equal(await hm.getAttribute('data-metric'), 'tokens');
    await noOverflow(t); await t.page.locator('[data-stats-usage]').scrollIntoViewIfNeeded(); await t.shot(`m733-charts-${t.vpName}.png`);
    await hm.scrollIntoViewIfNeeded(); await t.shot(`m733-heatmap-${t.vpName}.png`);
  }},
  {name: 'm733 tables: headers sort (unknown last in both directions, aria-sort); a project row filters the page; Unassigned is not a filter', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    const tb = t.page.locator('[data-stats-table=model]'), order = () => tb.locator('tbody tr').evaluateAll(l => l.map(r => r.dataset.row));
    assert.deepEqual(await order(), ['anthropic/claude-sonnet-4-5', 'openrouter/qwen/qwen3-coder', 'halogen/halogen-v2-abliterated'], 'cost descending, unknown last');
    assert.equal(await tb.locator('th[aria-sort]').getAttribute('aria-sort'), 'descending');
    await tb.locator('[data-sort-key=costTotal]').click(); assert.deepEqual((await order())[2], 'halogen/halogen-v2-abliterated', 'unknown stays last ascending');
    assert.equal(await tb.locator('th[aria-sort]').getAttribute('aria-sort'), 'ascending');
    await tb.locator('[data-sort-key=requests]').click(); assert.equal((await order())[0], 'anthropic/claude-sonnet-4-5');
    const tools = t.page.locator('[data-stats-table=tools]'); await tools.locator('[data-sort-key=rate]').click();
    assert.equal(await tools.locator('tbody tr').first().getAttribute('data-row'), 'shell', 'highest error rate first');
    const pt = t.page.locator('[data-stats-table=project]'); assert.match(await pt.innerText(), /Unassigned/); assert.equal(await pt.locator('tr', {hasText: 'Unassigned'}).locator('button').count(), 0);
    await pt.locator(`[data-project-filter="${INFRA.id}"]`).click(); await waitQuery(t, st, p => p.get('project') === INFRA.id, 'project row');
    assert.match(await t.page.locator('[data-stats-scope]').innerText(), /Infra scripts/);
    await noOverflow(t); await t.page.locator('[data-stats-models]').scrollIntoViewIfNeeded(); await t.shot(`m733-tables-${t.vpName}.png`);
  }},
  {name: 'm733 prices: status and overrides; Set price prefills the form and shows the lookup; saving sends PUT; delete takes two steps', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    const p = t.page.locator('[data-prices]'); assert.match(await p.locator('[data-prices-status]').innerText(), /fetched[\s\S]*2,143 models from 87 providers/);
    assert.equal(await p.locator('[data-override]').count(), 1);
    await t.page.locator('[data-set-price="halogen/halogen-v2-abliterated"]').click(); const form = p.locator('[data-override-form]'); await form.waitFor();
    assert.equal(await t.combo('Override provider').inputValue(), 'Halogen'); assert.equal(await t.combo('Override model').inputValue(), 'halogen-v2-abliterated');
    assert.ok(await form.locator('input[data-price=input]').evaluate(e => e === document.activeElement), 'focus goes to the input price');
    await form.locator('[data-lookup]').waitFor(); assert.match(await form.locator('[data-lookup]').innerText(), /No price known \(unknown\)/);
    assert.ok(await form.locator('[data-override-save]').isDisabled()); assert.match(await form.locator('[data-problem]').innerText(), /input price/);
    await form.locator('input[data-price=input]').fill('0.5'); await form.locator('input[data-price=output]').fill('1.5'); await form.locator('input[data-price=cache_read]').fill('0.05');
    await form.locator('[data-override-save]').click(); await form.waitFor({state: 'detached'});
    assert.deepEqual(st.puts, [{provider_id: 'halogen', model_id: 'halogen-v2-abliterated', input: 0.5, output: 1.5, cache_read: 0.05}]);
    await p.locator('[data-override="halogen/halogen-v2-abliterated"]').waitFor();
    // A provider and model chosen by hand show the catalog price.
    await p.locator('#pr-add').click(); await pick(t, 'Override provider', /^Anthropic/); await pick(t, 'Override model', /claude-sonnet-4-5/);
    await p.locator('[data-lookup]').waitFor(); assert.equal(await p.locator('[data-lookup]').innerText(), 'Price now: models.dev:anthropic/claude-sonnet-4-5 · $3 / $15 per 1M · cache read $0.3, cache write $3.75');
    await p.locator('[data-price-free]').check(); assert.ok(await p.locator('input[data-price=input]').isDisabled()); assert.ok(await p.locator('[data-override-save]').isEnabled());
    await t.shot('m733-prices-desktop.png');
    await p.getByRole('button', {name: 'Cancel'}).click();
    const del = p.locator('[data-override="openrouter/qwen/qwen3-coder"]').getByRole('button', {name: 'Delete'}); await del.click();
    assert.deepEqual(st.dels, [], 'one press deleted'); await p.locator('[data-override="openrouter/qwen/qwen3-coder"]').getByRole('button', {name: 'Confirm delete'}).click();
    await p.locator('[data-override="openrouter/qwen/qwen3-coder"]').waitFor({state: 'detached'}); assert.deepEqual(st.dels, ['openrouter/qwen/qwen3-coder']);
    await p.locator('[data-prices-refresh]').click(); await p.getByText('Refresh queued').waitFor(); assert.equal(st.refresh, 1);
  }},
  {name: 'm733 roles: a viewer sees the price writes disabled with the reason; reads still work', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    mock(t, {auth: {required: true, env_forced: false, has_users: true, principal: {id: 'v', name: 'vera', role: 'viewer'}}}); await open(t); await ready(t);
    const p = t.page.locator('[data-prices]'); await p.locator('[data-override]').first().waitFor();
    for (const b of [p.locator('#pr-add'), p.locator('[data-prices-refresh]'), p.getByRole('button', {name: 'Edit'}).first(), p.getByRole('button', {name: 'Delete'}).first()]) assert.ok(await b.isDisabled(), 'a price write is enabled for a viewer');
    assert.ok(await p.locator('[data-role-need=admin]').count() >= 2); assert.match(await p.locator('[data-role-need=admin] [data-info-pop]').first().textContent(), /Needs the admin role/);
    assert.ok(await t.page.locator('[data-set-price]').isEnabled(), 'Set price still opens the form to read the price');
  }},
  {name: 'm733 keyboard: presets, the chart plot (arrows read buckets), the calendar (arrows inspect days, Tab reaches Filter), sort headers and the project select work without a mouse', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); await open(t); await ready(t);
    await showFilters(t); await t.page.locator('[data-preset="30d"]').focus(); await t.page.keyboard.press('Enter'); await waitQuery(t, st, p => Math.abs(Date.parse(p.get('to')) - Date.parse(p.get('from')) - 30 * DAY) < 5000, '30d by key');
    const plot = t.page.locator('[data-stats-chart=usage] [data-chart-plot]'); await plot.focus();
    const tip = t.page.locator('[data-stats-chart=usage] [data-chart-tip]'); await tip.waitFor(); const lastText = await tip.innerText();
    await t.page.keyboard.press('ArrowLeft'); assert.notEqual(await tip.innerText(), lastText, 'Left did not move the bucket'); await t.page.keyboard.press('Home');
    assert.match(await tip.innerText(), new RegExp(new Date(st.fx.series[0].t).getUTCDate() + ' ')); assert.match(await t.page.locator('[data-stats-chart=usage] [aria-live]').innerText(), /Input/);
    const cal = t.page.locator('[data-heatmap] .hm-cell[tabindex="0"]'); await cal.focus(); const d0 = await cal.getAttribute('data-date');
    const lastDay = (await t.page.locator('[data-heatmap] .hm-grid .hm-cell').evaluateAll(l => l.map(e => e.dataset.date))).sort().pop(); assert.equal(d0, lastDay, 'the calendar starts on the last day');
    await t.page.keyboard.press('ArrowUp'); const d1 = await t.page.evaluate(() => document.activeElement.dataset.date); assert.equal(Date.parse(d0) - Date.parse(d1), DAY);
    await t.page.keyboard.press('ArrowLeft'); const d2 = await t.page.evaluate(() => document.activeElement.dataset.date); assert.equal(Date.parse(d1) - Date.parse(d2), 7 * DAY);
    assert.match(await t.page.locator('[data-day-inspect]').innerText(), /requests/);
    const before = st.urls.length;
    await t.page.keyboard.press('Enter'); assert.equal(st.urls.length, before, 'inspecting changes filters');
    await t.page.keyboard.press('Tab'); assert.equal(await t.page.evaluate(() => document.activeElement.textContent.trim()), 'Filter to this day');
    await t.page.keyboard.press('Enter'); await waitQuery(t, st, p => p.get('from') === `${d2}T00:00:00.000Z`, 'filter inspected day');
    const th = t.page.locator('[data-stats-table=model] [data-sort-key=requests]'); await th.focus(); await t.page.keyboard.press('Enter');
    assert.equal(await t.page.locator('[data-stats-table=model] th[aria-sort]').innerText().then(s => s.trim().startsWith('Requests')), true);
    await showFilters(t); const combo = t.combo('Project'); await combo.scrollIntoViewIfNeeded(); await t.page.waitForTimeout(250); await combo.focus(); await t.page.locator('ul[role=listbox]').waitFor(); await t.page.keyboard.type('Infra'); await t.page.waitForTimeout(100);
    assert.match(await t.page.locator('ul[role=listbox] li.on').innerText(), /Infra scripts/); await t.page.keyboard.press('Enter');
    await waitQuery(t, st, p => p.get('project') === INFRA.id, 'project by keyboard');
    await noOverflow(t);
  }},
  {name: 'm733 360px: filters, tiles, charts, calendar, tables and prices fit; only the calendar scrolls sideways inside its box', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    mock(t); await open(t); await ready(t);
    await noOverflow(t);
    const r = await t.page.evaluate(() => { const vw = document.documentElement.clientWidth; return [...document.querySelectorAll('[data-stats] .panel, [data-stats] .st-tile, [data-stats] svg, [data-stats] .seg, [data-stats] .combo')].filter(e => e.getBoundingClientRect().right > vw + 0.5 && !e.closest('.hm-scroll')).map(e => e.className.baseVal ?? e.className); });
    assert.deepEqual(r, [], 'elements stick out at 360px');
    const hs = await t.page.locator('.hm-scroll').evaluate(e => ({sw: e.scrollWidth, cw: e.clientWidth, sl: e.scrollLeft})); assert.ok(hs.sw <= hs.cw || hs.sl > 0, 'the calendar does not start at the latest week');
    await t.shot('m733-top-mobile.png'); await t.page.locator('[data-stats-models]').scrollIntoViewIfNeeded(); await t.shot('m733-models-mobile.png');
    await t.page.locator('[data-prices]').scrollIntoViewIfNeeded(); await t.shot('m733-prices-mobile.png');
  }},
  {name: '2.04 stats at 360x800: the summary comes before the advanced filters; the closed filters say the range, scope and count and keep a deep link', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const vh = t.vp.height, inView = sel => t.page.locator(sel).first().evaluate((e, h) => { const r = e.getBoundingClientRect(); return r.height > 0 && r.top >= 0 && r.bottom <= h; }, vh);
    const st = mock(t); await open(t); await ready(t); await t.page.evaluate(() => scrollTo(0, 0));
    assert.ok(await inView('[data-tile=cost]'), 'the first summary tile is not on the first phone screen');
    const more = moreFilters(t); assert.equal(await more.count(), 1, 'no filter disclosure at 360px'); assert.equal(await more.getAttribute('aria-expanded'), 'false');
    assert.ok(await t.page.locator('[data-stats-presets]').isHidden(), 'the advanced filters are open on a phone');
    assert.match(await t.page.locator('[data-stats-scope]').innerText(), /all projects · the last 7d/); assert.equal(await more.locator('[data-filter-count]').count(), 0, 'a count shows with default filters');
    await t.shot('m204-stats-closed-mobile.png');
    // A deep link with custom filters: the count and summary show it while closed; opening shows the chosen values; closing and opening keeps them.
    await open(t, 'range=30d&kind=chat&bucket=week'); await ready(t); await t.page.evaluate(() => scrollTo(0, 0));
    await waitQuery(t, st, p => p.get('kind') === 'chat' && p.get('bucket') === 'week', 'deep link');
    assert.equal(await moreFilters(t).locator('[data-filter-count]').innerText(), '3'); assert.match(await moreFilters(t).getAttribute('aria-label') ?? await moreFilters(t).innerText(), /3/);
    assert.match(await t.page.locator('[data-stats-scope]').innerText(), /the last 30d/); assert.ok(await inView('[data-tile=cost]'), 'the summary is pushed down by a deep link');
    assert.ok(await t.page.getByRole('button', {name: 'Reset'}).isEnabled(), 'Reset is not reachable while the filters are closed');
    await moreFilters(t).focus(); await t.page.keyboard.press('Enter'); assert.equal(await moreFilters(t).getAttribute('aria-expanded'), 'true');
    assert.equal(await t.page.locator('[data-stats-kind]').getByRole('button', {name: 'Chat'}).getAttribute('aria-pressed'), 'true'); assert.equal(await t.page.locator('[data-preset="30d"]').getAttribute('aria-pressed'), 'true');
    await t.shot('m204-stats-open-mobile.png');
    await t.page.keyboard.press('Enter'); assert.ok(await t.page.locator('[data-stats-presets]').isHidden()); await moreFilters(t).click();
    assert.equal(await t.page.locator('[data-stats-bucket]').getByRole('button', {name: 'Week'}).getAttribute('aria-pressed'), 'true', 'a filter was lost on reopening');
    await t.page.getByRole('button', {name: 'Reset'}).click(); await waitQuery(t, st, p => p.get('kind') === null && p.get('bucket') === null, 'reset'); assert.equal(await moreFilters(t).locator('[data-filter-count]').count(), 0);
    await noOverflow(t);
  }},
  {name: '2.04 stats at 360x800: an empty range says so on the first screen', viewports: ['mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); st.fx = {...st.fx, totals: {...st.fx.totals, requests: 0, unpriced_requests: 0}, by_model: [], by_project: [], by_provider: [], by_kind: [], by_agent: [], tools: [], heatmap: []};
    await open(t); await t.page.locator('[data-stats-empty]').waitFor(); await t.page.evaluate(() => scrollTo(0, 0));
    const r = await t.page.locator('[data-stats-empty]').evaluate(e => e.getBoundingClientRect().bottom); assert.ok(r <= t.vp.height, `the empty state is below the first screen: ${r}`);
    await t.shot('m204-stats-empty-mobile.png');
  }},
  {name: '2.04 stats on a desktop: the filters stay open with no disclosure', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    mock(t); await open(t); await ready(t); assert.equal(await moreFilters(t).count(), 0); assert.ok(await t.page.locator('[data-stats-presets]').isVisible());
  }},
  {name: 'm733 states: 404 says the controller has no statistics endpoint; a 500 shows the error with Retry; an empty range says nothing was recorded; the palette opens Stats', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    let mode = 404; const urls = [];
    fake(t.page).route(['GET /api/stats'], r => { urls.push(r.request().url()); return mode === 404 ? json(r, {error: 'not found'}, 404) : mode === 500 ? json(r, {error: 'stats database is locked'}, 500) : json(r, {...fixture('x', 'x'), totals: {...fixture('x', 'x').totals, requests: 0, unpriced_requests: 0}, by_model: [], by_project: [], by_provider: [], by_kind: [], by_agent: [], tools: [], heatmap: []}); });
    fake(t.page).route(['GET /api/pricing'], r => json(r, {error: 'not found'}, 404)); fake(t.page).route(['GET /api/providers'], r => json(r, PROVIDERS));
    await t.open(); await t.page.keyboard.press('Control+k'); await t.page.keyboard.type('Go to Stats'); await t.page.keyboard.press('Enter');
    await t.page.locator('[data-stats-absent]').waitFor(); assert.match(await t.page.locator('[data-stats-absent]').innerText(), /no statistics endpoint \(404\)/);
    assert.equal(await t.page.locator('[data-stats-absent]').getAttribute('role'), 'status'); assert.match(await t.page.locator('[data-prices-absent]').innerText(), /no pricing endpoint \(404\)/);
    assert.equal(await t.page.locator('[data-tile]').count(), 0, 'no tiles without data');
    mode = 500; await t.page.locator('[data-stats-refresh]').click(); const e = t.page.locator('[data-stats-error]'); await e.waitFor(); assert.match(await e.innerText(), /stats database is locked/); assert.equal(await e.getAttribute('role'), 'alert');
    mode = 200; await e.getByRole('button', {name: 'Retry'}).click(); await t.page.locator('[data-stats-empty]').waitFor();
    assert.match(await t.page.locator('[data-stats-models]').innerText(), /No model was used/);
    await t.shot('m733-states-desktop.png');
  }},
  {name: 'm733 ops fixes: even y-axis steps (OP-8), a By phase table (OP-23), a sideways-scroll cue (OP-9) and calendar cells that fill the panel (OP-11)', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const st = mock(t); st.fx.by_phase = [{phase: 'planner', requests: 40, tokens: 90000, cost: 0.42}, {phase: 'editor', requests: 60, tokens: 150000, cost: null}];
    await open(t); await ready(t);
    for (const mode of ['Tokens', 'Cost']) {
      await t.page.locator('[data-usage-mode]').getByRole('button', {name: mode}).click();
      const ax = await t.page.locator('[data-stats-chart=usage] svg text.oui-axis[text-anchor=end]').allTextContents();
      assert.equal(new Set(ax).size, ax.length, `${mode} axis repeats a label: ${ax.join(', ')}`); assert.ok(ax.length >= 3, ax.join(', '));
    }
    const ph = t.page.locator('[data-stats-group=phase]'); await ph.waitFor();
    const phText = await ph.innerText(); assert.match(phText, /By phase/); assert.match(phText, /planner/); assert.match(phText, /editor/);
    const cell = Number(await t.page.locator('.hm-grid').getAttribute('data-cell'));
    if (t.vp.width >= 1024) assert.ok(cell > 12, `the calendar keeps 12px cells in a wide panel: ${cell}`);
    const hm = await t.page.locator('.hm-scroll').evaluate(e => ({sw: e.scrollWidth, cw: e.clientWidth})); if (t.vp.width >= 1024) assert.ok(hm.sw <= hm.cw + 1, 'the calendar scrolls in a wide panel');
    const bm = t.page.locator('[data-stats-models]');
    const wide = await bm.locator('.table-wrap').evaluate(e => e.scrollWidth > e.clientWidth + 2);
    assert.equal(await bm.locator('[data-scroll-cue]').count(), wide ? 1 : 0, 'the scroll cue does not follow the table width');
    if (wide) { await bm.locator('.table-wrap').evaluate(e => { e.scrollLeft = e.scrollWidth; e.dispatchEvent(new Event('scroll')); }); await t.page.waitForFunction(() => !document.querySelector('[data-stats-models] [data-scroll-cue]')); }
    await noOverflow(t); await t.page.locator('[data-stats-heatmap]').scrollIntoViewIfNeeded(); await t.shot(`m733-opsfix-${t.vpName}.png`);
  }},
  {name: 'm733 empty range: no chart axis, one line (OP-8); filters stay aligned when a filter shows a hint (OP-10)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const fx = fixture('x', 'x');
    fake(t.page).route(['GET /api/stats'], r => json(r, {...fx, series: fx.series.map(s => ({...s, requests: 0, errors: 0, input: 0, output: 0, reasoning: 0, cache_read: 0, cache_write: 0, cost: 0, unpriced: 0})), series_by_model: [], totals: {...fx.totals, requests: 0, unpriced_requests: 0}, by_model: [], by_project: [], by_provider: [], by_kind: [], by_agent: [], tools: [], heatmap: []}));
    fake(t.page).route(['GET /api/pricing'], r => json(r, {error: 'not found'}, 404)); fake(t.page).route(['GET /api/providers'], r => json(r, []));
    await open(t); await ready(t);
    const u = t.page.locator('[data-stats-usage]'); await u.locator('[data-usage-empty]').waitFor();
    assert.equal(await u.locator('[data-stats-chart]').count(), 0);
    const tops = await t.page.locator('.st-fgrid').evaluate(g => [...g.querySelectorAll('input[role=combobox]')].map(i => Math.round(i.getBoundingClientRect().top)));
    assert.equal(tops.length, 3); assert.ok(Math.max(...tops) - Math.min(...tops) <= 1, `filter inputs are not aligned: ${tops}`);
  }},
  {name: 'm733 live read-only: the Stats view shows the controller answer for /api/stats honestly (data, or the 404 state)', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const res = await fetch(t.BASE + 'api/stats?range=all&project=all'); await open(t);
    if (res.status === 404) { await t.page.locator('[data-stats-absent]').waitFor({timeout: 10000}); assert.match(await t.page.locator('[data-stats-absent]').innerText(), /no statistics endpoint \(404\)/); }
    else if (res.ok) { await ready(t); const body = await res.json(); assert.ok(typeof body.totals?.requests === 'number'); }
    else { await t.page.locator('[data-stats-error]').waitFor({timeout: 10000}); }
    await t.shot('m733-live-desktop.png');
  }}
]);
