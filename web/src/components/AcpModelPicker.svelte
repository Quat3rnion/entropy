<script>
  import {enc, post} from '../lib/api.js';
  import {blockOf} from '../lib/auth.js';
  import {ui} from '../lib/store.svelte.js';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {project, agent, profile = '', sessionId = '', disabled = false,
    modelId = $bindable(''), blocked = $bindable(false)} = $props();
  const path = $derived(`/projects/${enc(project)}/acp/models`);
  const need = $derived(blockOf(ui.auth, 'POST', path, {signedIn: true}));
  const scope = $derived({project, agent, profile, sessionId, need, user: ui.auth.principal?.id});
  let result = $state(null), loading = $state(false), error = $state('');
  const options = $derived((result?.models ?? []).map(m => ({
    value: m.id, label: m.name || m.id, sub: [m.id !== m.name && m.id, m.description].filter(Boolean).join(' · ')
  })));
  const current = $derived(options.find(o => o.value === result?.current_model_id));
  const missing = $derived(!!modelId && !options.some(o => o.value === modelId));
  const locked = $derived(disabled || loading || !!need);

  $effect.pre(() => {
    // A new scope has a new identity even if the operator switches away and back.
    scope;
    result = null;
    error = modelId = '';
    loading = false;
  });
  $effect.pre(() => { blocked = loading || missing; });

  async function load() {
    if (locked || !project || !agent) return;
    const target = scope;
    const body = {agent};
    if (sessionId) body.session_id = sessionId;
    else if (profile) body.profile_id = profile;
    loading = true;
    error = '';
    try {
      const reply = await post(path, body);
      if (target === scope) result = reply;
    } catch (e) {
      if (target !== scope) return;
      result = null;
      error = e.message;
    } finally {
      if (target === scope) loading = false;
    }
  }
</script>

<div class="cluster">
  <button type="button" class="btn small" disabled={locked || !project || !agent} onclick={load}>
    {loading ? 'Loading models…' : 'Load models'}
  </button>
  <span class="hint">Optional. Starts the agent in the sandbox without sending a prompt.</span>
  <RoleNeed {need} role="operator" what="ACP model lookup" />
</div>
{#if error}<p class="note bad wrap-any" role="alert">{error}</p>{/if}
{#if result}
  <Combo label="ACP model" bind:value={modelId} {options} disabled={locked} clearable={!locked && !missing}
    placeholder="Agent default" empty="The agent reported no models."
    hint={current ? `Current model: ${current.label}` : ''} />
{/if}
{#if missing}
  <div class="cluster">
    <span class="bad-t wrap-any" role="alert">The selected model is unavailable. Select another model or use the agent default.</span>
    <button type="button" class="btn small" disabled={locked} onclick={() => modelId = ''}>Use agent default</button>
  </div>
{/if}
