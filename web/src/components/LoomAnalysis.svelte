<script>
  import Combo from './Combo.svelte';
  import LoomDistribution from './LoomDistribution.svelte';
  import LoomTimeline from './LoomTimeline.svelte';
  import {latencyChange, numerics, selectRun} from '../lib/loom.js';

  let {data} = $props();
  const views = ['Timing', 'Correctness', 'GPU timeline', 'Compiler & ISA'];
  let view = $state(views[0]);
  let k = $state(5), source = $state();
  let runId = $state(''), workload = $state(''), dispatchId = $state('');
  const runs = $derived(data?.runs ?? []);
  const run = $derived(selectRun(runs, runId));
  const dispatches = $derived(run?.dispatches ?? []);
  const group = d => JSON.stringify([d.workload, d.shape]);
  const groups = $derived([...new Map(dispatches.map(d => [group(d), {
    value: group(d), label: `${text(d.workload)} · ${text(d.shape)}`
  }])).values()]);
  const selected = $derived(groups.find(g => g.value === workload) ?? groups[0]);
  const choices = $derived(dispatches.filter(d => group(d) === selected?.value));
  const d = $derived(choices.find(item => item.id === dispatchId) ?? choices[0]);
  const host = $derived(d?.host);
  const trials = $derived([host?.baseline?.trials_ns, host?.candidate?.trials_ns, host?.paired_ratios]);
  const trialCount = $derived(Math.max(...trials.map(series => Array.isArray(series) ? series.length : 0)));
  const paired = $derived(trialCount > 0 && trials.every(series => series?.length === trialCount));
  const result = $derived(d && numerics(d, k));
  const resources = [
    ['vgpr', 'VGPR'], ['sgpr', 'SGPR'], ['lds_bytes', 'LDS B'], ['spills', 'Spills'], ['occupancy', 'Occupancy']
  ];

  function text(value) {
    if (value == null || value === '' || (Array.isArray(value) && !value.length)) return 'Unavailable';
    return typeof value === 'object' ? JSON.stringify(value) : String(value);
  }

  function lines(value) {
    if (value == null || value === '') return [];
    return Array.isArray(value) ? value.map(text) : text(value).split('\n');
  }
</script>

