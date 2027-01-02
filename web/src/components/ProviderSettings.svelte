<script>
  import {onMount, untrack} from 'svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  // Per-provider request settings (t_98795a07): everything the controller lets an operator set on a
  // provider record that is not a credential — custom headers, request timeout, retries and backoff,
  // per-model context windows, modalities and reasoning effort, local TLS verification, the
  // models.dev catalogue key and the manual model list. One draft, one PUT: the panel sends every
  // field it shows, so what the operator sees is what is stored (PUT preserves omitted fields and
  // clears an explicit null or empty value). Validation mirrors crates/harness/src/provider_config.rs;
  // the controller still decides. Model ids come from a searchable list of the provider's known
  // models — never typed by hand — except in the manual model list, which is the path for a local
  // server that does not list its models.
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import {api, put, enc} from '../lib/api.js';
  import {discoveredModels} from '../lib/capabilities.js';
  import {
    REASONING_EFFORT_LEVELS, KNOWN_MODALITIES, MAX_REQUEST_TIMEOUT_SECS, MAX_PROVIDER_RETRIES,
    MAX_RETRY_BASE_DELAY_MS, RESERVED_HEADER_NAMES,
    headerNameProblem, headerValueProblem, headerDuplicateProblem,
    timeoutProblem, retriesProblem, retryDelayProblem, contextWindowProblem, modelEntryProblem,
    canonical, settingsDraft, settingsPayload, settingsDirty, stampOf,
  } from '../lib/provider-settings.js';

  let {provider, onsaved} = $props();
  const uid = $props.id();
  const putNeed = $derived(need('PUT', `/providers/${enc(provider.id)}`));
  const locked = $derived(ui.busy || !!putNeed);
  const local = $derived(provider.kind === 'local');

  // A draft without edits follows the stored settings (a reload, another tab, a model refresh). An edited
  // one stays, and `base` is the record that it started from: the save compares it with the stored one.
  let draft = $state(settingsDraft(provider)), base = $state.raw(provider), conflict = $state.raw(null);
  let err = $state('');
  $effect(() => {
    const now = provider;
    untrack(() => {
      if (now === base) return;
      if (now.id !== base.id || (!settingsDirty(base, draft) && stampOf(now) !== stampOf(base))) restart(now);
      else if (stampOf(now) === stampOf(base)) base = now;
    });
  });
  function restart(record) {
    base = record; draft = settingsDraft(record); err = ''; conflict = null; pickCtx = ''; pickMod = ''; pickEff = ''; newModel = '';
  }
  const LABELS = {headers: 'Custom headers', request_timeout_secs: 'Request timeout', max_retries: 'Maximum retries', retry_base_delay_ms: 'Retry delay', context_windows: 'Context windows', modalities: 'Input modalities',
    reasoning_effort: 'Reasoning effort', models_dev_provider: 'Price catalogue key', tls_skip_verify: 'Skip certificate check', models: 'Model list'};
  const shownRows = ({field, value}) => (field === 'headers' ? value.map(r => `${r.name}: ${r.value}`).join('\n') : ['context_windows', 'modalities', 'reasoning_effort'].includes(field)
    ? value.map(r => `${r.model}: ${r.window ?? r.level ?? r.kinds.join(', ')}`).join('\n') : undefined);
  function useNewer() { if (allowDiscard({label: `request settings of ${provider.name}`, dirty: () => dirty, discard: () => {}})) restart(base); }

  // Known model ids for the per-model pickers: the provider's list without capability markers.
  // This reads the draft, so a model added to the manual list can be configured before the same save.
  const knownModels = $derived(discoveredModels(draft.models));
  const free = (rows) => knownModels.filter(m => !rows.some(r => r.model === m)).map(m => ({value: m, label: m}));
  const ctxOptions = $derived(free(draft.context_windows));
  const modOptions = $derived(free(draft.modalities));
  const effOptions = $derived(free(draft.reasoning_effort));
  let pickCtx = $state(''), pickMod = $state(''), pickEff = $state(''), newModel = $state('');

  // Inline validation, mirroring the controller. An untouched empty header row shows nothing.
  const headerProblems = $derived(draft.headers.map((row, i) => {
    const empty = !row.name && row.value === '';
    return {
      name: empty ? '' : headerNameProblem(row.name) || headerDuplicateProblem(row.name, draft.headers, i),
      value: empty ? '' : headerValueProblem(row.value),
    };
  }));
  const nums = $derived({
    timeout: timeoutProblem(draft.request_timeout_secs),
    retries: retriesProblem(draft.max_retries),
    delay: retryDelayProblem(draft.retry_base_delay_ms),
  });
  const ctxProblems = $derived(draft.context_windows.map(r => contextWindowProblem(r.window)));
  const modProblems = $derived(draft.modalities.map(r => (r.kinds.length ? '' : 'Choose at least one input modality, or remove the row.')));
  const effProblems = $derived(draft.reasoning_effort.map(r => (REASONING_EFFORT_LEVELS.includes(r.level) ? '' : 'Choose a reasoning effort level, or remove the row.')));
  const modelAddProblem = $derived(newModel === '' ? '' : modelEntryProblem(newModel, draft.models));
  const extraModalities = row => row.kinds.filter(k => !KNOWN_MODALITIES.includes(k));
  const broken = $derived(
    headerProblems.some(p => p.name || p.value) || Object.values(nums).some(Boolean)
    || ctxProblems.some(Boolean) || modProblems.some(Boolean) || effProblems.some(Boolean));
  const dirty = $derived(settingsDirty(base, draft));
  onMount(() => registerDraft({scope: 'view', get label() { return `request settings of ${provider.name}`; }, dirty: () => !putNeed && dirty, discard: () => restart(provider)}));

  async function save() {
    if (locked || !dirty || broken) return;
    err = '';
    const ok = await submit(async () => {
      const id = provider.id, form = $state.snapshot(draft);
      let row = null;
      try {
        const done = await saveOver({what: 'provider', form, original: settingsDraft(base), normal: canonical, write: () => put(`/providers/${enc(id)}`, settingsPayload(row, form)),
          read: async () => { row = (await api('/providers')).find(p => p.id === id); return row ? {form: settingsDraft(row), row} : null; }});
        restart(done.result ?? done.stored.row);
      } catch (e) {
        if (e.newer && provider.id === id) { base = e.newer.row; draft = e.newer.form; conflict = conflictRows(e.newer.changes, LABELS, shownRows); }
        throw e;
      }
      await onsaved?.();
    }, `Request settings of ${provider.name} saved.`, provider.name);
    if (!ok) err = ui.failure;
  }
  function addModel() {
    const id = newModel.trim();
    if (!id || modelEntryProblem(id, draft.models)) return;
    draft = {...draft, models: [...draft.models, id]};
    newModel = '';
  }
