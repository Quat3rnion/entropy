<script>
  // Model of an agent definition: a searchable select of the model routes and the models of the loaded providers (GET /api/model-routes and
  // /api/providers). The value names a route or a provider and its model, so card runs and subagents use the same target. Empty leaves
  // the choice to the caller. No typed model names: with nothing to choose the control is disabled and links to Providers.
  import Combo from './Combo.svelte';
  import {goTo} from '../lib/store.svelte.js';
  import {agentModelOptions, agentModelLabel, agentModelUnused, AGENT_MODEL_UNUSED} from '../lib/routing.js';
  let {value = $bindable(''), label = 'Model', providers = null, routes = null, project = '', error = '', onretry, onproviders = () => goTo('settings:providers')} = $props();
  const opts = $derived(agentModelOptions(providers, routes, value, project));
  const none = $derived(Array.isArray(providers) && !providers.length && !error);
  const unused = $derived(!error && agentModelUnused(providers, value));
</script>

<div class="agent-model" data-agent-model>
  <Combo {label} bind:value options={opts} clearable loading={providers === null && !error} error={error}
    empty="No model to choose." placeholder="No model chosen"
    hint={unused ? 'The saved value names no provider in the list.' : value ? 'Card runs and subagents use this model.' : 'No model chosen. Card runs use the route of this agent, then the route of the project.'} fallback={agentModelLabel(providers, value)} />
  {#if unused}<p class="note warn slim" role="status" data-agent-model-unused><b>{AGENT_MODEL_UNUSED}</b></p>{/if}
  {#if none}<p class="note warn slim" role="status" data-agent-model-empty>No providers configured. Add a provider first; its models are listed here. <button type="button" class="btn small" onclick={onproviders}>Open Providers</button></p>
  {:else if error}<p class="cluster xs"><button type="button" class="btn small" onclick={() => onretry?.()}>Retry</button><button type="button" class="btn small" onclick={onproviders}>Open Providers</button></p>{/if}
</div>
