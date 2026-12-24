<script>
  import {onMount, untrack} from 'svelte';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {api, enc, post, put, del} from '../lib/api.js';
  import {ui, need, refreshBoard, selectCard, submit, isBusy, goTo} from '../lib/store.svelte.js';
  import {initialParameters, parameterInput, parameterOptions, RECIPE_TEMPLATE, RECIPE_DOC_URL} from '../lib/recipes.js';
  import {redactText} from '../lib/format.js';
  import {localAndUtc, intervalExample} from '../lib/scheduleTime.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import RoleNeed from './RoleNeed.svelte';

  const path = $derived(`/projects/${enc(ui.project)}/recipes`);
  const role = $derived(need('POST', path));
  let list = $state(null), error = $state(''), absent = $state(false), schedules = $state(null), scheduleError = $state('');
  let name = $state(''), detail = $state(null), detailError = $state(''), refs = $state(null), refsError = $state('');
  let fields = $state({}), source = $state(''), editor = $state(''), editorResult = $state('');
  let conflict = $state.raw(null), actionError = $state(''), result = $state(null), interval = $state(3600);
  let listToken = 0, detailToken = 0;
  const schema = $derived(detail?.recipe.parameters ?? {});
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('recipes', () => ({recipe: detail?.recipe.name, version: detail?.recipe.version, excerpt: detail?.recipe.description}));
  const nextExample = $derived(intervalExample(interval, Date.now()));
  const form = $derived(parameterInput(schema, fields, refs));
  const options = $derived((list ?? []).map(row => ({value: row.name, label: row.name, sub: row.error || row.description})));

  async function load(base) {
    const token = ++listToken;
    error = ''; absent = false; scheduleError = '';
    const current = () => token === listToken && base === path;
    await Promise.all([
      api(base).then(r => { if (current()) list = r.recipes; }).catch(e => {
        if (current()) { error = e.message; absent = e.status === 404; }
      }),
      api(`${base}/schedules`).then(r => { if (current()) schedules = r; }).catch(e => {
        if (current() && e.status !== 404) scheduleError = e.message;
      })
    ]);
  }

  const recipeDraft = {
    scope: 'view', label: 'recipe',
    dirty: () => !!editor && source !== (editor === 'new' ? RECIPE_TEMPLATE : detail?.source),
    discard: () => { editor = ''; source = ''; }
  };
  onMount(() => registerDraft(recipeDraft));
  let pickerGeneration = $state(0);
  async function choose(value) {
    // Combo updates its displayed choice before notifying the parent.
    if (!allowDiscard(recipeDraft)) { pickerGeneration++; return; }
    name = value; detail = null; refs = null; detailError = ''; refsError = '';
    actionError = ''; result = null; editor = ''; editorResult = '';
    const token = ++detailToken, base = path;
    if (!value) return;
    const current = () => token === detailToken && base === path;
    const jobs = [api(`${base}/${enc(value)}`).then(row => {
      if (current()) { detail = row; fields = initialParameters(row.recipe.parameters); }
    }).catch(e => { if (current()) detailError = e.message; })];
    if (!role) jobs.push(api(`${base}/references`).then(r => { if (current()) refs = r; })
      .catch(e => { if (current()) refsError = e.message; }));
    await Promise.all(jobs);
  }

  $effect(() => {
    const project = ui.project, base = path;
    untrack(() => {
      choose(''); list = null; schedules = null;
      if (project) load(base);
    });
    return () => { ++listToken; ++detailToken; };
  });

  // 1.06: scoped keys. Actions on one recipe hold `recipe:<project>:<name>` (the editor holds its own key), and a schedule
  // holds `recipe-schedule:<id>`. A recipe run that lasts minutes does not block the board, other recipes or the polls; a second
  // press on the same target starts nothing.
  const recipeKey = (base, id) => `recipe:${base}:${id || 'new'}`;
  const scheduleKey = id => `recipe-schedule:${id}`;
  const recipeBusy = $derived(isBusy(recipeKey(path, name)));
  const editorBusy = $derived(isBusy(recipeKey(path, editor === 'new' ? '' : name)));
  async function act(operation, message, key, label) {
    const base = path, id = name;
    if (isBusy(key)) return false;
    actionError = ''; result = null;
    let failure = 'This recipe already has an action in progress. Wait for it to finish.';
    const done = await submit(async () => {
      failure = '';
      try { return await operation(); } catch (e) { failure = e.conflict ? '' : e.message; throw e; }
    }, message, id || 'Recipes', {key, label});
    if (!done && base === path && id === name) actionError = failure;
    return done;
  }
  function launch(start) {
    if (form.problem || role || !detail) return;
    const base = path, id = name;
    act(async () => {
      const data = await post(`${base}/${enc(id)}/run`, {parameters: form.parameters, hash: detail.hash, start}, 600000);
      if (base === path && id === name) result = data;
      await refreshBoard();
      return data;
    }, data => data.outcome?.error ? 'Recipe card created; see its run result.' : 'Recipe card created.',
    recipeKey(base, id), start ? `Running recipe ${id}` : `Creating draft card from ${id}`);
  }
  function createSchedule() {
    if (form.problem || !Number.isInteger(interval) || interval < 1 || role) return;
    const base = path, id = name;
    act(async () => {
      await post(`${base}/${enc(id)}/schedule`, {parameters: form.parameters, kind: {type: 'interval', seconds: interval}, hash: detail.hash});
      if (base === path) await load(base);
    }, 'Recipe schedule created.', recipeKey(base, id), `Scheduling recipe ${id}`);
  }
  function changeSchedule(schedule, action) {
    const base = path, endpoint = `${base}/schedules/${enc(schedule.id)}/${action}`;
    act(async () => {
      const r = action === 'delete' ? await del(endpoint) : await post(endpoint, {enabled: !schedule.enabled}, 600000);
      if (action === 'run' && r.ok === false) throw new Error(r.detail);
      if (base === path) await load(base);
    }, action === 'delete' ? 'Schedule deleted.' : action === 'run' ? 'Schedule ran.' : 'Schedule updated.',
    scheduleKey(schedule.id), `${action === 'delete' ? 'Deleting' : action === 'run' ? 'Running' : 'Updating'} schedule for ${schedule.target.name}`);
  }
  function edit(mode) {
    if (!allowDiscard(recipeDraft)) return;
    editor = mode; conflict = null; editorResult = ''; actionError = '';
    source = mode === 'new' ? RECIPE_TEMPLATE : detail.source;
  }
  // The save sends the whole recipe without a version, so it is compared with the stored one first.
  async function putRecipe(base, id, payload) {
    try {
      const done = await saveOver({what: 'recipe', form: payload, original: {source: detail.source}, write: () => put(`${base}/${enc(id)}`, payload),
        read: async () => { const row = await api(`${base}/${enc(id)}`).catch(e => { if (e.status === 404) return null; throw e; }); return row && {form: {source: row.source}, row}; }});
      return done.result ?? done.stored.row;
    } catch (e) {
      if (e.newer && base === path && name === id && editor === 'edit') { detail = e.newer.row; fields = initialParameters(detail.recipe.parameters); conflict = conflictRows(e.newer.changes, {source: 'Recipe'}); }
      throw e;
    }
  }
  const useNewer = () => { if (allowDiscard({...recipeDraft, discard: () => {}})) { source = detail.source; conflict = null; } };
  function save(validate) {
    const base = path, mode = editor, id = mode === 'new' ? '' : name;
    act(async () => {
      const payload = {source};
      const row = validate ? await post(`${base}/validate`, payload) :
        mode === 'new' ? await post(base, payload) : await putRecipe(base, id, payload);
      if (base !== path || editor !== mode || (id && name !== id) || source !== payload.source) return;
      if (validate) { editorResult = `Valid: ${row.recipe.name} v${row.recipe.version}`; return; }
      await load(base);
      if (base !== path || editor !== mode || (id && name !== id) || source !== payload.source) return;
      editor = '';
      await choose(row.recipe.name);
    }, validate ? 'Recipe validated.' : 'Library recipe saved.', recipeKey(base, id), validate ? 'Validating recipe' : `Saving recipe ${id || 'draft'}`);
  }
  function inspect(id) {
    ui.view = 'board';
    selectCard(id);
  }