</script>

<details class="disclosure" data-ps={provider.id}>
  <summary>Request settings</summary>
  <div class="dbody">
    <p class="hint"><b>These settings change how the controller talks to this provider.</b> They are
      sent with every request to this endpoint and are not secrets: this page shows every value it
      stores.<InfoNote topic="request settings">The controller applies custom headers to every
      inference and discovery request. The timeout, retry and backoff settings bound how long the
      controller waits and how often it tries again. Per-model context windows, modalities and
      reasoning effort are recorded per model; discovery fills the first two from the endpoint's
      listing. TLS verification can be skipped for a local server with a self-signed certificate.
      None of this is a credential: a key stays encrypted and is never shown.</InfoNote></p>

    <fieldset class="ps-sec" data-pg-permodel>
      <legend>Per-model settings</legend>
      {#if !knownModels.length}
        <p class="note warn slim" role="note" data-ps-no-models><b>This provider has no known models
          yet.</b> Per-model settings need a model: add one to the model list below — the path for a
          local server that does not list its models — or use Refresh models on the card. Discovery
          fills context windows and modalities from the endpoint's listing.</p>
      {/if}

      <div class="ps-block" data-ctx>
        <p class="ps-h">Context windows <span class="faint xs">tokens, per model</span></p>
        {#each draft.context_windows as row, i (row.model)}
          <div class="ps-row" data-ctx-row={row.model}>
            <code class="wrap-any">{row.model}</code>
            <label class="field ps-num"><span class="sr">Context window of {row.model} in tokens</span>
              <input type="text" inputmode="numeric" autocomplete="off" bind:value={draft.context_windows[i].window}
                disabled={locked} aria-invalid={ctxProblems[i] ? 'true' : undefined}
                aria-describedby={ctxProblems[i] ? `${uid}-ctxp-${i}` : undefined} data-ctx-input={row.model}></label>
            <button type="button" class="btn small" disabled={locked} onclick={() => (draft.context_windows = draft.context_windows.filter((_, j) => j !== i))}
              aria-label="Remove the context window of {row.model}" data-ctx-remove={row.model}>Remove</button>
          </div>
          {#if ctxProblems[i]}<p class="hint err xs" id="{uid}-ctxp-{i}" data-ctx-problem={row.model}>{ctxProblems[i]}</p>{/if}
        {/each}
        {#if knownModels.length}
          <Combo label="Set a context window for" bind:value={pickCtx} options={ctxOptions} disabled={locked}
            placeholder="Search models" empty="Every known model already has an entry."
            onchange={v => { pickCtx = ''; if (v && !draft.context_windows.some(r => r.model === v)) draft = {...draft, context_windows: [...draft.context_windows, {model: v, window: ''}]}; }} />
        {/if}
      </div>

      <div class="ps-block" data-mod>
        <p class="ps-h">Input modalities <span class="faint xs">per model</span></p>
        {#each draft.modalities as row, i (row.model)}
          {@const extras = extraModalities(row)}
          <div class="ps-row ps-row-wrap" data-mod-row={row.model}>
            <code class="wrap-any">{row.model}</code>
            <div class="ps-checks" role="group" aria-label="Input modalities of {row.model}">
              {#each KNOWN_MODALITIES as kind (kind)}
                <label class="check"><input type="checkbox" checked={row.kinds.includes(kind)} disabled={locked}
                  onchange={e => { const on = e.currentTarget.checked; draft = {...draft, modalities: draft.modalities.map((r, j) => j === i ? {...r, kinds: on ? [...r.kinds, kind] : r.kinds.filter(k => k !== kind)} : r)}; }}
                  data-mod-check={row.model + ':' + kind}> {kind}</label>
              {/each}
              {#each extras as kind (kind)}
                <span class="chip-sel"><span>{kind} (recorded)</span>
                  <button type="button" class="x" disabled={locked} aria-label="Remove the recorded modality {kind} of {row.model}"
                    onclick={() => (draft = {...draft, modalities: draft.modalities.map((r, j) => j === i ? {...r, kinds: r.kinds.filter(k => k !== kind)} : r)})}
                    data-mod-extra={row.model + ':' + kind}>x</button></span>
              {/each}
            </div>
            <button type="button" class="btn small" disabled={locked} onclick={() => (draft.modalities = draft.modalities.filter((_, j) => j !== i))}
              aria-label="Remove the modalities of {row.model}" data-mod-remove={row.model}>Remove</button>
          </div>
          {#if modProblems[i]}<p class="hint err xs" data-mod-problem={row.model}>{modProblems[i]}</p>{/if}
        {/each}
        {#if knownModels.length}
          <Combo label="Record modalities for" bind:value={pickMod} options={modOptions} disabled={locked}
            placeholder="Search models" empty="Every known model already has an entry."
            onchange={v => { pickMod = ''; if (v && !draft.modalities.some(r => r.model === v)) draft = {...draft, modalities: [...draft.modalities, {model: v, kinds: []}]}; }} />
        {/if}
        <p class="hint xs">Discovery records any values the endpoint reports. Values outside this list
          stay visible as recorded and can be removed.</p>
      </div>

      <div class="ps-block" data-eff>
        <p class="ps-h">Reasoning effort <span class="faint xs">per model</span></p>
        {#each draft.reasoning_effort as row, i (row.model)}
          <div class="ps-row" data-eff-row={row.model}>
            <code class="wrap-any">{row.model}</code>
            <label class="field ps-num"><span class="sr">Reasoning effort level of {row.model}</span>
              <select bind:value={draft.reasoning_effort[i].level} disabled={locked}
                aria-invalid={effProblems[i] ? 'true' : undefined} data-eff-select={row.model}>
                <option value="">Choose a level</option>
                {#each REASONING_EFFORT_LEVELS as level (level)}<option value={level}>{level}</option>{/each}
              </select></label>
            <button type="button" class="btn small" disabled={locked} onclick={() => (draft.reasoning_effort = draft.reasoning_effort.filter((_, j) => j !== i))}
              aria-label="Remove the reasoning effort of {row.model}" data-eff-remove={row.model}>Remove</button>
          </div>
          {#if effProblems[i]}<p class="hint err xs" data-eff-problem={row.model}>{effProblems[i]}</p>{/if}
        {/each}
        {#if knownModels.length}
          <Combo label="Set a reasoning effort for" bind:value={pickEff} options={effOptions} disabled={locked}
            placeholder="Search models" empty="Every known model already has an entry."
            onchange={v => { pickEff = ''; if (v && !draft.reasoning_effort.some(r => r.model === v)) draft = {...draft, reasoning_effort: [...draft.reasoning_effort, {model: v, level: ''}]}; }} />
        {/if}
        <p class="hint xs">The controller records and validates the level. The vendor request adapters
          do not translate a level into a provider parameter yet, so it does not change model
          behaviour today.</p>
      </div>
    </fieldset>

    <fieldset class="ps-sec" data-hdrs>
      <legend>Custom request headers</legend>
      {#each draft.headers as row, i}
        <div class="ps-row ps-row-wrap" data-hdr-row={i}>
          <label class="field"><span class="sr">Header name {i + 1}</span>
            <input type="text" autocomplete="off" spellcheck="false" placeholder="Name, for example X-Team"
              bind:value={draft.headers[i].name} disabled={locked}
              aria-invalid={headerProblems[i]?.name ? 'true' : undefined}
              aria-describedby={headerProblems[i]?.name ? `${uid}-hdrn-${i}` : undefined} data-hdr-name={i}></label>
          <label class="field"><span class="sr">Header value {i + 1}</span>
            <input type="text" autocomplete="off" spellcheck="false" placeholder="Value"
              bind:value={draft.headers[i].value} disabled={locked}
              aria-invalid={headerProblems[i]?.value ? 'true' : undefined}
              aria-describedby={headerProblems[i]?.value ? `${uid}-hdrv-${i}` : undefined} data-hdr-value={i}></label>
          <button type="button" class="btn small" disabled={locked} onclick={() => (draft.headers = draft.headers.filter((_, j) => j !== i))}
            aria-label="Remove header {i + 1}" data-hdr-remove={i}>Remove</button>
        </div>
        {#if headerProblems[i]?.name}<p class="hint err xs" id="{uid}-hdrn-{i}" data-hdr-problem={i}>{headerProblems[i].name}</p>{/if}
        {#if headerProblems[i]?.value}<p class="hint err xs" id="{uid}-hdrv-{i}" data-hdr-value-problem={i}>{headerProblems[i].value}</p>{/if}
      {/each}
      <div class="cluster"><button type="button" class="btn small" disabled={locked} onclick={() => (draft.headers = [...draft.headers, {name: '', value: ''}])}
        data-hdr-add>Add header</button>
        <span class="faint xs">The controller sets {RESERVED_HEADER_NAMES.join(', ')} itself; a custom
          header cannot replace one. Values are not secrets: they are sent with every request and this
          page shows them.</span></div>
    </fieldset>

    <fieldset class="ps-sec" data-net>
      <legend>Timeout and retries</legend>
      <div class="ps-nums">
        <label class="field ps-num"><span>Request timeout (seconds)</span>
          <input type="text" inputmode="numeric" autocomplete="off" bind:value={draft.request_timeout_secs}
            disabled={locked} aria-invalid={nums.timeout ? 'true' : undefined}
            aria-describedby={nums.timeout ? `${uid}-timeout-p` : `${uid}-timeout-h`} data-timeout></label>
        {#if nums.timeout}<p class="hint err xs" id="{uid}-timeout-p" data-timeout-problem>{nums.timeout}</p>
        {:else}<p class="hint xs" id="{uid}-timeout-h">1 to {MAX_REQUEST_TIMEOUT_SECS}. Empty keeps the
          default for each kind of request: 10 s for discovery, 120 s for completion, 900 s for
          streaming.</p>{/if}
        <label class="field ps-num"><span>Max retries</span>
          <input type="text" inputmode="numeric" autocomplete="off" bind:value={draft.max_retries}
            disabled={locked} aria-invalid={nums.retries ? 'true' : undefined}
            aria-describedby={nums.retries ? `${uid}-retries-p` : `${uid}-retries-h`} data-retries></label>
        {#if nums.retries}<p class="hint err xs" id="{uid}-retries-p" data-retries-problem>{nums.retries}</p>
        {:else}<p class="hint xs" id="{uid}-retries-h">0 to {MAX_PROVIDER_RETRIES} extra attempts after
          the first, for transport failures and HTTP 429 or 5xx answers. Empty or 0 means one
          attempt.</p>{/if}
        <label class="field ps-num"><span>Retry base delay (milliseconds)</span>
          <input type="text" inputmode="numeric" autocomplete="off" bind:value={draft.retry_base_delay_ms}
            disabled={locked} aria-invalid={nums.delay ? 'true' : undefined}
            aria-describedby={nums.delay ? `${uid}-delay-p` : `${uid}-delay-h`} data-delay></label>
        {#if nums.delay}<p class="hint err xs" id="{uid}-delay-p" data-delay-problem>{nums.delay}</p>
        {:else}<p class="hint xs" id="{uid}-delay-h">0 to {MAX_RETRY_BASE_DELAY_MS}. The first wait
          between attempts; each later attempt doubles it, capped at 30 s. Empty means 500 ms when
          retries are on.</p>{/if}
      </div>
      {#if local}
        <label class="check ps-tls" data-tls-wrap><input type="checkbox" bind:checked={draft.tls_skip_verify}
          disabled={locked} data-tls> Skip TLS certificate verification</label>
        <p class="note bad slim" role="note" data-tls-note><b>Danger:</b> the controller does not check
          the endpoint's certificate, so a host on the network can answer as the endpoint without
          being noticed. Use it only for a local server with a self-signed certificate.</p>
      {/if}
    </fieldset>

    <fieldset class="ps-sec" data-mdp-sec>
      <legend>Price catalogue key</legend>
      <label class="field"><span>models.dev provider key (optional)</span>
        <input type="text" autocomplete="off" spellcheck="false" placeholder="None"
          bind:value={draft.models_dev_provider} disabled={locked} data-mdp></label>
      <p class="hint xs">The explicit provider key in the models.dev price catalogue, when this
        provider's models are listed under a provider key there. Empty means none.</p>
    </fieldset>

    <fieldset class="ps-sec" data-models>
      <legend>Model list</legend>
      <p class="note warn slim" role="note" data-models-caveat><b>A model refresh replaces this
        list</b> with what the endpoint reports. Entries added here are lost when the endpoint lists
        its own models.</p>
      {#if draft.models.length}
        <ul class="plain ps-models" aria-label="Models of {provider.name}">
          {#each draft.models as entry, i}
            {@const marker = entry.startsWith('capability:')}
            <li class="ps-row" data-model-row={entry}>
              <code class="wrap-any">{entry}</code>
              {#if marker}<span class="badge plain" data-model-marker={entry}>capability — set under Capabilities</span>{/if}
              <button type="button" class="btn small" disabled={locked} onclick={() => (draft.models = draft.models.filter((_, j) => j !== i))}
                aria-label="Remove {entry} from the model list" data-model-remove={entry}>Remove</button>
            </li>
          {/each}
        </ul>
      {:else}
        <p class="hint xs" data-models-empty>No models are listed for this provider.</p>
      {/if}
      <div class="ps-row ps-row-wrap">
        <label class="field"><span class="sr">New model name</span>
          <input type="text" autocomplete="off" spellcheck="false" placeholder="Model name served by the endpoint"
            bind:value={newModel} disabled={locked} aria-invalid={modelAddProblem ? 'true' : undefined}
            aria-describedby={modelAddProblem ? `${uid}-model-p` : undefined} data-model-add-input></label>
        <button type="button" class="btn small" disabled={locked || !newModel.trim() || !!modelEntryProblem(newModel, draft.models)}
          onclick={addModel} data-model-add>Add model</button>
      </div>
      {#if modelAddProblem}<p class="hint err xs" id="{uid}-model-p" data-model-add-problem>{modelAddProblem}</p>{/if}
      <p class="hint xs">For a local server that does not list its models, type the model name the
        server serves. This is the only place a model name is typed by hand.</p>
    </fieldset>

    {#if conflict}{#key conflict}<EditConflict what="provider" save="Save request settings" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
    <div class="cluster">
      <button type="button" class="btn primary" disabled={locked || !dirty || broken} onclick={save} data-ps-save>Save request settings</button>
      {#if dirty}<button type="button" class="btn ghost" disabled={locked} onclick={() => restart(base)} data-ps-reset>Discard changes</button>{/if}
      <RoleNeed need={putNeed} what="saving request settings" />
      {#if dirty && !broken}<span class="faint xs">Unsaved changes</span>{/if}
    </div>
    {#if broken}<p class="hint" role="status">Not ready: fix the marked fields above.</p>{/if}
    {#if err}<p class="note bad" role="alert" data-ps-error>{err}</p>{/if}
  </div>
</details>

<style>
  .ps-sec { margin-top: var(--s-2); padding-top: var(--s-2); border-top: 1px solid var(--line-soft); min-width: 0; }
  .ps-sec > legend { padding: 0; font-size: var(--fs-sm); font-weight: 600; color: var(--text); }
  .ps-block { margin-top: var(--s-2); min-width: 0; }
  .ps-h { margin: 0 0 var(--s-1); font-size: var(--fs-sm); font-weight: 500; color: var(--text-2); }
  .ps-row { display: flex; flex-wrap: wrap; align-items: center; gap: var(--s-2); min-width: 0; margin-bottom: var(--s-1); }
  .ps-row-wrap { align-items: flex-start; }
  .ps-row .field { margin: 0; min-width: 0; }
  .ps-row code { min-width: 0; overflow-wrap: anywhere; }
  .ps-checks { display: flex; flex-wrap: wrap; gap: var(--s-1) var(--s-2); min-width: 0; }
  .ps-nums { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr)); gap: var(--s-2); min-width: 0; }
  .ps-num { max-width: 260px; }
  .ps-tls { margin-top: var(--s-2); }
  .ps-models { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--s-1); margin: 0 0 var(--s-2); }
  .ps-models li { margin: 0; }
</style>