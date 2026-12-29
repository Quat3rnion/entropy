<script>
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import SshCheckout from './SshCheckout.svelte';
  import {api, enc, post} from '../lib/api.js';
  import {need} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';

  let {project, current} = $props();
  let setup = $state(''), detaching = $state(false);
  const profiles = '/ssh/profiles', keys = '/ssh/keys', agentKeys = '/ssh/agent-keys';
  const blocked = (method, path) => need(method, path, {signedIn: true});
  const publicLine = /^ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI[A-Za-z0-9+/]{43}(?: \S+)?$/;
  const validPrint = value => /^SHA256:[A-Za-z0-9+/]{43}$/.test(value);
  let rows = $state(null), busy = $state(''), error = $state('');
  let adding = $state(false), inventory = $state([]), generated = $state([]);
  let name = $state(''), alias = $state(''), address = $state(''), user = $state(''), port = $state(22);
  let jump = $state(''), selected = $state([]), typed = $state({});
  let agents = $state([]), identities = $state([]), agentError = $state(''), readingAgent = $state(false);
  const offered = $derived(identities.map(ref => agents.find(key => key.key_ref === ref)));
  const agentDenied = $derived(!!blocked('GET', agentKeys));
  const jumps = $derived((rows ?? []).filter(row => validPrint(row.pin?.fingerprint))
    .map(row => ({value: row.id, label: row.name, sub: row.alias})));
  const ready = $derived(name.trim() && alias && address.trim() && user && port && selected.length + offered.length > 0
    && selected.length <= 8 && offered.length <= 8 && offered.every(Boolean) && selected.every(ref => inventory.includes(ref))
    && (!jump || jumps.some(option => option.value === jump)));

  async function run(label, action) {
    if (busy) return;
    busy = label; error = '';
    try { await action(); }
    catch (e) {
      error = e.status === 404 ? 'SSH setup is unavailable for this project on this controller.'
        : e.status === 400 ? redactText(e.message) : 'The controller could not complete the request. Refresh to check the result.';
    } finally { busy = ''; }
  }
  function checked(row, id) {
    if (!row?.id || row.project_id !== project || (id && row.id !== id)) throw new Error();
    return row;
  }
  function load() {
    return run('Reading SSH profiles…', async () => {
      rows = null; typed = {}; setup = ''; detaching = false;
      const data = await api(`${profiles}?project=${enc(project)}`, {cache: 'no-store'});
      rows = data.map(row => checked(row));
    });
  }
  onMount(() => { if (!blocked('GET', profiles)) load(); });

  // A missing or slow agent must never block an installed key.
  $effect(() => {
    if (!adding) return;
    agents = []; agentError = ''; readingAgent = false;
    if (agentDenied) {
      identities = [];
      agentError = 'This controller does not report access to the SSH agent.';
      return;
    }
    let active = true;
    readingAgent = true;
    api(agentKeys, {cache: 'no-store'}).then(data => {
      if (active) agents = data.map(({key_ref, public_key}) => {
        if (!validPrint(key_ref) || !public_key) throw new Error();
        return {key_ref, public_key};
      });
    }).catch(() => {
      if (active) agentError = 'SSH agent unavailable. You can still use controller keys.';
    }).finally(() => { if (active) readingAgent = false; });
    return () => { active = false; };
  });

  function start() {
    return run('Reading controller keys…', async () => {
      const data = await api(keys, {cache: 'no-store'});
      if (!Array.isArray(data) || data.some(key => typeof key !== 'string')) throw new Error();
      inventory = data;
      generated = generated.filter(key => data.includes(key.key_ref));
      adding = true;
    });
  }
  function generate() {
    return run('Generating a key pair…', async () => {
      const key = await api(`${keys}/generate`, {method: 'POST', timeout: 30000});
      if (!key?.key_ref || !publicLine.test(key.public_key) || !validPrint(key.fingerprint)) throw new Error();
      inventory.push(key.key_ref);
      generated.push(key);
    });
  }
  function close() {
    adding = false;
    name = alias = address = user = jump = error = ''; port = 22; selected = [];
    identities = [];
  }
  function save(event) {
    event.preventDefault();
    if (!ready || blocked('POST', profiles)) return;
    return run('Saving the profile…', async () => {
      const row = await post(profiles, {project_id: project, name: name.trim(), alias, address: address.trim(), user, port,
        key_refs: selected, agent_keys: offered, jump: jump || null});
      rows.push(checked(row));
      close();
    });
  }
  function trust(row, operation) {
    const path = `${profiles}/${enc(row.id)}/${operation}`;
    const confirm = operation === 'confirm', fingerprint = typed[row.id];
    if (blocked('POST', path) || row.pin || (confirm && (!validPrint(fingerprint) || fingerprint !== row.candidate?.fingerprint))) return;
    return run(confirm ? 'Verifying the host key…' : 'Scanning the host key…', async () => {
      typed[row.id] = '';
      const updated = checked(await post(path, confirm ? {project, fingerprint} : {project}, 30000), row.id);
      rows = rows.map(item => item.id === row.id ? updated : item);
    });
  }
