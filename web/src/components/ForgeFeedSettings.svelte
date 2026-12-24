<script>
  import {registerDraft} from '../lib/unsaved.js';
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, enc, post} from '../lib/api.js';
  import {pollIntervalValid, FEED_MODES, FEED_FORGES, ANYONE_WARNING, adoptFeed, feedBody, feedForm, feedText, personId as id} from '../lib/forgeFeed.js';
  import {redactText} from '../lib/format.js';
  import {need, submit, ui} from '../lib/store.svelte.js';

  let {project} = $props();
  const uid = $props.id();
  let form = $state(null), options = $state(null), loadError = $state(''), peopleError = $state(''), actionError = $state(''), changed = $state('');
  let host = $state(''), username = $state(''), pick = $state('');
  let serial = 0, original = '', checking = false;
  const base = $derived(`/projects/${enc(project)}/forge`);
  const restricted = $derived(need('PUT', `${base}/activity`));
  const people = $derived((options?.people ?? []).filter(p => !form?.people.some(q => id(p) === id(q))));
  const hostOptions = $derived((options?.hosts ?? []).map(value => ({value, label: value})));
  const invalid = $derived(form && !pollIntervalValid(form.interval_seconds));

  onMount(() => { load(); return () => { serial++; }; });
  onMount(() => registerDraft({scope: 'view', label: 'forge activity settings', dirty: () => !!form && !restricted && (feedText(form) !== feedText(JSON.parse(original)) || !!username.trim()), discard: () => { form = JSON.parse(original); username = ''; changed = ''; }}));
  function take(value) { form = feedForm(value); original = JSON.stringify(form); changed = ''; }
  async function load() {
    const token = ++serial;
    loadError = '';
    try { const current = await api(`${base}/activity`); if (token === serial) take(current); }
    catch (e) { if (token === serial) loadError = e.message; }
  }
  async function loadPeople() {
    const token = serial;
    peopleError = '';
    try {
      const current = await api(`${base}/people`, {timeout: 60000});
      if (token === serial) {
        options = current;
        host = current.hosts.length === 1 ? current.hosts[0] : '';
      }
    } catch (e) { if (token === serial) peopleError = e.message; }
  }
  $effect(() => { if (form?.mode === 'listed' && !restricted && !options && !peopleError) loadPeople(); });

  function add() {
    const person = people.find(p => id(p) === pick);
    if (person) form.people = [...form.people, person];
    pick = '';
  }
  async function validate() {
    actionError = '';
    const input = username.trim();
    const token = serial;
    const ok = await submit(async () => {
      const person = await post(`${base}/people/validate`, {host, username: input}, 60000);
      if (token === serial) {
        if (!form.people.some(p => id(p) === id(person))) form.people = [...form.people, person];
        username = '';
      }
    }, 'Username verified. Save to add it to the list.', input);
    if (!ok && token === serial) actionError = ui.failure;
  }
  // The save sends the whole record, so read it again first: settings that changed since the form was read are shown, not written over.
  async function save() {
    if (checking || ui.busy) return;
    const token = serial;
    checking = true; actionError = changed = '';
    try {
      const newer = feedForm(await api(`${base}/activity`));
      if (token !== serial) return;
      if (newer && feedText(newer) === feedText(form) && feedText(newer) !== feedText(JSON.parse(original))) { form = newer; original = JSON.stringify(newer); return; }
      const next = adoptFeed($state.snapshot(form), JSON.parse(original), newer);
      if (next.changes.length) { form = next.form; original = JSON.stringify(newer); changed = next.changes.join('; '); return; }
    } catch (e) { if (token === serial) actionError = e.message; return; }
    finally { checking = false; }
    if (invalid) return;
    const ok = await submit(async () => {
      let saved;
      try { saved = await api(`${base}/activity`, {method: 'PUT', body: JSON.stringify(feedBody(form, JSON.parse(original))), timeout: 60000}); }
      catch (e) {
        // Without an answer the save can be complete.
        saved = e.unknown && await api(`${base}/activity`).catch(() => null);
        if (!saved || feedText(feedForm(saved)) !== feedText(form)) throw e;
      }
      if (token === serial) take(saved);
    }, 'Forge activity settings saved.', 'Forge activity');
    if (!ok && token === serial) actionError = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="forge-feed-settings" data-forge-feed-settings>
  <header><h2 id="forge-feed-settings">Forge activity</h2></header>
  <div class="body stack">
    {#if loadError}<p class="note {loadError.includes('(404)') ? 'warn' : 'bad'}" role={loadError.includes('(404)') ? 'status' : 'alert'}>{loadError}</p><button class="btn small" onclick={load}>Retry</button>
    {:else if !form}<p class="hint">Loading forge settings...</p>
    {:else}
      <RoleNeed need={restricted} what="Change forge activity settings" />
      <p class="hint" data-feed-forges>{FEED_FORGES}</p>
      <label class="check"><input type="checkbox" bind:checked={form.enabled} disabled={!!restricted || ui.busy} /> Poll linked forge items</label>
      <label class="field"><span>Polling interval (seconds)</span><input type="number" min="15" max="3600" step="1" bind:value={form.interval_seconds} disabled={!!restricted || ui.busy} /></label>
      {#if invalid}<p class="hint bad-t" data-problem>Enter a whole number from 15 to 3600.</p>{/if}
      <div class="field" role="radiogroup" aria-labelledby="fm-{uid}" data-feed-mode={form.mode}>
        <span class="cluster"><span id="fm-{uid}">Who can guide runs</span><InfoNote topic="guiding runs">To guide a run is to send text to a running agent or to return a card to Ready. Events of other accounts still show in Activity and notify the operator.</InfoNote></span>
        {#each FEED_MODES as m (m.id)}
          <div class="mode">
            <label class="check"><input type="radio" name="feed-mode-{uid}" value={m.id} bind:group={form.mode} disabled={!!restricted || ui.busy} aria-describedby="fm-{uid}-{m.id}" /> {m.label}</label>
            <p class="hint xs" id="fm-{uid}-{m.id}">{m.text}</p>
          </div>
        {/each}
      </div>
      {#if form.mode === 'anyone'}<p class="note warn" role="status" data-anyone-warning>{ANYONE_WARNING}</p>{/if}
      {#if form.mode === 'listed'}
        {#if form.people.length}
          <ul class="plain stack tight" aria-label="People who can guide runs">
            {#each form.people as person (id(person))}
              <li class="between"><span>{redactText(person.username)} <span class="sub">· {person.host}</span></span>
                <button class="btn small" disabled={!!restricted || ui.busy} onclick={() => form.people = form.people.filter(p => id(p) !== id(person))} aria-label="Remove {redactText(person.username)}">Remove</button></li>
            {/each}
          </ul>
        {:else}<p class="hint">No one is in the list, so no event can guide a run.</p>{/if}
        {#if !restricted}
          {#if peopleError}<p class="note bad" role="alert">{peopleError}</p><button class="btn small" onclick={loadPeople}>Retry people</button>{/if}
          {#each options?.errors ?? [] as error}<p class="note warn" role="status">{error}</p>{/each}
          <Combo label="Forge collaborator or recent commenter" bind:value={pick} options={people.map(p => ({value: id(p), label: p.username, sub: p.host}))}
            loading={!options && !peopleError} empty="No more people. Verify an exact username below." placeholder="Search people" />
          <div><button class="btn small" disabled={!pick || ui.busy} onclick={add}>Add selected person</button></div>
          <Combo label="Forge host" bind:value={host} options={hostOptions} empty="Add a project remote or link a forge item first." loading={!options && !peopleError} />
          <label class="field"><span>Exact forge username</span><input bind:value={username} maxlength="100" autocomplete="off" disabled={!host || ui.busy} /></label>
          <div><button class="btn small" disabled={!host || !username.trim() || ui.busy} onclick={validate}>Verify and add username</button></div>
        {/if}
      {/if}
      {#if changed}<p class="note warn wrap-any" role="status" data-draft-conflict>The saved settings changed while you edited them: {redactText(changed)}. Nothing was saved. Fields that you did not change show the new values. Check the settings, then save again to use the values in this form.</p>{/if}
      <div><button class="btn primary" disabled={!!restricted || invalid || ui.busy} onclick={save}>Save forge activity</button></div>
      {#if actionError}<p class="note bad" role="alert" data-row-error>{actionError}</p>{/if}
    {/if}
  </div>
</section>

<style>
  .mode .hint { margin: 0 0 var(--s-1); padding-inline-start: var(--s-5); }
</style>
