<script>
  // Prices (M7.33): the models.dev catalog status, a refresh, and the price overrides of this controller. Writes need the admin role
  // (lib/auth.js mirrors the controller). Provider and model are chosen from loaded lists: providers from GET /api/providers, models
  // from that provider's discovered models, the models the statistics saw, and the existing overrides. Never typed.
  import {untrack} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {api, put, post, del, enc} from '../lib/api.js';
  import {opener, revealEditor, returnFocus} from '../lib/reveal.js';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import {relTime, clock} from '../lib/format.js';
  import {CAPABILITIES, discoveredModels, markedKeys, marker, isMarker} from '../lib/capabilities.js';
  import {PRICE_FIELDS, emptyOverride, overrideProblem, overrideBody, overrideForm, lookupText, fmtPrice, fmtInt} from '../lib/stats.js';
  let {providers = null, providersError = '', byModel = [], prefill = null, onchanged} = $props();

  let pricing = $state(null), err = $state(''), absent = $state(false), loading = $state(false);
  let open = $state(false), f = $state(emptyOverride()), saveErr = $state(''), rowErr = $state({}), refreshMsg = $state(''), refreshErr = $state('');
  let conflict = $state.raw(null), look = $state(null), lookErr = $state(''), lookToken = 0;
  const adminNeed = $derived(need('PUT', '/pricing/overrides'));
  const problem = $derived(overrideProblem(f));
  const overrides = $derived(Array.isArray(pricing?.overrides) ? pricing.overrides : []);
  const editing = $derived(overrides.some(o => o.provider_id === f.provider_id && o.model_id === f.model_id));
  const capability = $derived(isMarker(f.model_id));

  async function load() {
    loading = true;
    try { pricing = await api('/pricing'); err = ''; absent = false; }
    catch (e) { if (e.status === 404) { absent = true; err = ''; } else err = e.message; }
    finally { loading = false; }
  }
  $effect(() => { untrack(load); });

  const providerName = id => (providers ?? []).find(p => p.id === id)?.name ?? byModel.find(m => m.provider_id === id)?.provider_name ?? id;
  const providerOpts = $derived.by(() => {
    const m = new Map();
    for (const p of providers ?? []) m.set(p.id, {value: p.id, label: p.name || p.id, sub: p.id});
    for (const r of byModel) if (r.provider_id && !m.has(r.provider_id)) m.set(r.provider_id, {value: r.provider_id, label: r.provider_name || r.provider_id, sub: 'seen in statistics'});
    for (const o of overrides) if (!m.has(o.provider_id)) m.set(o.provider_id, {value: o.provider_id, label: o.provider_id, sub: 'has an override'});
    return [...m.values()];
  });
  const modelOpts = $derived.by(() => {
    if (!f.provider_id) return [];
    const m = new Map();
    const models = (providers ?? []).find(p => p.id === f.provider_id)?.models;
    for (const id of discoveredModels(models)) m.set(id, {value: id, label: id, sub: 'discovered'});
    for (const key of markedKeys(models)) m.set(marker(key), {value: marker(key), label: CAPABILITIES.find(c => c.key === key).label, sub: 'provider capability'});
    for (const r of byModel) if (r.provider_id === f.provider_id && r.model_id && !m.has(r.model_id)) m.set(r.model_id, {value: r.model_id, label: r.model_id, sub: 'seen in statistics'});
    for (const o of overrides) if (o.provider_id === f.provider_id && !m.has(o.model_id)) m.set(o.model_id, {value: o.model_id, label: o.model_id, sub: 'has an override'});
    return [...m.values()];
  });

  // The price that applies now for the chosen provider and model.
  $effect(() => {
    const p = f.provider_id, m = f.model_id; look = null; lookErr = '';
    if (!p || !m || absent) return;
    const t = ++lookToken;
    api(`/pricing/lookup?provider=${enc(p)}&model=${enc(m)}`).then(r => { if (t === lookToken) look = r; }, e => { if (t === lookToken) lookErr = e.message; });
  });

  // "Set price" from the statistics: open the form with the provider and model chosen.
  $effect(() => {
    const p = prefill; if (!p) return;
    untrack(() => { const have = overrides.find(o => o.provider_id === p.provider_id && o.model_id === p.model_id); begin(have, have ? overrideForm(have) : {...emptyOverride(), provider_id: p.provider_id, model_id: p.model_id}); trigger = opener(); revealEditor('pr-form', PRICE_FIRST); });
  });

  // 2.03: Edit focuses the first price, Add the form heading (its first fields are searchable selects, which open on focus).
  // Cancel and Save give the focus back to the trigger, or to Add override.
  const PRICE_FIRST = ['input[data-price]:not(:disabled)', '#pr-form-h'];
  let trigger = null;
  function close() { open = false; returnFocus(trigger, '#pr-add'); }
  function edit(o, event) { trigger = opener(event); begin(o, overrideForm(o)); revealEditor('pr-form', PRICE_FIRST); }
  function startAdd(event) { trigger = opener(event); begin(null, emptyOverride()); revealEditor('pr-form', ['#pr-form-h']); }
  // The stored override that the form started from, for the chosen provider and model. A reload of the list does not change it.
  let start = $state.raw(null);
  function begin(o, form) { start = o && {form: overrideForm(o), known: true}; f = form; open = true; saveErr = ''; conflict = null; }
  const samePair = (a, b) => a.provider_id === b.provider_id && a.model_id === b.model_id;
  $effect(() => {
    const pair = {provider_id: f.provider_id, model_id: f.model_id};
    untrack(() => {
      if (start && samePair(start.form, pair)) return;
      const have = overrides.find(o => samePair(o, pair));
      start = {form: have ? overrideForm(have) : {...emptyOverride(), ...pair}, known: !!have};
    });
  });
  const PRICE_LABELS = {...Object.fromEntries(PRICE_FIELDS), per_call: 'Price per call', free: 'Free'};
  // The save sends the whole override without a version, so it is compared with the stored one first.
  // A free override has no prices, so all prices stay together when one of the two users changed Free.
  async function putOverride() {
    const {form: original, known} = start, body = overrideBody(f), none = {...emptyOverride(), provider_id: body.provider_id, model_id: body.model_id};
    try {
      await saveOver({what: 'price override', form: overrideForm(body), original, joined: now => (now.free === original.free && !!body.free === original.free ? [] : [['free', 'per_call', ...PRICE_FIELDS.map(([key]) => key)]]), write: () => put('/pricing/overrides', body), read: async () => {
        const row = await api('/pricing'), now = row.overrides?.find(o => samePair(o, body));
        return now ? {form: overrideForm(now), row} : known ? null : {form: none, row};
      }});
    } catch (e) {
      if (e.newer) { pricing = e.newer.row; start = {form: e.newer.original, known: true}; f = e.newer.form; conflict = conflictRows(e.newer.changes, PRICE_LABELS); }
      // The next press makes the override again.
      else if (e.gone) { conflict = null; start = {form: none, known: false}; await load(); }
      throw e;
    }
  }
  const useNewer = () => { f = {...start.form}; conflict = null; };
  async function save() {
    saveErr = '';
    const ok = await submit(async () => { try { await putOverride(); } catch (e) { saveErr = e.conflict ? '' : e.message; throw e; } await load(); }, 'Price override saved.', `${f.provider_id}/${f.model_id}`);
    if (ok) { close(); onchanged?.(); }
  }
  async function remove(o) {
    const k = `${o.provider_id}/${o.model_id}`; rowErr = {...rowErr, [k]: ''};
    const ok = await submit(async () => { try { await del(`/pricing/overrides?provider=${enc(o.provider_id)}&model=${enc(o.model_id)}`); } catch (e) { rowErr = {...rowErr, [k]: e.message}; throw e; } await load(); }, 'Price override removed.', k);
    if (ok) { onchanged?.(); document.getElementById('pr-add')?.focus(); }
  }
  async function refresh() {
    refreshMsg = ''; refreshErr = '';
    await submit(async () => { try { const r = await post('/pricing/refresh', {}); refreshMsg = r?.queued === false ? 'A refresh is already running.' : 'Refresh queued. The catalog updates in the background.'; } catch (e) { refreshErr = e.message; throw e; } setTimeout(load, 3000); }, 'Price refresh requested.', 'models.dev');
  }
  const fieldPrice = (o, k) => (o[k] === null || o[k] === undefined ? '—' : fmtPrice(o[k]));
