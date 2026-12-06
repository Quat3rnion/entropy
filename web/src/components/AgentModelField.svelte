<script>
  // Model of an agent definition (M7.22): a searchable select of the models the loaded providers offer (GET /api/providers). The agent stores the model
  // name only; empty leaves the choice to the caller. No typed model names: with no providers the control is disabled and links to Providers.
  import Combo from './Combo.svelte';
  import {goTo} from '../lib/store.svelte.js';
  import {agentModelOptions} from '../lib/routing.js';
  let {value = $bindable(''), label = 'Model', providers = null, error = '', onretry, onproviders = () => goTo('settings:providers')} = $props();
  const opts = $derived(agentModelOptions(providers, value));
  const none = $derived(Array.isArray(providers) && !providers.length && !error);
</script>

<div class="agent-model" data-agent-model>
  <Combo {label} bind:value options={opts} clearable loading={providers === null && !error} error={error}
    empty="No model to choose." placeholder="Caller decides (no model chosen)"
    hint={value ? 'The agent asks for this model name. Clear it to let the caller decide.' : 'No model chosen: the caller decides which model answers.'} fallback={value} />
  {#if none}<p class="note warn slim" role="status" data-agent-model-empty>No providers configured. Add a provider first; its models are listed here. <button type="button" class="btn small" onclick={onproviders}>Open Providers</button></p>
  {:else if error}<p class="cluster xs"><button type="button" class="btn small" onclick={() => onretry?.()}>Retry</button><button type="button" class="btn small" onclick={onproviders}>Open Providers</button></p>{/if}
</div>
