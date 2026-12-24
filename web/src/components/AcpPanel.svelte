<script>
  import {onMount, tick} from 'svelte';
  import {api, del, enc, put} from '../lib/api.js';
  import {ui, submit} from '../lib/store.svelte.js';
  import {blockOf} from '../lib/auth.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import AcpPrompt from './AcpPrompt.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {onstart} = $props();
  const path = '/acp/agents';
  const required = method => blockOf(ui.auth, method, `${path}/name`, {signedIn: true});
  const saveNeed = $derived(required('PUT')), deleteNeed = $derived(required('DELETE'));
  let agents = $state(null), error = $state(''), writeError = $state('');
  let draft = $state(null), editing = $state(false), env = $state(''), base = null, conflict = $state.raw(null);
  const duplicate = $derived(draft && !editing && agents?.some(a => a.name === draft.name));
  const names = $derived(env.trim() ? env.trim().split(/\s+/) : []);
  const invalid = $derived(names.some(n => !/^[A-Z0-9_]+$/.test(n) || /^(ENTROPY_|OPENCODE_SERVER_)/.test(n)));
  async function load() {
    error = ''; agents = null;
    try { agents = await api(path); }
    catch (e) { error = e.message; }
  }
  onMount(load);
  const agentForm = a => ({command: a.command ?? '', args: [...(a.args ?? [])], env_names: [...(a.env_names ?? [])]});
  const show = form => { draft = {...draft, command: form.command, args: [...form.args]}; env = form.env_names.join('\n'); };
  async function edit(a) {
    writeError = ''; editing = !!a;
    draft = {name: a?.name ?? '', command: a?.command ?? '', args: [...(a?.args ?? [])]};
    env = (a?.env_names ?? []).join('\n');
    base = a ? agentForm(a) : null; conflict = null;
    await tick();
    document.getElementById(editing ? 'acp-command' : 'acp-name')?.focus();
  }
  async function change(name, record) {
    writeError = '';
    const url = `${path}/${enc(name)}`;
    if (!await submit(async () => {
      if (record && !base) await put(url, record);
      else if (record) try {
        // The save sends the whole registration without a version, so it is compared with the stored one first.
        await saveOver({what: 'agent registration', form: agentForm($state.snapshot(record)), original: base, write: () => put(url, record),
          read: async () => { const row = (await api(path)).find(a => a.name === name); return row ? {form: agentForm(row)} : null; }});
      } catch (e) {
        if (e.newer) { base = e.newer.original; show(e.newer.form); conflict = conflictRows(e.newer.changes, {command: 'Executable', args: 'Arguments', env_names: 'Environment variable names'}, ({field, value}) => (field === 'args' ? value.join('\n') || 'none' : undefined)); }
        // The next press registers the agent again.
        else if (e.gone) { base = null; editing = false; agents = agents.filter(a => a.name !== name); }
        throw e;
      }
      else await del(url);
      draft = null;
      await load();
    }, record ? 'ACP agent saved.' : 'ACP registration removed.', name)) writeError = ui.failure;
  }
</script>

<div class="grid-2">
  {#key ui.project}<AcpPrompt project={ui.project} {agents} registryError={error} {onstart}
    onregister={saveNeed ? null : () => draft ? document.getElementById('acp-name')?.focus() : edit()} />{/key}
  <section class="panel" aria-labelledby="acp-registry">
    <header><h2 id="acp-registry">Registered agents {#if agents}<span class="count">{agents.length}</span>{/if}</h2>
      {#if !draft}<button class="btn small" disabled={!agents || ui.busy || !!saveNeed} onclick={() => edit()}>Register agent</button>{/if}
    </header>
    <div class="body stack">
      <RoleNeed need={saveNeed} role="admin" what="agent registration" />
      {#if error}<p class="note bad" role="alert">{error} <button class="btn small" onclick={load}>Retry</button></p>
      {:else if !agents}<PanelSkeleton label="Loading ACP agents..." />
      {:else if draft}
        <form class="form" onsubmit={e => { e.preventDefault(); change(draft.name, {...draft, env_names: names}); }}>
          <label class="field"><span>Registration name</span>
            <input id="acp-name" required maxlength="96" pattern="[A-Za-z0-9_\-]+" title="Use letters, numbers, hyphens or underscores." readonly={editing} bind:value={draft.name} />
          </label>
          {#if duplicate}<p class="note warn" role="alert">That name is registered. Edit the existing agent instead.</p>{/if}
          <label class="field"><span>Executable</span><input id="acp-command" required bind:value={draft.command} /></label>
          <p class="hint">Use a trusted program on the controller. Do not put secrets in the command or arguments.</p>
          {#each draft.args as arg, i}
            <div class="inline-form">
              <label class="field"><span>Argument {i + 1}</span><input bind:value={draft.args[i]} /></label>
              <button type="button" class="btn" aria-label="Remove argument {i + 1}" onclick={() => draft.args.splice(i, 1)}>Remove</button>
            </div>
          {/each}
          <div><button type="button" class="btn small" onclick={() => draft.args.push('')}>Add argument</button></div>
          <label class="field"><span>Environment variable names (optional)</span>
            <textarea rows="2" bind:value={env} spellcheck="false" autocomplete="off" aria-invalid={invalid}></textarea>
          </label>
          <p class="hint">One name per line. The controller supplies the values if the profile allows them.</p>
          {#if invalid}<p role="alert" class="note warn">Use uppercase letters, numbers and underscores only. Do not enter values or reserved names.</p>{/if}
          {#if conflict}{#key conflict}<EditConflict what="agent registration" save="Save agent" rows={conflict} disabled={ui.busy} onuse={() => { show(base); conflict = null; }} />{/key}{/if}
          <div class="cluster">
            <button class="btn primary" disabled={ui.busy || !!saveNeed || duplicate || invalid || !draft.command.trim() || !draft.name}>Save agent</button>
            <button class="btn" type="button" disabled={ui.busy} onclick={() => { draft = null; writeError = ''; }}>Cancel</button>
          </div>
        </form>
      {:else if !agents.length}
        <p class="hint">No agents registered. An admin can add a program that supports the Agent Client Protocol (ACP).</p>
      {:else}
        {#each agents as a (a.name)}
          <div class="between wrap-any">
            <div class="grow"><b>{a.name}</b><p class="sub">{a.command}</p></div>
            <div class="cluster">
              <button class="btn small" disabled={ui.busy || !!saveNeed} onclick={() => edit(a)}>Edit</button>
              <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || !!deleteNeed} onconfirm={() => change(a.name)} />
            </div>
          </div>
        {/each}
      {/if}
      {#if writeError}<p class="note bad" role="alert">{writeError}</p>{/if}
    </div>
  </section>
</div>
