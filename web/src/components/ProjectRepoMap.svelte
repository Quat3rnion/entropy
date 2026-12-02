<script>
  import {onMount} from 'svelte';
  import Dialog from './Dialog.svelte';
  import RepoMap from './RepoMap.svelte';
  import {api, enc} from '../lib/api.js';
  import {repoMapOf} from '../lib/repo-map.js';

  let {project, label, now, onclose} = $props();
  let map = $state(null), error = $state(''), absent = $state(false), loading = $state(true);
  let token = 0;
  async function load() {
    const t = ++token;
    loading = true;
    error = '';
    try {
      const response = await api(`/projects/${enc(project)}/repo-map`);
      if (t !== token) return;
      map = repoMapOf(response);
      if (!map) error = 'The controller returned an invalid repository map.';
    } catch (err) {
      if (t !== token) return;
      absent = /\(404\)/.test(err.message);
      if (!absent) error = err.message;
    } finally {
      if (t === token) loading = false;
    }
  }
  onMount(() => { load(); return () => { token++; }; });
</script>

<Dialog title="Repository map: {label}" {onclose}>
  {#if loading}<p class="hint" role="status">Loading repository map...</p>
  {:else if absent}<p class="note warn" role="status">This controller does not have a repository map endpoint.</p>
  {:else if error}<p class="note bad" role="alert">{error}</p>
  {:else if map}<RepoMap {map} {now} />{/if}
  {#snippet foot()}
    {#if !absent}<button class="btn" type="button" onclick={load} disabled={loading}>{error || map?.status === 'building' ? 'Retry' : 'Refresh'}</button>{/if}
  {/snippet}
</Dialog>
