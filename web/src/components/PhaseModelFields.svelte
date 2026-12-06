<script>
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import {api} from '../lib/api.js';
  import {goTo} from '../lib/store.svelte.js';
  import {phaseKey, phaseModelOptions, targetLabel} from '../lib/phaseModels.js';

  let {model = $bindable(null), defaultField = false, planner = $bindable(null), editor = $bindable(null), summary = $bindable(null), summaryField = false, project = null, disabled = false, inherit = false, onproviders = () => goTo('settings:providers')} = $props();
  let providers = $state([]), routes = $state([]), error = $state(''), loading = $state(true);
  const options = $derived(phaseModelOptions(routes, providers, project));
  const target = value => options.find(o => o.value === value)?.target ?? null;
  async function load() {
    loading = true; error = '';
    const [p, r] = await Promise.allSettled([api('/providers'), api('/model-routes')]);
    providers = p.status === 'fulfilled' ? p.value : [];
    routes = r.status === 'fulfilled' ? r.value : [];
    error = [p, r].filter(x => x.status === 'rejected').map(x => x.reason.message).join(' ');
    loading = false;
  }
  onMount(() => { load(); });
</script>

<div class="stack tight" data-phase-model-fields>
  <div class="cluster"><b>Phase models</b><InfoNote topic="phase models">Set both models to use two phases. The planner can read files, but cannot change them. The editor receives the plan. If plan mode is on, an operator still approves the plan first.</InfoNote></div>
  <div class="split">
    {#if defaultField}<Combo label="Default model" bind:value={() => phaseKey(model), value => (model = target(value))} {options} {loading} {disabled}
      clearable={!disabled} fallback={targetLabel(model)} placeholder="Use controller routing" empty="No routes or models to choose." />{/if}
    <Combo label="Planner model" bind:value={() => phaseKey(planner), value => (planner = target(value))} {options} {loading} {disabled}
      clearable={!disabled} fallback={targetLabel(planner)} placeholder={inherit ? 'Use profile setting' : 'No planner selected'} empty="No routes or models to choose." />
    <Combo label="Editor model" bind:value={() => phaseKey(editor), value => (editor = target(value))} {options} {loading} {disabled}
      clearable={!disabled} fallback={targetLabel(editor)} placeholder={inherit ? 'Use profile setting' : 'No editor selected'} empty="No routes or models to choose." />
    {#if summaryField}<Combo label="Episode summary model" bind:value={() => phaseKey(summary), value => (summary = target(value))} {options} {loading} {disabled}
      clearable={!disabled} fallback={targetLabel(summary)} placeholder="Use the profile model" empty="No routes or models to choose." />{/if}
  </div>
  {#if error}<p class="note bad slim" role="alert">{error} <button type="button" class="btn small" onclick={load}>Retry</button></p>{/if}
  {#if !loading && !options.length}
    <p class="note warn slim" role="status">No model choices are available. Add or enable a provider. <button type="button" class="btn small" onclick={onproviders}>Open Providers</button></p>
  {/if}
</div>
