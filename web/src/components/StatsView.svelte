<script>
  import PanelSkeleton from './PanelSkeleton.svelte';
  // Usage statistics (M7.33): requests, tokens, cache, cost, speed and tools over a range, for one project or all. Reads GET /api/stats
  // (and /api/projects, /api/providers); the filters live in the address, so a view can be shared and reloaded. Unknown is shown as
  // "unknown" with the count of unpriced requests, never as 0. Prices and overrides are the Prices panel at the end.
  import {onMount, onDestroy, untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import Combo from './Combo.svelte';
  import StatsChart from './StatsChart.svelte';
  import StatsHeatmap from './StatsHeatmap.svelte';
  import StatsTable from './StatsTable.svelte';
  import ApiEquivalentEstimate from './ApiEquivalentEstimate.svelte';
  import PricesPanel from './PricesPanel.svelte';
  import UsageTiles from './UsageTiles.svelte';
  import UsageRing from './UsageRing.svelte';
  import {api, apiUrl, enc} from '../lib/api.js';
  import {ui} from '../lib/store.svelte.js';
  import {relTime, sessionOptions, usageStats, pct, num} from '../lib/format.js';
  import {CAPABILITIES, marker} from '../lib/capabilities.js';
  import {PRESETS, KINDS, PHASES, BUCKETS, DEFAULT_FILTERS, filtersFromSearch, filtersToSearch, clearStatsSearch, statsQuery, rangeOf, defaultBucket, customProblem,
    fmtTokens, fmtUSD, fmtPct, fmtMs, fmtTps, fmtInt, costText, plural, sourceBadge, bucketLabel, zoneOf, localZone, pivotByModel, ratio, rowTokens} from '../lib/stats.js';

  const POLL_MS = 60000;
  const init = typeof location !== 'undefined' ? filtersFromSearch(location.search) : {...DEFAULT_FILTERS};
  let filters = $state({...init});
  let cFrom = $state(init.from), cTo = $state(init.to), customOpen = $state(init.range === 'custom');
  let data = $state(null), err = $state(''), absent = $state(false), loading = $state(false), loadedAt = $state(0), token = 0;
  let providers = $state(null), providersError = $state('');
  let usageMode = $state('tokens'), modelMetric = $state('cost'), heatMetric = $state('requests');
  let prefill = $state(null);
  let usageSession = $state(''), scoped = $state(null), scopedErr = $state(''), allSessions = $state(null), allSessionsErr = $state('');
  const usageSummary = $derived(usageStats(ui.usage));
  async function loadScoped() {
    scoped = null; scopedErr = ''; const id = usageSession; if (!id) return;
    try { const u = await api(`/usage?session=${enc(id)}`); if (id === usageSession) scoped = u; } catch (e) { if (id === usageSession) scopedErr = e.message; }
  }
  $effect(() => { usageSession; loadScoped(); });
  const sorts = $state({model: {key: 'costTotal', dir: 'desc'}, project: {key: 'requests', dir: 'desc'}, provider: {key: 'requests', dir: 'desc'}, capability: {key: 'cost', dir: 'desc'}, phase: {key: 'requests', dir: 'desc'}, kind: {key: 'requests', dir: 'desc'}, agent: {key: 'requests', dir: 'desc'}, tools: {key: 'calls', dir: 'desc'}});
  const seen = new Map(); let seenRev = $state(0);

  // 2.04: on a phone the advanced filters close behind a disclosure, so the summary is on the first screen. The header keeps the
  // range, scope, active count and Reset. The filter values live in `filters` and the address, so closing never drops them.
  const NARROW = '(max-width: 760px)';
  let narrow = $state(typeof matchMedia !== 'undefined' && matchMedia(NARROW).matches), moreOpen = $state(false);
  $effect(() => { const mq = matchMedia(NARROW), set = () => (narrow = mq.matches); set(); mq.addEventListener('change', set); return () => mq.removeEventListener('change', set); });
  const FILTER_KEYS = ['range', 'project', 'kind', 'provider', 'model', 'bucket', 'phase'];
  const activeCount = $derived(FILTER_KEYS.filter(k => (filters[k] ?? (k === 'phase' ? 'all' : '')) !== (DEFAULT_FILTERS[k] ?? 'all')).length);
  const cProblem = $derived(customProblem(cFrom, cTo));
  const tz = localZone();
  const bucket = $derived(data?.range?.bucket ?? (filters.bucket !== 'auto' ? filters.bucket : defaultBucket(rangeOf(filters))));

  // Keep the filters in the address (other keys such as view and project stay); remove them when the page closes.
  $effect(() => {
    const q = filtersToSearch($state.snapshot(filters), location.search), url = new URL(location.href);
    url.search = q.toString();
    if (url.href !== location.href) history.replaceState(history.state, '', url);
  });
  onDestroy(() => { if (typeof location === 'undefined') return; const url = new URL(location.href); url.search = clearStatsSearch(location.search).toString(); history.replaceState(history.state, '', url); });

  async function load({background = false} = {}) {
    const q = statsQuery($state.snapshot(filters)); if (!q) return;
    const t = ++token; loading = !background;
    try {
      const d = await api('/stats' + q, {timeout: 30000});
      if (t !== token) return;
      data = d; err = ''; absent = false; loadedAt = Date.now();
      for (const m of d?.by_model ?? []) if (m.model_id) seen.set(`${m.provider_id}\u0000${m.model_id}`, m);
      seenRev++;
    } catch (e) {
      if (t !== token) return;
      if (e.status === 404) { absent = true; data = null; err = ''; } else { absent = false; err = e.message; }
    } finally { if (t === token) loading = false; }
  }
  $effect(() => {
    JSON.stringify(filters);
    // Only retain the last successful read for refreshes of the same filters.
    ++token;
    data = null; loadedAt = 0; absent = false; err = ''; loading = false;
    untrack(load);
  });
  onMount(() => {
    api('/providers').then(p => { providers = Array.isArray(p) ? p : []; }, e => { providersError = e.status === 404 ? 'this controller has no providers endpoint (404)' : e.message; });
    api('/sessions').then(s => { allSessions = s; allSessionsErr = ''; }, e => { allSessionsErr = e.message; });
    const id = setInterval(() => { if (!document.hidden && !absent && !ui.busy && !loading) load({background: true}); }, POLL_MS);
    return () => clearInterval(id);
  });

  function preset(id) { filters.range = id; filters.from = ''; filters.to = ''; customOpen = false; }
  function applyCustom() { if (cProblem) return; filters.from = cFrom; filters.to = cTo; filters.range = 'custom'; }
  function pickDay(d) { cFrom = d; cTo = d; customOpen = true; filters.from = d; filters.to = d; filters.range = 'custom'; document.getElementById('stats-h')?.focus(); }
  function filterProject(id) { filters.project = id; document.getElementById('stats-h')?.focus(); }
  function setPrice(m) { prefill = {provider_id: m.provider_id, model_id: m.model_id, n: Date.now()}; }

  const projectOpts = $derived([{value: 'all', label: 'All projects', sub: 'every project and unassigned work'}, ...(ui.projects ?? []).map(p => ({value: p.id, label: p.name || p.id, sub: p.id}))]);
  const providerOpts = $derived.by(() => {
    seenRev; const m = new Map();
    for (const p of providers ?? []) m.set(p.id, {value: p.id, label: p.name || p.id, sub: p.id});
    for (const r of seen.values()) if (r.provider_id && !m.has(r.provider_id)) m.set(r.provider_id, {value: r.provider_id, label: r.provider_name || r.provider_id, sub: 'seen in statistics'});
    return [...m.values()];
  });
  const modelOpts = $derived.by(() => { seenRev; return [...seen.values()].filter(r => !filters.provider || r.provider_id === filters.provider).map(r => ({value: r.model_id, label: r.label || r.model_id, sub: `${r.provider_name || r.provider_id} · ${r.model_id}`, keywords: r.model_id})); });
  const projectName = id => (ui.projects ?? []).find(p => p.id === id)?.name ?? id;

  // ---- view models ----
  const T = $derived(data?.totals ?? null);
  const series = $derived(Array.isArray(data?.series) ? data.series : []);
  const labels = $derived(series.map(s => bucketLabel(s.t, bucket, {tz})));
  const ticks = $derived(series.map(s => bucketLabel(s.t, bucket, {tz, short: true})));
  const usageChart = $derived(usageMode === 'tokens'
    ? {series: [['input', 'Input'], ['output', 'Output'], ['cache_read', 'Cache read'], ['cache_write', 'Cache write']].map(([k, n], i) => ({key: k, name: n, color: `var(--chart-${i + 1})`, values: series.map(s => s[k] ?? null)})),
      fmt: fmtTokens, marks: [], notes: series.map(s => (s.requests ? `${plural(s.requests, 'request')}${s.errors ? `, ${plural(s.errors, 'error')}` : ''}${s.reasoning ? `, ${fmtTokens(s.reasoning)} reasoning` : ''}` : ''))}
    : {series: [{key: 'cost', name: 'Known cost', color: 'var(--chart-1)', values: series.map(s => s.cost ?? null), estimates: series.map(s => s.api_equivalent_cost)}], fmt: fmtUSD,
      marks: series.map(s => (s.cost === null && s.requests ? 'unknown' : s.unpriced ? 'partial' : null)),
      notes: series.map(s => (s.cost === null && s.requests ? `cost unknown: ${plural(s.unpriced || s.requests, 'unpriced request')}` : s.unpriced ? `known subtotal; ${plural(s.unpriced, 'unpriced request')} not included` : ''))});
  const byModelPivot = $derived(pivotByModel(data?.series_by_model, modelMetric));
  const modelEstimates = $derived(modelMetric === 'cost' ? pivotByModel(data?.series_by_model, 'api_equivalent_cost').rows : []);
  const modelChart = $derived({
    labels: byModelPivot.rows.map(r => bucketLabel(r.t, bucket, {tz})), ticks: byModelPivot.rows.map(r => bucketLabel(r.t, bucket, {tz, short: true})),
    series: byModelPivot.models.map((m, i) => ({key: m, name: m, color: m === 'other' ? 'var(--muted)' : `var(--chart-${(i % 6) + 1})`, values: byModelPivot.rows.map(r => r[m] ?? null), estimates: modelEstimates.map(r => r[m])}))
  });
  // The calendar shows the range's UTC days, at most the last 365 (the controller sends 365 dates for range=all).
  const heatRange = $derived.by(() => {
    const f = Date.parse(data?.range?.from), t = Date.parse(data?.range?.to);
    if (!Number.isFinite(f) || !Number.isFinite(t)) return {from: '', to: ''};
    const end = new Date(Math.max(f, t - 1)), start = new Date(Math.max(f, end.getTime() - 364 * 86400e3));
    return {from: start.toISOString().slice(0, 10), to: end.toISOString().slice(0, 10)};
  });
  const cost = $derived(T?.cost ?? null);
  const unpriced = $derived(T?.unpriced_requests ?? 0);
  const emptyRange = $derived(!!T && !T.requests);
  const rows = $derived({
    model: (data?.by_model ?? []).map(m => ({...m, tokens: rowTokens(m), costTotal: m.cost?.total ?? null})),
    project: data?.by_project ?? [], provider: data?.by_provider ?? [], kind: data?.by_kind ?? [], agent: data?.by_agent ?? [], phase: data?.by_phase ?? [],
    tools: (data?.tools ?? []).map(t => ({...t, rate: ratio(t.errors, t.calls)})),
    capability: (data?.by_capability ?? []).map(r => ({...r, label: CAPABILITIES.find(c => c.key === r.capability)?.label ?? r.capability})),
  });
  const C = (key, label, o = {}) => ({key, label, num: true, ...o});
  const COLS = {
    model: [{key: 'label', label: 'Provider · model', sort: r => `${r.provider_name} ${r.label || r.model_id}`, wrap: true}, C('requests', 'Requests'), C('input', 'In'), C('output', 'Out'), C('cache_read', 'Cache r'), C('cache_write', 'Cache w'), C('costTotal', 'Cost'), {key: 'price_source', label: 'Price', sort: r => sourceBadge(r.price_source).label}, C('avg_latency_ms', 'Latency'), C('avg_ttft_ms', 'TTFT'), C('output_tps', 'Tok/s')],
    project: [{key: 'name', label: 'Project', sort: r => r.name ?? (r.project_id ? r.project_id : 'Unassigned'), wrap: true}, C('requests', 'Requests'), C('tokens', 'Tokens'), C('cost', 'Cost'), C('cards', 'Cards'), C('sessions', 'Sessions')],
    provider: [{key: 'name', label: 'Provider', wrap: true}, C('requests', 'Requests'), C('tokens', 'Tokens'), C('cost', 'Cost'), C('priced_share', 'Priced')],
    capability: [{key: 'label', label: 'Provider · capability', wrap: true}, C('requests', 'Calls'), C('errors', 'Errors'), C('unpriced_requests', 'Unpriced'), C('cost', 'Known cost')],
    kind: [{key: 'kind', label: 'Kind'}, C('requests', 'Requests'), C('tokens', 'Tokens'), C('cost', 'Cost')],
    agent: [{key: 'agent', label: 'Agent', wrap: true}, C('requests', 'Requests'), C('tokens', 'Tokens'), C('cost', 'Cost')],
    phase: [{key: 'phase', label: 'Phase'}, C('requests', 'Requests'), C('tokens', 'Tokens'), C('cost', 'Cost')],
    tools: [{key: 'tool', label: 'Tool', wrap: true}, C('calls', 'Calls'), C('errors', 'Errors'), C('rate', 'Error rate')]
  };
  const TABLES = [['project', 'By project', 'Requests, tokens and cost per project. Choose a project to filter the page to it.'], ['provider', 'By provider', ''], ['kind', 'By kind', 'Chat turns, card runs and scheduled runs.'], ['agent', 'By agent', ''], ['phase', 'By phase', 'Requests made in the planner or the editor phase. A request without a phase is not counted here.'], ['tools', 'Tools', 'Tool calls and the calls that ended in an error.']];
  const KIND_LABEL = {all: 'All', chat: 'Chat', card: 'Card', schedule: 'Schedule'};
  const scopeText = $derived(filters.project === 'all' ? 'all projects' : projectName(filters.project));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('stats', () => ({scope: scopeText, range: rangeText, provider: filters.provider, model: filters.model, bucket}));
  const rangeText = $derived(filters.range === 'custom' ? `${filters.from} to ${filters.to} (UTC days)` : filters.range === 'all' ? 'all time' : `the last ${filters.range}`);
</script>

<div class="stack" data-stats>
  <div class="view-head"><h2 id="stats-h" tabindex="-1" style="font-size:var(--fs-lg)">Statistics</h2><InfoNote topic="the Stats view">Requests, tokens, cache use, cost, speed and tool calls that the controller recorded, for a range and for one project or all. Cost uses models.dev prices or an override; a request without a price is <b>unpriced</b>, and its cost is unknown, never $0. Buckets of a day or a week are UTC days; hour buckets show in {tz}.</InfoNote></div>

  <section class="panel" aria-labelledby="sf-h" data-stats-filters>
    <header><span class="cluster"><h2 id="sf-h">Filters</h2><span class="hint xs" data-stats-scope>{scopeText} · {rangeText}{loadedAt ? ` · read ${relTime(new Date(loadedAt).toISOString(), ui.now)}` : ''}</span></span>
      <span class="cluster">{#if narrow}<button class="btn small" type="button" aria-expanded={moreOpen} aria-controls="sf-body" onclick={() => (moreOpen = !moreOpen)} data-stats-more>{moreOpen ? 'Hide filters' : 'Filters'}{#if activeCount}<span class="count" aria-hidden="true" data-filter-count>{activeCount}</span><span class="sr">, {activeCount} changed</span>{/if}</button>{/if}<button class="btn small" onclick={() => { filters = {...DEFAULT_FILTERS}; cFrom = ''; cTo = ''; customOpen = false; }} disabled={JSON.stringify(filters) === JSON.stringify(DEFAULT_FILTERS)}>Reset</button><button class="btn small" onclick={load} disabled={loading} data-stats-refresh>{loading ? 'Reading...' : 'Refresh'}</button></span></header>
    <div class="body st-filters" id="sf-body" hidden={narrow && !moreOpen}>
      <div class="field"><span id="sf-range">Range</span>
        <div class="seg scroll" role="group" aria-labelledby="sf-range" data-stats-presets>
          {#each PRESETS as [id, label] (id)}<button type="button" aria-pressed={filters.range === id} onclick={() => preset(id)} data-preset={id}>{label}</button>{/each}
          <button type="button" aria-pressed={filters.range === 'custom' || customOpen} aria-expanded={customOpen} aria-controls="sf-custom" onclick={() => (customOpen = !customOpen)} data-preset="custom">Custom</button>
        </div></div>
      {#if customOpen}
        <form class="st-custom" id="sf-custom" onsubmit={e => { e.preventDefault(); applyCustom(); }} data-stats-custom>
          <label class="field"><span>From (UTC day)</span><input type="date" bind:value={cFrom} data-custom-from aria-invalid={!!cProblem && !!cFrom && !!cTo}></label>
          <label class="field"><span>To (UTC day, included)</span><input type="date" bind:value={cTo} data-custom-to aria-invalid={!!cProblem && !!cFrom && !!cTo}></label>
          <button class="btn primary" type="submit" disabled={!!cProblem} data-custom-apply>Apply range</button>
          {#if cProblem}<p class="hint bad-t" data-problem>{cProblem}</p>{/if}
        </form>
      {/if}
      <div class="st-fgrid">
        <div class="st-proj">
          <Combo label="Project" bind:value={filters.project} options={projectOpts} loading={ui.projects === null && !ui.projectsError} error={ui.projectsError} placeholder="Search projects" fallback={filters.project === 'all' ? 'All projects' : projectName(filters.project)} />
          {#if ui.project}<button class="btn" type="button" onclick={() => (filters.project = ui.project)} disabled={filters.project === ui.project} data-this-project>This project</button>{/if}
        </div>
        <Combo label="Provider" bind:value={filters.provider} options={providerOpts} clearable loading={providers === null && !providersError} error={providersError} empty="No providers known." placeholder="All providers" fallback={filters.provider} onchange={() => (filters.model = '')} />
        <Combo label="Model" bind:value={filters.model} options={modelOpts} clearable empty={data ? 'No models in the statistics read so far.' : 'Models load with the statistics.'} placeholder="All models" fallback={filters.model} />
      </div>
      <div class="cluster st-segs">
        <label class="field"><span>Phase</span><select value={filters.phase ?? 'all'} onchange={e => (filters.phase = e.currentTarget.value)}>
          {#each PHASES as p (p)}<option value={p}>{p === 'all' ? 'All phases' : p === 'planner' ? 'Planner' : 'Editor'}</option>{/each}
        </select></label>
        <div class="field"><span id="sf-kind">Kind</span><div class="seg" role="group" aria-labelledby="sf-kind" data-stats-kind>
          {#each KINDS as k (k)}<button type="button" aria-pressed={filters.kind === k} onclick={() => (filters.kind = k)}>{KIND_LABEL[k]}</button>{/each}</div></div>
        <div class="field"><span id="sf-bucket">Bucket <InfoNote topic="the bucket">Auto lets the controller choose: hours for two days or less, days up to 90 days, weeks beyond.</InfoNote></span><div class="seg" role="group" aria-labelledby="sf-bucket" data-stats-bucket>
          {#each BUCKETS as b (b)}<button type="button" aria-pressed={filters.bucket === b} onclick={() => (filters.bucket = b)}>{b === 'auto' ? 'Auto' : b[0].toUpperCase() + b.slice(1)}</button>{/each}</div></div>
      </div>
    </div>
  </section>

  {#if absent}<p class="note warn" role="status" data-stats-absent>This controller has no statistics endpoint (404). Statistics need a newer controller; the Prices panel below says whether pricing is there.</p>
  {:else if err}<div class="note bad" role="alert" data-stats-error><p>Statistics could not be read: {err}</p><button class="btn small" onclick={load}>Retry</button></div>
  {:else if !data}<div data-stats-loading><PanelSkeleton label="Reading statistics..." /></div>
  {/if}

  {#if data && T}
    <section class="panel" aria-labelledby="st-sum-h" data-stats-summary>
      <header><h2 id="st-sum-h">Summary</h2></header>
      <div class="body">
        {#if emptyRange}<p class="note info" role="status" data-stats-empty>No requests were recorded in this range. Zero here means nothing recorded.</p>{/if}
        <dl class="st-tiles">
          <div class="st-tile" data-tile="cost">
            <dt>Cost <InfoNote topic="how cost is counted" data-cost-note>Prices: <b>{data.pricing?.source || 'unknown source'}</b>{data.pricing?.fetched_at ? `, fetched ${data.pricing.fetched_at}` : ', never fetched'}{data.pricing?.models_known !== undefined ? `, ${fmtInt(data.pricing.models_known)} models known` : ''}.{#if data.pricing?.last_error} Last error: {data.pricing.last_error}.{/if} Cost includes model calls, provider image and search. An unpriced request has an unknown cost. When some requests are unpriced, the cost shown is the known subtotal. The separate API-equivalent estimate shows what measured subscription usage would cost at known API rates. It does not count toward spending limits.</InfoNote></dt>
            <dd><span class="st-val" class:unk={cost?.total === null || cost?.total === undefined} data-value>{fmtUSD(cost?.total)}</span>
              {#if unpriced}<span class="st-sub" data-tone="warn" data-unpriced><span class="shape" aria-hidden="true">▲</span>{plural(unpriced, 'unpriced request')}{cost?.total !== null && cost?.total !== undefined ? ' not included' : ''}</span>{/if}
              <span class="st-sub">in {fmtUSD(cost?.input)} · out {fmtUSD(cost?.output)} · cache r {fmtUSD(cost?.cache_read)} · cache w {fmtUSD(cost?.cache_write)} · reasoning {fmtUSD(cost?.reasoning)}</span>
              <ApiEquivalentEstimate value={T.api_equivalent_cost} /></dd></div>
          <div class="st-tile" data-tile="tokens"><dt>Tokens</dt>
            <dd><span class="st-val" data-value>{fmtTokens(rowTokens(T))}</span><span class="st-sub">in {fmtTokens(T.input)} · out {fmtTokens(T.output)} · reasoning {fmtTokens(T.reasoning)}</span></dd></div>
          <div class="st-tile" data-tile="cache"><dt>Cache <InfoNote topic="the cache figures">Hit rate is the share of input-side tokens read from the cache. Savings is what those reads would have cost at the input price, less what they cost.</InfoNote></dt>
            <dd><span class="st-val" class:unk={T.cache_hit_rate === null} data-value>{fmtPct(T.cache_hit_rate)}</span><span class="st-sub">read {fmtTokens(T.cache_read)} · write {fmtTokens(T.cache_write)}</span><span class="st-sub">saved {fmtUSD(T.cache_savings)}</span></dd></div>
          <div class="st-tile" data-tile="requests"><dt>Requests</dt>
            <dd><span class="st-val" data-value>{fmtInt(T.requests)}</span><span class="st-sub" data-tone={T.errors ? 'bad' : undefined}>{plural(T.errors ?? 0, 'error')} · {fmtPct(T.error_rate)} error rate</span></dd></div>
          <div class="st-tile" data-tile="activity"><dt>Activity</dt>
            <dd><span class="st-val" data-value>{fmtInt(T.sessions)}</span><span class="st-sub">sessions · {plural(T.cards ?? 0, 'card')} · {plural(T.active_days ?? 0, 'active day')}</span></dd></div>
          <div class="st-tile" data-tile="speed"><dt>Speed</dt>
            <dd><span class="st-val" class:unk={T.output_tps === null || T.output_tps === undefined} data-value>{fmtTps(T.output_tps)}</span><span class="st-sub">latency {fmtMs(T.avg_latency_ms)} · TTFT {fmtMs(T.avg_ttft_ms)}</span></dd></div>
          <div class="st-tile" data-tile="tools"><dt>Tool calls</dt>
            <dd><span class="st-val" data-value>{fmtInt(T.tool_calls)}</span><span class="st-sub" data-tone={T.tool_errors ? 'bad' : undefined}>{plural(T.tool_errors ?? 0, 'error')}</span></dd></div>
        </dl>
      </div>
    </section>

    <section class="panel" aria-labelledby="st-use-h" data-stats-usage>
      <header><span class="cluster"><h2 id="st-use-h">Usage over time</h2><InfoNote topic="the usage chart">One bar per {bucket} ({zoneOf(bucket, tz)}). Tokens stack input, output, cache reads and cache writes. A triangle marks a known cost subtotal with unpriced requests. A dashed box marks unknown cost. Subscription API-equivalent estimates appear in the tooltip and data table. They are not part of the bars.</InfoNote></span>
        <div class="seg" role="group" aria-label="Measure" data-usage-mode>
          <button type="button" aria-pressed={usageMode === 'tokens'} onclick={() => (usageMode = 'tokens')}>Tokens</button>
          <button type="button" aria-pressed={usageMode === 'cost'} onclick={() => (usageMode = 'cost')}>Cost</button></div></header>
      <div class="body">
        {#if !series.length}<p class="hint">No buckets in this range.</p>
        {:else if emptyRange}<p class="hint" data-usage-empty>No requests in this range.</p>
        {:else}<StatsChart id="usage" title="{usageMode === 'tokens' ? 'Tokens' : 'Cost'} per {bucket}, {scopeText}" desc="Stacked bars of {usageMode === 'tokens' ? 'input, output, cache read and cache write tokens' : 'known cost in USD'} per {bucket}, {series.length} buckets, times in {zoneOf(bucket, tz)}."
          {labels} {ticks} series={usageChart.series} fmt={usageChart.fmt} marks={usageChart.marks} notes={usageChart.notes} tableLabel="Bucket ({zoneOf(bucket, tz)})"
          markLegend={{partial: 'some requests unpriced (subtotal)', unknown: 'cost unknown'}} />{/if}
      </div>
    </section>

    <div class="grid-2">
      <section class="panel" aria-labelledby="st-mod-h" data-stats-bymodel-chart>
        <header><span class="cluster"><h2 id="st-mod-h">{modelMetric === 'cost' ? 'Cost' : 'Tokens'} by model</h2><InfoNote topic="the model chart">The six models with the most use and "other" for the rest, stacked per {bucket}. An unpriced model adds nothing to the cost stack; see its row in By model.</InfoNote></span>
          <div class="seg" role="group" aria-label="Measure" data-model-metric>
            <button type="button" aria-pressed={modelMetric === 'cost'} onclick={() => (modelMetric = 'cost')}>Cost</button>
            <button type="button" aria-pressed={modelMetric === 'tokens'} onclick={() => (modelMetric = 'tokens')}>Tokens</button></div></header>
        <div class="body">
          {#if !modelChart.series.length || !modelChart.labels.length}<p class="hint">No model use in this range.</p>
          {:else}<StatsChart id="bymodel" kind={modelChart.labels.length > 2 ? 'area' : 'bar'} title="{modelMetric === 'cost' ? 'Cost' : 'Tokens'} by model per {bucket}" desc="Stacked {modelChart.labels.length > 2 ? 'areas' : 'bars'} of {modelMetric} for {modelChart.series.length} models over {modelChart.labels.length} buckets."
            labels={modelChart.labels} ticks={modelChart.ticks} series={modelChart.series} fmt={modelMetric === 'cost' ? fmtUSD : fmtTokens} tableLabel="Bucket ({zoneOf(bucket, tz)})" />{/if}
        </div>
      </section>
      <section class="panel" aria-labelledby="st-heat-h" data-stats-heatmap>
        <header><span class="cluster"><h2 id="st-heat-h">Daily activity</h2><InfoNote topic="the activity calendar">One square per UTC day, one column per week (Monday first). Darker means more. Choose a day to inspect its activity, then filter to that day if needed.</InfoNote></span>
          <div class="seg" role="group" aria-label="Intensity" data-heat-metric>
            <button type="button" aria-pressed={heatMetric === 'requests'} onclick={() => (heatMetric = 'requests')}>Requests</button>
            <button type="button" aria-pressed={heatMetric === 'tokens'} onclick={() => (heatMetric = 'tokens')}>Tokens</button></div></header>
        <div class="body"><StatsHeatmap rows={data.heatmap ?? []} from={heatRange.from} to={heatRange.to} metric={heatMetric} onpick={pickDay} /></div>
      </section>
    </div>

    <section class="panel" aria-labelledby="st-bm-h" data-stats-models>
      <header><span class="cluster"><h2 id="st-bm-h">By model <span class="count">{rows.model.length}</span></h2><InfoNote topic="the model table">Price is where the cost came from: <b>models.dev</b>, an <b>override</b> on this controller, a cost the provider <b>reported</b>, or <b>unknown</b>. Use Set price on an unknown model to add an override.</InfoNote></span></header>
      <div class="body flush">
        {#if !rows.model.length}<p class="hint st-empty">No model was used in this range.</p>
        {:else}
          <StatsTable id="model" columns={COLS.model} rows={rows.model} bind:sort={sorts.model} caption="Use by model" rowKey={r => `${r.provider_id}/${r.model_id}`}>
            {#snippet cell(r, c)}
              {#if c.key === 'label'}<span class="cell-title wrap-any">{r.provider_name || r.provider_id} · {r.label || r.model_id}</span>{#if r.label && r.label !== r.model_id}<span class="cell-sub wrap-any">{r.model_id}</span>{/if}
                {#if !r.priced}<button class="btn small st-setprice" onclick={() => setPrice(r)} data-set-price={`${r.provider_id}/${r.model_id}`}>Set price</button>{/if}
              {:else if c.key === 'price_source'}{@const b = sourceBadge(r.price_source)}<span class="badge" data-tone={b.tone} title={b.title} data-source={b.label}><span class="shape" aria-hidden="true"></span>{b.label}</span>
              {:else if c.key === 'costTotal'}<span class:unk={r.costTotal === null}>{r.priced ? fmtUSD(r.costTotal) : 'unknown'}</span>
                <ApiEquivalentEstimate value={r.api_equivalent_cost} />
              {:else if c.key === 'avg_latency_ms' || c.key === 'avg_ttft_ms'}<span class:unk={r[c.key] === null}>{fmtMs(r[c.key])}</span>
              {:else if c.key === 'output_tps'}<span class:unk={r[c.key] === null}>{fmtTps(r[c.key])}</span>
              {:else if c.key === 'requests'}{fmtInt(r.requests)}{#if r.errors}<span class="cell-sub bad-t">{plural(r.errors, 'error')}</span>{/if}
              {:else}{fmtTokens(r[c.key])}{/if}
            {/snippet}
          </StatsTable>
        {/if}
      </div>
    </section>

    {#if rows.capability.length}
      <section class="panel" aria-labelledby="st-cap-h" data-stats-capabilities>
        <header><h2 id="st-cap-h">By provider capability <span class="count">{rows.capability.length}</span></h2></header>
        <div class="body flush">
          <StatsTable id="capability" columns={COLS.capability} rows={rows.capability} bind:sort={sorts.capability} caption="Use by provider capability" rowKey={r => `${r.provider_id}/${r.capability}`}>
            {#snippet cell(r, c)}
              {#if c.key === 'label'}<span class="cell-title wrap-any">{r.provider_name} · {r.label}</span>
                {#if r.cost === null && r.provider_id}<button class="btn small st-setprice" onclick={() => setPrice({...r, model_id: marker(r.capability)})}>Set price</button>{/if}
              {:else if c.key === 'cost'}<span class:unk={r.cost === null}>{fmtUSD(r.cost)}</span>
              {:else}{fmtInt(r[c.key])}{/if}
            {/snippet}
          </StatsTable>
        </div>
      </section>
    {/if}
    <div class="grid-2 st-tables">
      {#each TABLES as [key, title, note] (key)}
        <section class="panel" aria-labelledby="st-t-{key}" data-stats-group={key}>
          <header><span class="cluster"><h2 id="st-t-{key}">{title} <span class="count">{rows[key].length}</span></h2>{#if note}<InfoNote topic="the {title.toLowerCase()} table">{note}</InfoNote>{/if}</span></header>
          <div class="body flush">
            {#if !rows[key].length}<p class="hint st-empty">{key === 'tools' ? 'No tool calls in this range.' : key === 'phase' ? 'No request in this range has a planner or editor phase.' : 'No requests in this range.'}</p>
            {:else}
              <StatsTable id={key} columns={COLS[key]} rows={rows[key]} bind:sort={sorts[key]} caption={title} rowKey={(r, i) => r.project_id ?? r.provider_id ?? r.kind ?? r.agent ?? r.phase ?? r.tool ?? i}>
                {#snippet cell(r, c)}
                  {#if key === 'project' && c.key === 'name'}
                    {#if r.project_id}<button class="cell-title link" onclick={() => filterProject(r.project_id)} aria-pressed={filters.project === r.project_id} data-project-filter={r.project_id}>{r.name || projectName(r.project_id)}</button>
                    {:else}<span class="cell-title muted">Unassigned</span><span class="cell-sub">work with no project</span>{/if}
                  {:else if c.key === 'cost'}<span class:unk={r.cost === null}>{fmtUSD(r.cost)}</span>
                    <ApiEquivalentEstimate value={r.api_equivalent_cost} />
                  {:else if c.key === 'priced_share'}<span class:unk={r.priced_share === null}>{fmtPct(r.priced_share)}</span>
                  {:else if c.key === 'rate'}{fmtPct(r.rate)}
                  {:else if c.key === 'tokens'}{fmtTokens(r.tokens)}
                  {:else if c.num}{fmtInt(r[c.key])}
                  {:else}<span class="wrap-any">{r[c.key] ?? 'unknown'}</span>{/if}
                {/snippet}
              </StatsTable>
            {/if}
          </div>
        </section>
      {/each}
    </div>
  {/if}

  <section class="panel" aria-labelledby="u-h">
    <header><h2 id="u-h">Usage, all sessions</h2><a class="btn small" href={apiUrl('/usage/export')} target="_blank" rel="noopener">Open raw usage export (JSON)</a></header>
    <div class="body">
      {#if ui.usageError}<p class="note bad" role="alert">{ui.usageError}</p>{:else if !ui.usage}<p class="hint">Loading usage...</p>
      {:else}
        <div class="usage-cue"><UsageRing share={usageSummary.cacheShare} /><p class="muted small">Cache read share.<InfoNote topic="the usage ring">The ring shows the cache read share of input-side tokens: cache read / (input + cache read + cache write). The API reports no context window size, so there is no "context used" gauge.</InfoNote></p></div>
        <UsageTiles summary={ui.usage} label="Usage of all sessions" />
        <dl class="kv">
          <dt>Records</dt><dd>{num(ui.usage.records)}</dd>
          <dt>Cache read share</dt><dd>{pct(usageSummary.cacheShare)}</dd>
        </dl>
        {#if !ui.usage.records}<p class="note info">No usage has been recorded. Zero means nothing recorded.</p>{/if}
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="us2-h">
    <header><h2 id="us2-h">Usage of one session</h2></header>
    <div class="body">
      <Combo label="Session" bind:value={usageSession} options={sessionOptions(allSessions)} clearable loading={allSessions === null && !allSessionsErr} error={allSessionsErr}
        empty="The controller has no sessions recorded." placeholder="Search sessions by goal, agent or status" hint="Choose a session to see its own usage. Leave it empty for the all-sessions figures above." />
      {#if usageSession}<UsageTiles summary={scoped} error={scopedErr} label="Usage of the selected session" />{/if}
    </div>
  </section>

  <PricesPanel {providers} {providersError} byModel={[...rows.model, ...rows.capability.map(r => ({...r, model_id: marker(r.capability)}))]} {prefill} onchanged={load} />
</div>

<style>
  /* A hint under one filter must not push the other filters down. */
  .st-fgrid { align-items: start; }
  /* 2.04: closed advanced filters on a phone. */
  .st-filters[hidden] { display: none; }
</style>
