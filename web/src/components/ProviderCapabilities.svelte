<script>
  import {onMount, untrack} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import {takeFailure} from '../lib/inlineFailure.js';
  // Capabilities of one provider: the "capability:<key>" markers in its models list (PUT /api/providers/:id with the whole record).
  // A marking is a credential grant: any agent may then call the capability tool, and the call runs with THIS provider's credential.
  import {ui, submit, need} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  import {api, put, enc} from '../lib/api.js';
  import {supportedCaps, markedKeys, capabilityPayload, sameKeys, capabilityEffect, CAPABILITIES, capProtocol} from '../lib/capabilities.js';
  import {protocolLabel} from '../lib/routing.js';
  let {provider, auth = null, onsaved} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  const supported = $derived(supportedCaps(provider));
  const saved = $derived(markedKeys(provider.models));
  let keys = $state([]), err = $state(''), forId = '', base = $state.raw([]);
  // The marks that the user changed stay when the stored marks change; the others follow.
  const merge = now => CAPABILITIES.map(c => c.key).filter(k => (keys.includes(k) !== base.includes(k) ? keys : now).includes(k));
  $effect(() => {
    const id = provider.id, now = saved;
    untrack(() => {
      if (id === forId && sameKeys(now, base)) return;
      keys = id === forId ? merge(now) : [...now]; if (id !== forId) err = '';
      forId = id; base = [...now];
    });
  });
  const dirty = $derived(!sameKeys(keys, saved));
  onMount(() => registerDraft({scope: 'view', get label() { return `capabilities of ${provider.name}`; }, dirty: () => dirty, discard: () => { keys = [...saved]; }}));
  const effect = $derived(capabilityEffect(provider, saved, auth));
  const unsupported = $derived(CAPABILITIES.filter(c => !supported.some(s => s.key === c.key)));
  const putNeed = $derived(need('PUT', `/providers/${enc(provider.id)}`));
  const toggle = k => { keys = keys.includes(k) ? keys.filter(x => x !== k) : [...keys, k]; };
  async function save() {
    if (putNeed || ui.busy || !dirty) return;
    err = '';
    const ok = await submit(async () => {
      // The save sends the whole provider, so the other fields and marks come from the stored one.
      const id = provider.id, row = (await api('/providers')).find(p => p.id === id);
      if (!row) throw new Error('This provider was removed. Nothing was changed.');
      const r = await put(`/providers/${enc(id)}`, capabilityPayload(row, merge(markedKeys(row.models)))); await onsaved?.(); return r;
    }, `Capabilities of ${provider.name} saved.`, provider.name);
    if (!ok) err = takeFailure();
  }
</script>

<details class="disclosure" data-caps-disclosure={provider.id}>
  <summary>Capabilities for agents</summary>
  <fieldset class="field caps" data-caps={provider.id}>
  <p class="note warn slim" role="note" data-caps-grant><b>A capability is a credential grant.</b> Once marked, any agent can call the tool, and the call runs against this provider's endpoint with its credential.</p>
  <div class="caps-list" role="group" aria-labelledby="cl-{uid}"><span class="sr" id="cl-{uid}">Capabilities of {provider.name}</span>
    {#each supported as c (c.key)}
      <label class="check" data-cap={c.key}><input type="checkbox" checked={keys.includes(c.key)} onchange={() => toggle(c.key)} disabled={ui.busy || !!putNeed} aria-describedby={err ? `cap-error-${uid}` : undefined}> {c.label} <span class="faint xs">{c.what}; tool <code>{c.tool}</code></span></label>
    {/each}
  </div>
  {#if unsupported.length}<p class="hint xs" data-caps-unsupported>{protocolLabel(capProtocol(provider))} providers cannot do {unsupported.map(c => c.label.toLowerCase()).join(' or ')}, so {unsupported.length === 1 ? 'it is' : 'they are'} not offered.</p>{/if}
  <p class="xs" data-caps-effect>{#if !effect.tools.length}No capability is marked: agents cannot use this provider for search or images.
    {:else if effect.live}Agents can call {#each effect.tools as t, i (t)}<code>{t}</code>{i < effect.tools.length - 1 ? ', ' : ''}{/each} with this provider now.
    {:else}Marked for {#each effect.tools as t, i (t)}<code>{t}</code>{i < effect.tools.length - 1 ? ', ' : ''}{/each}, but agents cannot use it yet: {effect.blockers.join(', ')}.{/if}</p>
  <div class="cluster"><button type="button" class="btn small" disabled={ui.busy || !dirty || !!putNeed} onclick={save} aria-describedby={err ? `cap-error-${uid}` : undefined} data-caps-save>Save capabilities</button><RoleNeed need={putNeed} what="saving capabilities" />{#if dirty}<span class="faint xs">Unsaved changes</span>{/if}</div>
  {#if err}<p class="note bad" role="alert" id="cap-error-{uid}" data-caps-error>{err}</p>{/if}
  </fieldset>
</details>
