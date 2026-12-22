<script>
  import {onMount} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {ui, projectLabel, submit} from '../lib/store.svelte.js';
  import {blockOf} from '../lib/auth.js';
  import {profileOptions, profilesPath} from '../lib/profiles.js';
  import Combo from './Combo.svelte';
  import AcpModelPicker from './AcpModelPicker.svelte';
  import RoleNeed from './RoleNeed.svelte';

  let {project, session = null, agents = null, registryError = '', onstart, onregister = null} = $props();
  let agent = $state(''), profile = $state(''), prompt = $state(''), error = $state('');
  let profiles = $state(null), profileError = $state('');
  let modelId = $state(''), blocked = $state(false);
  const path = $derived(`/projects/${enc(project)}/acp/prompt`);
  const need = $derived(blockOf(ui.auth, 'POST', path, {signedIn: true}));
  const options = $derived((agents ?? []).map(a => ({value: a.name, label: a.name, sub: a.command})));
  // A poll replaces the session object; the model list must not start again for the same session.
  const sessionId = $derived(session?.id);
  const selected = $derived(session?.agent ?? (!registryError && options.some(o => o.value === agent) ? agent : ''));
  const ready = $derived(project && selected && !need && !ui.busy && !blocked && prompt.trim());
  onMount(async () => {
    if (!project || session) return;
    try { profiles = (await api(profilesPath(project))).profiles; }
    catch (e) { profileError = e.message; }
  });
  async function send(e) {
    e.preventDefault();
    if (!ready) return;
    error = '';
    const body = {agent: selected, prompt: prompt.trim()};
    if (modelId) body.model_id = modelId;
    if (session) body.session_id = session.id;
    else if (profile) body.profile_id = profile;
    if (!await submit(async () => {
      const {session_id} = await post(path, body);
      prompt = '';
      await onstart(session_id);
    }, 'ACP prompt accepted.', body.agent)) error = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="acp-prompt">
  <header><h2 id="acp-prompt">{session ? 'Continue ACP session' : 'New ACP session'}</h2></header>
  <form class="body form" onsubmit={send}>
    {#if !project}
      <p class="note info">Open a project with a checkout to start a session.</p>
    {:else}
      <p class="hint wrap-any">{#if session}Continue with <b>{session.agent}</b> in <b>{projectLabel(project)}</b> using the same profile.
        {:else}Run an external agent in the sandbox for <b>{projectLabel(project)}</b>. Follow its progress in Sessions.{/if}</p>
      {#if !session}
        {#if agents?.length === 0 && !registryError}
          <div class="note info" data-acp-empty>
            No ACP agent is available.
            {#if onregister}
              <button type="button" class="btn small" disabled={ui.busy} onclick={onregister}>Set up an ACP agent</button>
            {:else}
              <span>Ask an administrator to register an agent.</span>
            {/if}
          </div>
        {/if}
        <Combo label="ACP agent" bind:value={agent} {options} loading={!agents && !registryError} error={registryError}
          placeholder="Search registered agents" empty="No ACP agents registered." disabled={ui.busy} />
        <Combo label="Profile" bind:value={profile} clearable options={profileOptions(profiles)} loading={!profiles && !profileError}
          error={profileError} placeholder="General (default)" empty="No active profiles." disabled={ui.busy} />
      {/if}
      <AcpModelPicker {project} agent={selected} {profile} {sessionId}
        disabled={ui.busy || !!need} bind:modelId bind:blocked />
      <label class="field"><span>{session ? 'Follow-up prompt' : 'Prompt'}</span>
        <textarea rows={session ? 3 : 5} required bind:value={prompt} disabled={ui.busy || !!need}></textarea>
      </label>
      {#if error}<p class="note bad" role="alert">{error}</p>{/if}
      <div class="cluster">
        <button class="btn primary" disabled={!ready}>{session ? 'Resume session' : 'Start session'}</button>
        <RoleNeed {need} role="operator" what="ACP prompts" />
      </div>
    {/if}
  </form>
</section>