</script>

<section class="panel" id="stats-prices" aria-labelledby="pr-h" data-prices>
  <header><span class="cluster"><h2 id="pr-h">Prices</h2><InfoNote topic="prices">Model prices are per 1M tokens. Provider capability prices are per image or search. An override wins over the price catalogue. When the price is not known, the call is <b>unpriced</b>. It does not count as $0.</InfoNote></span>
    <span class="cluster">
      <button class="btn small" onclick={load} disabled={loading}>Reload</button>
      <button class="btn small" onclick={refresh} disabled={ui.busy || !!adminNeed || absent} data-prices-refresh>Refresh models.dev</button><RoleNeed need={adminNeed} what="refreshing prices" />
    </span></header>
  <div class="body">
    {#if absent}<p class="note warn" role="status" data-prices-absent>This controller has no pricing endpoint (404). Prices and overrides need a newer controller.</p>
    {:else if err}<div class="note bad" role="alert"><p>Prices could not be read: {err}</p><button class="btn small" onclick={load}>Retry</button></div>
    {:else if !pricing}<p class="hint">Loading prices...</p>
    {:else}
      <dl class="kv small-kv" data-prices-status>
        <dt>models.dev</dt><dd>{#if pricing.fetched_at}fetched <time datetime={pricing.fetched_at} title={pricing.fetched_at}>{relTime(pricing.fetched_at, ui.now)}</time> <span class="faint">({clock(pricing.fetched_at)})</span>{:else}never fetched{/if}</dd>
        <dt>Known</dt><dd>{fmtInt(pricing.models_known)} {pricing.models_known === 1 ? 'model' : 'models'} from {fmtInt(pricing.providers_known)} {pricing.providers_known === 1 ? 'provider' : 'providers'}</dd>
        {#if pricing.last_error}<dt>Last error</dt><dd><span class="bad-t wrap-any" data-prices-error>{pricing.last_error}</span></dd>{/if}
      </dl>
      {#if refreshMsg}<p class="note ok slim" role="status">{refreshMsg}</p>{/if}
      {#if refreshErr}<p class="note bad slim" role="alert" data-row-error>{refreshErr}</p>{/if}
      <div class="between"><h3 class="small">Overrides <span class="count">{overrides.length}</span></h3>
        <span class="cluster"><button class="btn small primary" id="pr-add" onclick={startAdd} disabled={!!adminNeed}>Add override</button><RoleNeed need={adminNeed} what="adding a price override" /></span></div>
      {#if !overrides.length}<p class="hint" data-prices-empty>No overrides. Every price comes from models.dev or from the provider.</p>
      {:else}
        <ul class="plain stack tight" data-overrides>
          {#each overrides as o (o.provider_id + '/' + o.model_id)}
            {@const k = `${o.provider_id}/${o.model_id}`}
            <li class="item-card" data-override={k}>
              <div class="between"><b class="wrap-any">{providerName(o.provider_id)} · {o.model_id}</b>{#if o.free}<span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>free</span>{/if}</div>
              {#if !o.free}<p class="small muted num">{isMarker(o.model_id) ? `${fieldPrice(o, 'per_call')} per call` : `${PRICE_FIELDS.map(([pk, l]) => `${l} ${fieldPrice(o, pk)}`).join(' · ')} per 1M`}</p>{/if}
              <div class="cluster row-acts"><button class="btn small" onclick={e => edit(o, e)} disabled={!!adminNeed}>Edit</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(o)} /><RoleNeed need={adminNeed} what="deleting a price override" /></div>
              {#if rowErr[k]}<p class="note bad slim" role="alert" data-row-error>{rowErr[k]}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if open}
        <form class="form pr-form" id="pr-form" aria-labelledby="pr-form-h" onsubmit={e => { e.preventDefault(); if (!problem) save(); }} data-override-form>
          <h3 id="pr-form-h" class="small" tabindex="-1">{editing ? 'Edit override' : 'New override'}</h3>
          <div class="split">
            <Combo label="Override provider" bind:value={f.provider_id} options={providerOpts} loading={providers === null && !providersError} error={providersError} empty="No providers are configured." placeholder="Search providers" fallback={f.provider_id} onchange={() => (f.model_id = '')} />
            <Combo label="Override model" bind:value={f.model_id} options={modelOpts} disabled={!f.provider_id} empty={f.provider_id ? 'This provider has no known models or capabilities. Check it in Control Center, Providers.' : 'Choose a provider first.'} placeholder="Search models or capabilities" fallback={f.model_id} />
          </div>
          {#if look}<p class="hint" data-lookup>Price now: {lookupText(look)}</p>{:else if lookErr}<p class="hint bad-t" data-lookup>Price lookup failed: {lookErr}</p>{/if}
          <label class="check"><input type="checkbox" bind:checked={f.free} data-price-free> Free ({capability ? 'no cost per call' : 'no cost for this model'})</label>
          {#if capability}
          <label class="field"><span>USD per {f.model_id === marker('web_search') ? 'search' : 'image'}</span><input type="text" inputmode="decimal" autocomplete="off" bind:value={f.per_call} disabled={f.free} data-price="per_call"></label>
          {:else}
          <fieldset class="field" disabled={f.free}><legend>USD per 1M tokens</legend>
            <div class="pr-prices">
              {#each PRICE_FIELDS as [k, l] (k)}<label class="field"><span>{l}{k === 'input' || k === 'output' ? '' : ' (optional)'}</span><input type="text" inputmode="decimal" autocomplete="off" bind:value={f[k]} data-price={k}></label>{/each}
            </div>
          </fieldset>
          {/if}
          {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
          {#if conflict}{#key conflict}<EditConflict what="price override" save="Save override" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
          {#if saveErr}<p class="note bad slim" role="alert" data-row-error>{saveErr}</p>{/if}
          <div class="cluster"><button class="btn primary" type="submit" disabled={!!problem || ui.busy || !!adminNeed} data-override-save>Save override</button><RoleNeed need={adminNeed} what="saving a price override" />
            <button class="btn" type="button" onclick={close}>Cancel</button></div>
        </form>
      {/if}
    {/if}
  </div>
</section>
