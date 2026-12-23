<script>
  import {api, enc} from '../lib/api.js';
  import {ui} from '../lib/store.svelte.js';
  import {PUBLISH_POLICIES} from '../lib/review.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';

  let {project, revision, policy, busy, approve} = $props();
  let options = $state([]), loading = $state(true), error = $state('');
  let selected = $state(''), action = $state('branch'), removed = $state('');
  const target = $derived(options.find(option => option.value === selected));
  const draft = $derived(target?.platform === 'gitlab' ? 'draft MR' : 'draft PR');
  const selection = $derived(target && {
    upstream_id: target.id, repository_key: target.repository_key, candidate_revision: revision, action,
  });

  $effect(() => {
    if (!revision) return;
    ui.loadedAt;
    let current = true;
    api(`/projects/${enc(project)}/forge/upstreams`, {cache: 'no-store'}).then(rows => {
      if (!current) return;
      options = rows.filter(row => row?.id && row.repository_key && row.host && row.repository &&
        ['github', 'gitlab'].includes(row.platform) && Array.isArray(row.roles) && row.roles.includes('publish_target'))
        .map(row => ({...row, value: JSON.stringify([row.id, row.repository_key]), label: `${row.host}/${row.repository}`, sub: row.platform}));
      error = '';
      // Only a good read can remove the chosen destination, and the form says so: approval then uses the primary upstream.
      if (selected && !options.some(option => option.value === selected)) { removed = chosen; selected = ''; action = 'branch'; }
    }).catch(() => {
      if (!current) return;
      error = options.length ? 'the newest destinations. The last list is shown.' : 'Secondary destinations unavailable.';
    }).finally(() => { if (current) loading = false; });
    return () => { current = false; };
  });
  let chosen = '';
  function choose() { action = 'branch'; removed = ''; chosen = target?.label ?? ''; }
</script>

{#if revision}
  <Combo label="Secondary destination" bind:value={selected} {options} {loading} {error}
    disabled={busy} clearable={!busy} onchange={choose}
    placeholder="Use primary upstream" empty="No secondary publish targets registered." />
{/if}
{#if removed}<p class="note warn slim wrap-any" role="alert" data-destination-removed>The destination <strong>{removed}</strong> is not registered any more. Approval now uses the primary upstream. Choose another destination if you do not want this.</p>{/if}
{#if target}
  <label class="field">Publication action
    <select bind:value={action} disabled={busy}>
      <option value="branch">Push branch only</option>
      <option value="draft_pr">Push branch and open {draft}</option>
    </select>
  </label>
  <p class="note info wrap-any" role="status">
    {action === 'branch' ? 'Push branch only' : `Push branch and open ${draft}`} on
    <strong>{target.label}</strong> at <code>{revision}</code>.
    This replaces primary publication. No merge. Create releases outside Entropy.
  </p>
  {#if !target.credential_stored}<p class="hint">Store a token for this target in Forge before approval.</p>{/if}
{:else}
  <p class="hint">Approval requests publication: {PUBLISH_POLICIES[policy].label}.</p>
{/if}
<div>
  {#key JSON.stringify([selection, target?.credential_stored])}
    <ConfirmButton danger={false} label="Approve" disabled={busy || (!!selected && !target?.credential_stored)}
      confirmLabel={target ? action === 'branch' ? 'Confirm branch push' : `Confirm ${draft}` : 'Confirm publication request'}
      onconfirm={() => approve(selection)} />
  {/key}
</div>