</script>

<p class="hint">Profiles belong to this project. Pinning a host key does not enroll a checkout or grant runbook access.</p>
{#if blocked('GET', profiles)}
  <p class="hint">This controller does not report access to SSH profiles.</p>
{:else}
  {#if rows}
    {#if rows.length}
      <ul class="plain stack" aria-label="Project SSH profiles">
        {#each rows as row (row.id)}
          {@const path = `${profiles}/${enc(row.id)}`}
          {@const fingerprint = row.candidate?.fingerprint}
          <li class="stack tight wrap-any">
            <div class="cluster"><strong>{row.name}</strong><code>{row.alias}</code>
              <span class="badge plain">{row.pin ? 'Host key pinned' : 'Not pinned'}</span>
            </div>
            <p class="hint">{row.user}@{row.address} · Port {row.port}{#if row.jump} · Via {rows.find(item => item.id === row.jump)?.alias ?? 'unknown jump host'}{/if}</p>
            {#if row.pin}
              <code>{row.pin.fingerprint}</code>
              {#if current.ssh_location?.profile_id === row.id}<strong class="small">Current checkout host</strong>{/if}
              {#if setup === row.id}
                <SshCheckout profile={row} {current} {detaching} close={() => { setup = ''; detaching = false; }} />
              {:else if !setup && !adding && validPrint(row.pin.fingerprint)}
                {#if current.ssh_location?.profile_id === row.id && !blocked('POST', '/ssh/location')}
                  <div><button class="btn" disabled={!!busy} onclick={() => { detaching = true; setup = row.id; }}>Detach SSH checkout</button></div>
                {/if}
                {#if blocked('POST', '/ssh/provision') || blocked('POST', '/ssh/browse') || blocked('POST', '/ssh/location')}
                  <p class="hint">Remote checkout setup is unavailable on this controller.</p>
                {:else}
                  <div><button class="btn" disabled={!!busy} onclick={() => setup = row.id}>Set up remote checkout</button></div>
                {/if}
              {/if}
            {:else}
              <div><button class="btn small" disabled={!!busy || !!blocked('POST', `${path}/scan`)} onclick={() => trust(row, 'scan')}>{fingerprint ? 'Scan again' : 'Scan host key'}</button></div>
              {#if validPrint(fingerprint)}
                <p class="note warn">Verify the Ed25519 fingerprint with the host administrator or in the host console. Do not use this scan alone. If the fingerprints differ, stop.</p>
                <code>{fingerprint}</code>
                <label class="field"><span>Verified host fingerprint</span>
                  <input bind:value={typed[row.id]} disabled={!!busy} spellcheck="false" autocomplete="off" placeholder="Type the full SHA256: fingerprint" />
                </label>
                {#if typed[row.id] && typed[row.id] !== fingerprint}<p class="hint err" role="status">The fingerprints do not match.</p>{/if}
                <div><button class="btn primary" disabled={!!busy || typed[row.id] !== fingerprint || !!blocked('POST', `${path}/confirm`)}
                  onclick={() => trust(row, 'confirm')}>Pin host key</button></div>
              {/if}
            {/if}
          </li>
        {/each}
      </ul>
    {:else}<p class="hint">No SSH profiles for this project.</p>{/if}
  {/if}
  {#if adding}
    <form class="stack" onsubmit={save}>
      <fieldset class="field" disabled={!!busy}>
        <legend>New SSH profile</legend>
        <div class="grid-2">
          <label class="field"><span>Profile name</span><input required maxlength="80" bind:value={name} /></label>
          <div class="field">
            <label class="field"><span>Alias</span><input required maxlength="32" pattern="[a-z0-9]([a-z0-9\-]*[a-z0-9])?" bind:value={alias} aria-describedby="ssh-alias-help" /></label>
            <small class="hint" id="ssh-alias-help">Use lowercase letters, digits and internal hyphens.</small>
          </div>
          <label class="field"><span>Host address</span><input required maxlength="253" bind:value={address} autocomplete="off" spellcheck="false" /></label>
          <label class="field"><span>Port</span><input type="number" required min="1" max="65535" bind:value={port} /></label>
          <label class="field"><span>SSH user</span><input required maxlength="64" bind:value={user} autocomplete="off" spellcheck="false" /></label>
          <Combo label="Jump host (optional)" options={jumps} bind:value={jump} clearable empty="No pinned jump hosts in this project." />
        </div>
      </fieldset>
      <fieldset class="field" disabled={!!busy}>
        <legend>SSH identities</legend>
        <p class="hint">Choose at least one controller key or SSH agent identity to offer to this host.</p>
        <Combo label="Controller keys" multiple options={inventory.map(value => ({value, label: value}))} bind:values={selected}
          empty="No keys installed on the controller." />
        <div><button type="button" class="btn small" disabled={!!blocked('POST', `${keys}/generate`)} onclick={generate}>Generate key pair</button></div>
        {#each generated as key (key.key_ref)}
          <p class="hint wrap-any">Install this public key on the host, then select <strong>{key.key_ref}</strong> above. The private key stays on the controller.</p>
          <code class="wrap-any">{key.public_key}</code>
        {/each}
        <Combo label="SSH agent identities" multiple bind:values={identities} loading={readingAgent}
          options={agents.map(({key_ref}) => ({value: key_ref, label: key_ref}))}
          empty={agentError || 'The controller SSH agent has no identities.'} />
        {#each identities as fingerprint}<code class="wrap-any">{fingerprint}</code>{/each}
        {#if selected.length > 8 || offered.length > 8}<p class="hint err" role="status">Choose at most eight entries from each list.</p>{/if}
      </fieldset>
      <p class="hint">Saving a profile keeps controller sign-in required. It does not contact the host.</p>
      <div class="cluster">
        <button class="btn primary" disabled={!!busy || !ready || !!blocked('POST', profiles)}>Save profile</button>
        <button type="button" class="btn" disabled={!!busy} onclick={close}>Cancel</button>
      </div>
    </form>
  {:else if !setup}
    <div class="cluster">
      {#if rows}<button class="btn" disabled={!!busy || !!blocked('GET', keys) || !!blocked('POST', profiles)} onclick={start}>Add SSH profile</button>{/if}
      <button class="btn small" disabled={!!busy} onclick={load}>Refresh SSH profiles</button>
    </div>
  {/if}
  {#if busy}<p class="hint" role="status">{busy}</p>{/if}
  {#if error}<p class="note warn wrap-any" role="alert">{error}</p>{/if}
{/if}
