<script>
  import {onDestroy, tick} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {enc, noteStatus, apiUrl} from '../lib/api.js';
  import {credentialLabel, hostLabel} from '../lib/messagingGateway.js';
  import RoleNeed from './RoleNeed.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {blockOf} from '../lib/auth.js';

  let {platform, refresh} = $props();
  const uid = $props.id();
  const path = name => `/messaging/${enc(platform.platform)}/credentials/${enc(name)}`;
  const fields = $derived(platform.credentials ?? []);
  const credentials = $derived(fields.filter(f => credentialLabel(platform.platform, f.name)));
  const settings = $derived(fields.filter(f => !credentialLabel(platform.platform, f.name)));
  // The credential routes are signed_in: the controller wants a session with the Admin role, also while sign-in is off (CC-2).
  const blocks = $derived(fields.flatMap(f => [blockOf(ui.auth, 'PUT', path(f.name), {signedIn: true}), blockOf(ui.auth, 'DELETE', path(f.name), {signedIn: true})]));
  const block = $derived(blocks.find(b => b === 'sign-in') ?? blocks.find(b => b && b !== 'unknown') ?? blocks.find(Boolean) ?? '');
  const admin = $derived(!!ui.auth.principal && block !== 'sign-in' && block !== 'admin' && block !== 'owner');
  const supported = $derived(fields.length > 0 && !block);
  const editable = $derived(admin && supported && platform.config === null);
  let editing = $state(''), input = $state(), filled = $state(false), busy = $state(false), error = $state(''), retry = $state(), live = true;
  // Host settings are nonsecret destination configuration: they are readable, and the edit box is a plain text field.
  let setting = $state(''), settingInput = $state(), settingFilled = $state(false);

  function clear() {
    if (input) input.value = '';
    if (settingInput) settingInput.value = '';
    editing = ''; setting = ''; filled = false; settingFilled = false;
  }
  onDestroy(() => { live = false; clear(); });
  // Clear detached inputs even if a poll changes the configuration or permission.
  function wipe(node) { return {destroy: () => { node.value = ''; }}; }
  async function edit(name) {
    clear(); editing = name; await tick(); input?.focus();
  }
  async function editSetting(name) {
    clear(); setting = name; await tick(); settingInput?.focus();
  }
  async function restore(name) {
    await tick();
    if (live) (retry ?? document.getElementById(`${uid}-${name}`))?.focus();
  }
  function cancel() {
    const name = editing || setting;
    clear(); restore(name);
  }
  async function change(field, remove) {
    const isSetting = !credentialLabel(platform.platform, field.name);
    if (!live || !editable || busy || ui.busy || error ||
        typeof field.stored !== 'boolean' ||
        (isSetting ? setting !== field.name || !settingInput?.value?.trim() : !credentialLabel(platform.platform, field.name) || (remove ? !field.stored : editing !== field.name || !input?.value))) return;
    const route = path(field.name);
    busy = true;
    try {
      // Never put a secret in a store, action receipt, URL or error message.
      const pending = fetch(apiUrl(route), {
        method: remove ? 'DELETE' : 'PUT', cache: 'no-store', redirect: 'error', credentials: 'same-origin',
        signal: AbortSignal.timeout(30000),
        ...(remove ? {} : {headers: {'Content-Type': 'application/json'}, body: JSON.stringify({value: isSetting ? settingInput.value : input.value})}),
      });
      clear();
      const res = await pending;
      if (!live) return;
      if (!res.ok) {
        noteStatus(route, res.status);
        if (res.status === 409) error = 'Disconnect the platform before changing credentials. Refresh its status.';
        else if (res.status === 404 || res.status === 405) error = 'Credential management is unavailable on this controller.';
        throw new Error();
      }
      const status = await res.json();
      if (status?.name !== field.name || status.stored !== !remove) throw new Error();
      if (live) await refresh();
    } catch {
      if (live) { clear(); error ||= isSetting ? 'The controller did not confirm the change. Refresh the settings before trying again.' : 'The controller did not confirm the change. Refresh credential status before trying again.'; }
    } finally { if (live) { busy = false; if (document.activeElement === document.body) restore(field.name); } }
  }
</script>