{#snippet grid(label, columns, body)}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex (Keyboard users must be able to scroll wide tables.) -->
  <div class="scrollbox" role="region" aria-label={label} tabindex="0">
    <table class="data" aria-label={label}>
      <thead><tr>{#each columns as column}<th scope="col">{column}</th>{/each}</tr></thead>
      <tbody>{@render body()}</tbody>
    </table>
  </div>
{/snippet}

{#snippet pair(label, a, b)}
  <tr><th scope="row">{label}</th><td>{text(a)}</td><td>{text(b)}</td></tr>
{/snippet}

<section class="loom" aria-label="Loom analysis">
  <div class="badges">
    <h3>Loom analysis</h3>
    <span class="badge plain">Read only</span>
    {#if data?.replay_only}<span class="badge warn">Replay only</span>{/if}
  </div>
  {#if !run}
    <p class="hint" role="status">No run evidence is available.</p>
  {:else}
    <div class="selectors">
      <Combo label="Run" value={run.id}
        options={runs.map(r => ({value: r.id, label: `${r.id} · ${text(r.variant)}`}))}
        onchange={id => { runId = id; workload = dispatchId = ''; }} />
      <Combo label="Workload / shape" options={groups} value={selected?.value ?? ''}
        empty="No workloads available." onchange={key => { workload = key; dispatchId = ''; }} />
      <Combo label="Dispatch" value={d?.id ?? ''} empty="No dispatches available."
        options={choices.map(item => ({value: item.id, label: `${item.id} · ${text(item.kind)}${item.kind === 'guard' ? ` · ${latencyChange(item)}` : ''}`}))}
        onchange={id => dispatchId = id} />
    </div>
    <p class="hint">Baseline <code>{text(run.baseline)}</code> → {text(run.variant)} at <code>{text(run.revision)}</code></p>
    {#if run.reason}<p class="note warn">{text(run.reason)}</p>{/if}
    {#if run.checks || run.calibration}
      <details class="disclosure">
        <summary>Run checks and calibration</summary>
        <div class="dbody">
          <dl class="kv">
            {#each Object.entries(run.checks ?? {}) as [check, value]}
              <dt>{check}</dt><dd>{value ?? 'not_run'}</dd>
            {/each}
          </dl>
          <p>Calibration</p><pre>{run.calibration ? JSON.stringify(run.calibration, null, 2) : 'Unavailable'}</pre>
        </div>
      </details>
    {/if}
    {#if !d}
      <p class="hint" role="status">No dispatch evidence is available for this run.</p>
    {:else}
      <div class="badges" role="status">
        <span class="badge wrap">{text(d.kind)} · {d.id}</span>
        {#if d.kind === 'profile'}
          <span class="badge warn">Profile · nonqualifying</span>
        {:else}
          <span class="badge plain">{data.replay_only ? 'Historical run' : run.qualifying == null ? 'Qualification unavailable' : run.qualifying ? 'Qualifying run' : 'Nonqualifying run'}</span>
          <span class="badge wrap" class:warn={host?.candidate?.median_ns > host?.baseline?.median_ns && host?.baseline?.median_ns > 0}>Host: {latencyChange(d)}</span>
        {/if}
        <span class="badge" class:warn={result.bitwise === 'Mismatch'}>Bitwise: {result.bitwise}</span>
      </div>
      <div class="seg" role="group" aria-label="Loom views">
        {#each views as name}
          <button type="button" aria-pressed={view === name} onclick={() => view = name}>{name}</button>
        {/each}
      </div>
      <p class="hint" tabindex="-1" bind:this={source}>Dispatch evidence ·
        {#if Array.isArray(d.evidence) && d.evidence.length}
          {#each d.evidence as file}
            <code class="reference">{text(file.name)}</code> · SHA-256 <code class="reference">{text(file.sha256)}</code><br />
          {/each}
        {:else}<code class="reference">{text(d.evidence)}</code>{/if}
      </p>
      {#key JSON.stringify([run.id, selected?.value, d.id])}
        {#if view === 'Timing'}
          <h4>Host latency {d.kind === 'profile' ? '(instrumented)' : ''}</h4>
          <LoomDistribution {host} />
          {#snippet latency()}
            {#each [['median_ns', 'Median'], ['range_ns', 'Range'], ['iqr_ns', 'IQR']] as [key, label]}
              {@render pair(label, host?.baseline?.[key], host?.candidate?.[key])}
            {/each}
          {/snippet}
          {@render grid('Host latency', ['Statistic (ns)', 'Baseline', 'Candidate'], latency)}
          <p class="hint">Reported ratio: {text(host?.ratio)} · Trial order: {text(host?.order)}</p>
          {#if d.kind === 'guard'}<p class="hint">A host median increase over 3% is a guard regression.</p>{/if}
          <details class="disclosure">
            <summary>Timing distribution and paired ratios</summary>
            <div class="dbody">
              {#if trialCount}
                {#if !paired}<p class="hint">Independent summaries. Values on the same row do not form a measured pair.</p>{/if}
                {#snippet samples()}
                  {#each Array(trialCount) as _, index}
                    <tr><th scope="row">{index + 1}</th>
                      {#each trials as series}<td>{text(series?.[index])}</td>{/each}
                    </tr>
                  {/each}
                {/snippet}
                {@render grid(paired ? 'Paired trials' : 'Unpaired summaries', [paired ? 'Trial' : 'Index', 'Baseline (ns)', 'Candidate (ns)', 'Paired ratio'], samples)}
              {:else}
                <p class="hint">Trial samples and paired ratios unavailable.</p>
              {/if}
            </div>
          </details>
          <h4>Device time and throughput</h4>
          <p class="hint">Device time: {text(d.device?.source)} · Throughput: {text(d.throughput?.source)}</p>
          {#snippet device()}
            {@render pair('Device (ns)', d.device?.baseline_ns, d.device?.candidate_ns)}
            {@render pair('Prefill (tokens/s)', d.throughput?.prefill?.baseline, d.throughput?.prefill?.candidate)}
            {@render pair('Decode (tokens/s)', d.throughput?.decode?.baseline, d.throughput?.decode?.candidate)}
          {/snippet}
          {@render grid('Device time and throughput', ['Metric', 'Baseline', 'Candidate'], device)}
          <p class="hint">Kernel: {text(d.device?.kernel)} · Critical path: {text(d.device?.critical_path)}</p>
        {:else if view === 'Correctness'}
          <h4>Bitwise tensor comparison</h4>
          <p>{result.bitwise} · Mismatches: {text(d.correctness?.mismatches)}</p>
          <h4>Top-k logits</h4>
          <p class="hint">First divergence: {text(d.logits?.first_divergence)} · Rank Δ = candidate − baseline</p>
          {#if result.tokens.length}
            <label class="field">
              <span>Top-k cutoff</span>
              <select bind:value={k}>
                {#each [1, 2, 3, 5, 10, 20, 50, 100] as cutoff}<option value={cutoff}>Top {cutoff}</option>{/each}
              </select>
            </label>
            <p class="hint">Coverage may be incomplete. Membership compares supplied ranks from 1 to {k} at each step. A missing rank does not imply an exit.</p>
            <p>Numeric mismatches: {result.compared ? `${result.mismatches} of ${result.compared} comparable logits` : 'Unavailable'}</p>
            {#snippet tokens()}
              {#each result.tokens as t}
                <tr class:changed={t.error > 0 || !!t.rankChange}>
                  <td>{text(t.step)}</td><td><code>{text(t.token)}</code></td><td>{t.membership}</td>
                  <td>{text(t.baseline)}</td><td>{text(t.candidate)}</td>
                  <td>{text(t.error)}</td><td>{text(t.baseline_rank)}</td>
                  <td>{text(t.candidate_rank)}</td><td>{text(t.rankChange)}</td>
                </tr>
              {/each}
            {/snippet}
            {@render grid('Top-k logits', ['Step', 'Token', `Top ${k}`, 'Baseline', 'Candidate', 'Absolute error', 'Base rank', 'New rank', 'Rank Δ'], tokens)}
          {:else}
            <p class="hint">Token evidence unavailable.</p>
          {/if}
        {:else if view === 'GPU timeline'}
          <h4>GPU timeline</h4>
          {#if d.telemetry?.length}
            <LoomTimeline samples={d.telemetry} />
          {:else}
            <p class="hint">GPU telemetry unavailable.</p>
          {/if}
          <h4>Kernel resources</h4>
          {#snippet usage()}
            {#each resources as [key, label]}
              {@const metric = d.resources?.[key]}
              <tr><th scope="row">{label}</th>
                <td>{text(metric?.baseline)}</td><td>{text(metric?.candidate)}</td>
                <td>{text(metric && typeof metric === 'object' ? metric.value : metric)}</td>
                <td>{text(metric?.kind ?? d.resources?.source)}</td>
              </tr>
            {/each}
          {/snippet}
          {@render grid('Kernel resources', ['Resource', 'Baseline', 'Candidate', 'Reported', 'Source'], usage)}
        {:else}
          {#each [['Compiler', d.compiler], ['ISA', d.isa]] as [label, comparison]}
            {@const a = lines(comparison?.baseline)}
            {@const b = lines(comparison?.candidate)}
            <h4>{label} · line comparison</h4>
            {#if a.length || b.length}
              <p class="hint">Source: {text(comparison?.source)}</p>
              {#snippet diff()}
                {#each Array(Math.max(a.length, b.length)) as _, i}
                  {@const changed = a.length && b.length && a[i] !== b[i]}
                  <tr class:changed={!!changed}>
                    <th scope="row">{i + 1}{changed ? ' Δ' : ''}</th>
                    <td><code>{a[i] ?? (a.length ? 'No line' : 'Unavailable')}</code></td>
                    <td><code>{b[i] ?? (b.length ? 'No line' : 'Unavailable')}</code></td>
                  </tr>
                {/each}
              {/snippet}
              {@render grid(`${label} line comparison`, ['Line', 'Baseline', 'Candidate'], diff)}
            {:else}
              <p class="hint">{label} evidence unavailable.</p>
            {/if}
          {/each}
        {/if}
      {/key}
      {#if d.evidence}
        <button class="btn" type="button" onclick={() => source.focus()}>Focus source evidence</button>
      {/if}
      <details class="disclosure">
        <summary>Run artifacts · {run.artifacts?.length ?? 0}</summary>
        <div class="dbody">
          {#each run.artifacts ?? [] as artifact}
            <p><code class="reference">{text(artifact.name)}</code> · Bytes: {text(artifact.bytes)}<br />
              <span class="hint">SHA-256: <code class="reference">{text(artifact.sha256)}</code></span></p>
          {:else}
            <p class="hint">No artifact references available.</p>
          {/each}
        </div>
      </details>
    {/if}
  {/if}
</section>

<style>
  .loom, .selectors { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--gap-in); min-width: 0; }
  .loom { overflow-wrap: anywhere; font-size: var(--fs-sm); }
  .selectors { grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr)); }
  .seg { justify-self: start; flex-wrap: wrap; }
  h3, h4, p { margin: 0; }
  h3, h4 { font-size: var(--fs-md); }
  h4 { margin-top: var(--s-1); }
  code { font-family: var(--font-mono); white-space: pre-wrap; }
  .reference { user-select: all; color: var(--text); }
  .scrollbox { overflow: auto; max-height: 24rem; border: 1px solid var(--line); border-radius: var(--r-md); font-variant-numeric: tabular-nums; }
  .scrollbox:focus-visible { outline: 2px solid var(--focus); outline-offset: 2px; }
  /* Keep the headings attached to the values, even on narrow screens. */
  @media (max-width: 640px) {
    .loom :global(table.data) { display: table; }
    .loom :global(table.data thead) { position: static; clip: auto; width: auto; height: auto; overflow: visible; }
    .loom :global(table.data tbody) { display: table-row-group; }
    .loom :global(table.data tr) { display: table-row; }
    .loom :global(table.data td), .loom :global(table.data th[scope='row']) {
      display: table-cell; width: auto; white-space: nowrap; padding: var(--s-1) var(--s-2);
    }
  }
  table.data td, table.data th { padding: var(--s-1) var(--s-2); }
  table.data tbody th { font-weight: 500; }
  .changed { background: var(--warn-bg); }
  .btn { justify-self: start; }
  p:focus { outline: 2px solid var(--focus); outline-offset: 2px; }
  td code { display: block; min-width: 8em; max-width: 48em; }
</style>