</script>

<div class="stack" data-recipes>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Recipes</h2><InfoNote topic="recipes">The controller runs these versioned workflows on cards. A run keeps the exact recipe it started with.</InfoNote></div>
  {#if !ui.project}<NoProject text="Choose a project to see its recipes." />
  {:else}
    <section class="panel">
      <header><h2>Recipe catalog</h2><div class="cluster">
        <button class="btn small" onclick={() => load(path)}>Refresh</button>
        <button class="btn small primary" disabled={!!role || absent} onclick={() => edit('new')}>New library recipe</button>
      </div></header>
      <div class="body">
        <RoleNeed need={role} what="running or managing recipes" />
        {#if error}<div class="note" class:warn={absent} class:bad={!absent} role={absent ? 'status' : 'alert'}>{error} <button class="btn small" onclick={() => load(path)}>Retry</button></div>
        {:else if list === null}<p class="hint" role="status">Loading recipes…</p>
        {:else if list.length === 0}<p class="hint">No recipes. Add a library recipe or put a TOML file in <code>.entropy/recipes/</code>.</p>
        {:else}{#key pickerGeneration}<Combo label="Recipe" {options} value={name} onchange={choose} placeholder="Search recipes" />{/key}{/if}
        {#if detailError}<p class="note bad" role="alert">{detailError}</p>
        {:else if name && !detail}<p class="hint" role="status">Loading recipe…</p>{/if}
      </div>
    </section>
    {#if actionError}<p class="note bad" role="alert" data-row-error>{actionError}</p>{/if}
    {#if editor}
      <section class="panel"><header><h2>{editor === 'new' ? 'New library recipe' : 'Edit library recipe'}</h2>
        <button class="btn small" onclick={() => { if (allowDiscard(recipeDraft)) editor = ''; }}>Close editor</button>
      </header><div class="body form">
        {#if editor === 'new'}<p class="hint" data-recipe-template>The editor starts with an example recipe that has two parameters. Change it, then press Validate. <a href={RECIPE_DOC_URL} target="_blank" rel="noreferrer">Read the recipe format</a>.</p>{/if}
        <label class="field"><span>Recipe TOML</span><textarea rows="12" bind:value={source} spellcheck="false"></textarea></label>
        {#if editorResult}<p class="note ok" role="status">{editorResult}</p>{/if}
        {#if conflict}{#key conflict}<EditConflict what="recipe" save="Save recipe" rows={conflict} disabled={editorBusy} onuse={useNewer} />{/key}{/if}
        <div class="cluster">
          <button class="btn" disabled={!source.trim() || editorBusy || !!role} onclick={() => save(true)}>Validate</button>
          <button class="btn primary" disabled={!source.trim() || editorBusy || !!role} onclick={() => save(false)}>{editorBusy ? 'Working...' : 'Save recipe'}</button>
        </div>
      </div></section>
    {/if}
    {#if detail}
      <section class="panel"><header><h2 class="wrap-any">{detail.recipe.name} · v{detail.recipe.version}</h2>
        <div class="cluster">
          <button class="btn small" disabled={recipeBusy || !!role} onclick={() => act(async () => {
            const row = await post(`${path}/validate`, {source: detail.source});
            return row;
          }, 'Recipe validated.', recipeKey(path, name), `Validating recipe ${name}`)}>Validate recipe</button>
          {#if detail.origin === 'library'}<button class="btn small" disabled={recipeBusy || !!role} onclick={() => edit('edit')}>Edit library recipe</button>{/if}
        </div>
      </header><div class="body">
        <p class="wrap-any">{redactText(detail.recipe.description)}</p>
        <dl class="kv small-kv"><dt>Origin</dt><dd>{detail.origin}</dd><dt>Content hash</dt><dd><code class="wrap-any">{detail.hash}</code></dd></dl>
        <details class="disclosure"><summary>Recipe source</summary><div class="dbody">
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <pre tabindex="0" aria-label="Recipe TOML">{redactText(detail.source)}</pre></div></details>
        {#if detail.recipe.runbook}
          <div class="note info" role="status">This recipe runs on a trusted SSH host. Start its dry run in Hosts.
            <button class="btn small" onclick={() => goTo('hosts')}>Open Hosts</button>
          </div>
        {:else}
        {#if refsError}<p class="note bad" role="alert">{refsError}</p>{/if}
        <div class="split">
          {#each Object.entries(schema) as [key, spec] (key)}
            {#if ['enum', 'host', 'secret', 'bool'].includes(spec.type)}
              <Combo label={key} options={parameterOptions(spec, refs)} value={String(fields[key] ?? '')}
                disabled={!!role || recipeBusy}
                loading={['host', 'secret'].includes(spec.type) && !refs && !refsError && !role}
                empty={spec.type === 'host' ? 'No hosts in the controller list.' : spec.type === 'secret' ? 'No stored secret references.' : 'No choices.'}
                onchange={value => fields[key] = value} />
            {:else}
              <label class="field"><span>{key}</span>
                {#if spec.type === 'number'}<input type="number" step="any" bind:value={fields[key]} disabled={!!role || recipeBusy} />
                {:else}<input bind:value={fields[key]} disabled={!!role || recipeBusy} />{/if}
              </label>
            {/if}
          {/each}
        </div>
        {#if form.problem}<p class="hint bad-t" data-problem>{form.problem}</p>{/if}
        <div class="cluster">
          <button class="btn primary" disabled={!!form.problem || !!role || recipeBusy} onclick={() => launch(true)}>{recipeBusy ? 'Working...' : 'Run recipe'}</button>
          <button class="btn" disabled={!!form.problem || !!role || recipeBusy} onclick={() => launch(false)}>Create draft card</button>
        </div>
        {#if result}
          <div class="note" class:warn={!!result.outcome?.error} class:ok={!result.outcome?.error} role="status">
            {result.outcome?.error || `Recipe card: ${result.outcome?.status ?? result.card.status}.`}
            <button class="btn small" onclick={() => inspect(result.card.id)}>Open recipe card</button>
          </div>
        {/if}
        <div class="inline-form">
          <label class="field"><span>Interval in seconds</span><input type="number" min="1" step="1" bind:value={interval} disabled={!!role || recipeBusy} /></label>
          <button class="btn" disabled={!!form.problem || !!role || recipeBusy || !Number.isInteger(interval) || interval < 1} onclick={createSchedule}>Schedule recipe</button>
        </div>
        {#if nextExample}<p class="hint">Example first run for this interval: <time datetime={nextExample}>{localAndUtc(nextExample)}</time>. The interval starts when the controller creates the schedule.</p>{/if}
        {/if}
      </div></section>
    {/if}
    {#if !absent}<section class="panel"><header><h2>Recipe schedules</h2></header><div class="body">
      {#if scheduleError}<p class="note bad" role="alert">{scheduleError}</p>
      {:else if schedules === null}<p class="hint" role="status">Loading recipe schedules…</p>
      {:else if !schedules.length}<p class="hint">No recipe schedules.</p>
      {:else}<ul class="plain stack tight">
        {#each schedules as schedule (schedule.id)}
          <li class="item-card">
            <div class="between"><b>{schedule.target.name}</b><span class="badge plain">{schedule.enabled ? 'enabled' : 'disabled'}</span></div>
            <p class="hint wrap-any">Next: {#if schedule.enabled}<time datetime={schedule.next_at}>{localAndUtc(schedule.next_at)}</time>{:else}not while disabled{/if}</p>
            <div class="cluster row-acts">
              <button class="btn small" disabled={!!role || isBusy(scheduleKey(schedule.id))} onclick={() => changeSchedule(schedule, 'run')}>Run now</button>
              <button class="btn small" disabled={!!role || isBusy(scheduleKey(schedule.id))} onclick={() => changeSchedule(schedule, 'enable')}>{schedule.enabled ? 'Disable' : 'Enable'}</button>
              <ConfirmButton small label="Delete schedule" confirmLabel="Confirm delete" disabled={!!role || isBusy(scheduleKey(schedule.id))} onconfirm={() => changeSchedule(schedule, 'delete')} />
            </div>
          </li>
        {/each}
      </ul>{/if}
    </div></section>{/if}
  {/if}
</div>