<section class="stack tight" aria-labelledby="{uid}-title">
  <h3 id="{uid}-title">Credentials</h3>
  {#if !credentials.length}
    <p class="hint">The controller did not report credential status for this platform.</p>
  {:else}
    {#if !admin}
      <p class="hint" data-cred-block={block}>{#if block === 'sign-in'}<RoleNeed need="sign-in" role="admin" what="changing credentials here" />{:else}Only an Admin or Owner can change credentials here.<RoleNeed need={block} what="changing credentials" />{/if}</p>
    {:else if !supported}
      <p class="note warn slim">This controller does not grant credential management for this platform.</p>
    {:else if platform.config !== null}
      <p class="hint">Disconnect the platform before changing credentials.</p>
    {/if}
    <ul class="plain stack tight">
      {#each credentials as field (field.name)}
        {@const label = credentialLabel(platform.platform, field.name)}
        <li class="stack tight">
          <div class="cluster">
            <b>{label[0].toUpperCase() + label.slice(1)}</b>
            <span class="hint">{field.stored === true ? 'Stored' : field.stored === false ? 'Not stored' : 'Status unavailable'}</span>
            {#if editable && !busy && !error && !editing && typeof field.stored === 'boolean'}
              <button type="button" id="{uid}-{field.name}" class="btn small" disabled={ui.busy} onclick={() => edit(field.name)}>{field.stored ? 'Replace' : 'Add'} {label}</button>
              {#if field.stored}
                <ConfirmButton small label={`Remove ${label}`} confirmLabel={`Confirm removal of ${label}`} disabled={ui.busy} onconfirm={() => change(field, true)} />
              {/if}
            {/if}
          </div>
          {#if field.stored === true && field.stale === true}
            <p class="note warn slim">This value was stored for a different destination. Remove it and store it again under the current destination.</p>
          {/if}
          {#if editable && editing === field.name}
            <label class="field"><span>New {label}</span>
              <input type="password" use:wipe bind:this={input} autocomplete="off" autocapitalize="off" spellcheck="false"
                oninput={e => filled = !!e.currentTarget.value} />
            </label>
            <div class="cluster">
              <button type="button" class="btn primary" disabled={!filled || ui.busy} onclick={() => change(field, false)}>Save {label}</button>
              <button type="button" class="btn" onclick={cancel}>Cancel</button>
            </div>
          {:else if (!admin || !supported) && field.stored === false}
            <p class="hint">On the controller host: <code>entropy-server messaging-secret {platform.platform} {field.name}</code></p>
          {/if}
        </li>
      {/each}
    </ul>
    {#if busy}<p class="hint" role="status">Updating credential status.</p>{/if}
    {#if error}
      <div class="note warn" role="alert">{error}
        <button type="button" class="btn small" bind:this={retry} disabled={busy} onclick={async () => { busy = true; const ok = await refresh(); if (live) { if (ok !== false) error = ''; busy = false; restore(credentials[0]?.name); } }}>Refresh credential status</button>
      </div>
    {/if}
  {/if}
  {#if settings.length}
    <h3>Host settings</h3>
    <p class="hint">These nonsecret destinations are stored on the controller. Changing one invalidates the credentials stored for the old destination.</p>
    <ul class="plain stack tight">
      {#each settings as field (field.name)}
        {@const label = hostLabel(platform.platform, field.name)}
        <li class="stack tight">
          <div class="cluster">
            <b>{label || 'Unrecognized setting'}</b>
            <span class="hint">{field.stored === true ? field.value ?? 'Stored' : field.stored === false ? 'Not stored' : 'Status unavailable'}</span>
            {#if editable && label && !busy && !error && !setting && typeof field.stored === 'boolean'}
              <button type="button" id="{uid}-{field.name}" class="btn small" disabled={ui.busy} onclick={() => editSetting(field.name)}>{field.stored === true ? 'Edit' : 'Set'} {label}</button>
              {#if field.stored === true}
                <ConfirmButton small label={`Remove ${label}`} confirmLabel={`Confirm removal of ${label}`} disabled={ui.busy} onconfirm={() => change(field, true)} />
              {/if}
            {/if}
          </div>
          {#if editable && setting === field.name}
            <label class="field"><span>{label}</span>
              <input type="text" use:wipe bind:this={settingInput} autocomplete="off" autocapitalize="off" spellcheck="false"
                oninput={e => settingFilled = !!e.currentTarget.value.trim()} />
            </label>
            <div class="cluster">
              <button type="button" class="btn primary" disabled={!settingFilled || ui.busy} onclick={() => change(field, false)}>Save {label}</button>
              <button type="button" class="btn" onclick={cancel}>Cancel</button>
            </div>
          {:else if (!admin || !supported) && label && field.stored === false}
            <p class="hint">On the controller host: <code>entropy-server messaging-secret {platform.platform} {field.name}</code></p>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>