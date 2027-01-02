<script>
  // Chat model switcher (M7.22). Chat resolves its model from the model route "orchestrator", then from the route keyed by the project id (controller
  // chat_provider). This control shows that route and changes its primary target with POST /api/model-routes (an upsert that keeps key, scope and
  // fallbacks), then reads the route back with GET /api/model-routes/:key to confirm. Choices are the models of the loaded, enabled providers.
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import {ui, submit, goTo} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {chatTargetOptions, chatRouteInEffect, orchestratorPayload, targetValue, parseTarget, sameTarget, targetText, targetChoice} from '../lib/routing.js';
  let {routes = null, providers = null, error = '', absent = false, onsaved} = $props();

  const eff = $derived(chatRouteInEffect(routes, ui.project));
  const opts = $derived(chatTargetOptions(providers, eff.route?.primary ?? null));
  const current = $derived(eff.route ? targetValue(eff.route.primary) : '');
  let pick = $state(''), forKey = '', err = $state(''), done = $state('');
  $effect(() => { const k = eff.key + '|' + current; if (k !== forKey) { forKey = k; pick = current; } });
  const chosen = $derived(parseTarget(pick));
  const conflict = $derived(chosen && (eff.route?.fallbacks ?? []).some(f => sameTarget(f, chosen)) ? 'This model is already a fallback of the route. Choose another, or change the fallbacks in Control Center, Agents.' : '');
  const dirty = $derived(!!chosen && pick !== current);
  const scopeText = $derived(eff.key === ui.project ? 'Route keyed by this project: it applies to chat in this project only.' : 'The orchestrator route is one record on the controller: chat in every project uses it.');

  async function save() {
    if (!chosen || conflict) return; err = ''; done = '';
    const key = orchestratorPayload(eff.route, chosen).key;
    const ok = await submit(async () => {
      // Only the primary target changes here. The rest of the route comes from the stored one.
      const stored = (await api('/model-routes')).find(r => r.key === key);
      const fallback = (stored?.fallbacks ?? []).some(f => sameTarget(f, chosen));
      if (fallback) { await onsaved?.(); throw new Error('This model is now a fallback of the route. Nothing was changed. Choose another model.'); }
      await post('/model-routes', orchestratorPayload(stored ?? eff.route, chosen));
      const back = await api(`/model-routes/${enc(key)}`);
      if (!sameTarget(back?.primary, chosen)) throw new Error(`The controller saved the route, but reading it back shows ${targetText(back?.primary, providers)}.`);
      done = `Route ${key} now uses ${targetText(back.primary, providers)} (read back from the controller). The next message uses it.`;
      await onsaved?.();
    }, `Chat route ${key} changed.`, key);
    if (!ok) err = ui.failure;
  }
</script>

<div class="c-route" data-chat-route>
  <span class="c-lab"><span class="eyebrow">Route</span><InfoNote topic="the chat route" data-chat-route-note>{#if eff.route}{scopeText} When no target of this route is usable, the controller tries the other chat routes, then the first enabled provider that has credentials and a default model.{:else}No chat route yet. The controller tries the route <code>orchestrator</code>, then the route keyed by this project, then the first enabled provider that has credentials and a default model, in the controller's provider order. With none of these it answers with an error. Choosing a model here creates the global route <code>orchestrator</code> for chat in every project.{/if}
        In a running conversation the next message uses the new model. A model chosen in "Model" above is sent with each message and wins over this route.</InfoNote></span>
  {#if absent}<p class="note warn slim" role="status" data-chat-route-absent>This controller has no model routes (HTTP 404), so the chat route cannot be changed here.</p>
  {:else if error}<p class="note bad slim" role="alert" data-chat-route-error>The chat route could not be read. {error}</p>
  {:else}
    <form class="c-route-form" onsubmit={e => { e.preventDefault(); save(); }}>
      <div class="c-route-pick"><Combo label="Model of the chat route {eff.key}" hideLabel bind:value={pick} options={opts} loading={routes === null || providers === null}
        empty="No providers configured: there is no model to route chat to." placeholder={eff.route ? 'Search models' : 'No chat route: choose a model'} fallback={eff.route ? targetChoice(eff.route.primary, providers) : ''} /></div>
      <button type="submit" class="btn small primary" disabled={ui.busy || !dirty || !!conflict} data-chat-route-save>{eff.route ? (eff.key === ui.project ? 'Save project route' : 'Save global route') : 'Create route'}</button>
    </form>
    <p class="hint xs c-route-state" data-chat-route-state>{#if eff.route}Current: <b data-chat-route-current>{targetText(eff.route.primary, providers)}</b> on route <code>{eff.key}</code>.
      {#if eff.route.fallbacks?.length}Fallbacks (read-only here): <span data-chat-route-fallbacks>{eff.route.fallbacks.map(f => targetText(f, providers)).join(', ')}</span>.{:else}No fallbacks.{/if}{:else}No chat route: the controller uses its built-in choice.{/if}</p>
    {#if Array.isArray(providers) && !providers.length}<p class="cluster"><button type="button" class="btn small" onclick={() => goTo('settings:providers')}>Open Providers</button></p>{/if}
    {#if eff.shadowed}<p class="hint xs" data-chat-route-shadowed>The route <code>{eff.shadowed.key}</code> of this project is not used: the orchestrator route comes first.</p>{/if}
    {#if conflict}<p class="hint bad-t xs" data-problem>{conflict}</p>{/if}
    {#if err}<p class="note bad slim" role="alert" data-chat-route-save-error>{err}</p>{:else if done}<p class="note ok slim" role="status" data-chat-route-done>{done}</p>{/if}
  {/if}
</div>
