<script>
  import {onMount} from 'svelte';
  import Tabs from './Tabs.svelte';
  import ExtensionsView from './ExtensionsView.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, put} from '../lib/api.js';
  import {usageStats, pct, num, shortId, relTime} from '../lib/format.js';

  const POLICY = {patch_only: 'Export a local patch.', draft_pr_mr: 'Open a draft pull or merge request.', human_approval: 'Require human approval before merge.', auto_merge: 'Allow merge after required checks pass.'};
  let tab = $state('project'), health = $state(''), agents = $state(null), global = $state(null), err = $state(''), usage = $state(null), usageErr = $state('');
  let g = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: ''});
  let a = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: '', scope: 'global'});
  const tabs = [{id: 'project', label: 'Project'}, {id: 'agents', label: 'Agents'}, {id: 'extensions', label: 'Extensions'}, {id: 'usage', label: 'Usage'}];
  const scopeLabel = s => (typeof s === 'string' ? s : s?.project ? `project ${shortId(s.project)}` : 'unknown');
  const toolsOf = text => text.split(',').map(x => x.trim()).filter(Boolean);
  const stats = $derived(usageStats(usage));

  async function loadAgents() {
    try {
      const r = await api('/agents'); agents = r.agents; global = r.global; err = '';
      if (r.global) g = {name: r.global.name, soul_md: r.global.soul_md, system_prompt: r.global.system_prompt, model: r.global.model, tools: r.global.tool_allow.join(', ')};
    } catch (e) { err = e.message; }
  }
  async function loadUsage() { try { usage = await api('/usage'); usageErr = ''; } catch (e) { usageErr = e.message; } }
  onMount(() => { api('/health').then(h => { health = h.status; }).catch(e => { health = `unreachable: ${e.message}`; }); loadAgents(); loadUsage(); });

  const saveGlobal = () => submit(async () => {
    await put('/agents/global', {name: g.name.trim() || 'orchestrator', soul_md: g.soul_md, system_prompt: g.system_prompt, model: g.model.trim(), tool_allow: toolsOf(g.tools), scope: 'global'});
    await loadAgents();
  }, 'Default orchestrator saved.');
  const saveAgent = () => submit(async () => {
    await post('/agents', {name: a.name.trim(), soul_md: a.soul_md, system_prompt: a.system_prompt, model: a.model.trim(), tool_allow: toolsOf(a.tools),
      scope: a.scope === 'project' ? {project: ui.project} : 'global'});
    await loadAgents();
  }, 'Agent saved.');
  const edit = d => { a = {name: d.name, soul_md: d.soul_md, system_prompt: d.system_prompt, model: d.model, tools: d.tool_allow.join(', '), scope: typeof d.scope === 'string' ? 'global' : 'project'}; };
</script>

<section class="pad settings">
  <Tabs {tabs} bind:value={tab} label="Settings sections" idPrefix="se" />
  <div id="se-panel" role="tabpanel" aria-labelledby="se-{tab}" tabindex="-1">
  {#if tab === 'project'}
    <h3>Controller</h3>
    <dl class="kv"><dt>Health</dt><dd>{health || 'checking...'}</dd><dt>Board refreshed</dt><dd>{ui.loadedAt ? relTime(new Date(ui.loadedAt).toISOString()) : 'not yet'}</dd></dl>
    <h3>Publication policy</h3>
    {#if !ui.project}<p class="hint">Open a project to read its policy.</p>
    {:else if ui.settings}
      <dl class="kv"><dt>Policy</dt><dd><code>{ui.settings.policy ?? 'Unavailable'}</code></dd><dt>Meaning</dt><dd>{POLICY[ui.settings.policy] ?? 'Unknown policy'}</dd>
        <dt>Enforced by</dt><dd>{ui.settings.enforced_by ?? 'Unavailable'}</dd><dt>Project ID</dt><dd><code>{ui.project}</code></dd></dl>
      <p class="hint">Read-only. This page cannot change the policy; the controller enforces it.</p>
    {:else}<p class="hint err">Settings unavailable.</p>{/if}
    <h3>Display</h3>
    <div class="actions">
      <label class="check"><input type="radio" name="theme" value="dark" bind:group={ui.theme}> Dark</label>
      <label class="check"><input type="radio" name="theme" value="light" bind:group={ui.theme}> Light</label>
      <label class="check"><input type="radio" name="dens" value="compact" bind:group={ui.density}> Compact</label>
      <label class="check"><input type="radio" name="dens" value="comfortable" bind:group={ui.density}> Comfortable</label>
    </div>

  {:else if tab === 'agents'}
    {#if err}<p class="alert" role="alert">{err}</p>{/if}
    <p class="hint">A SOUL.md and a system prompt shape identity. They do not grant permissions: the tool allowlist is enforced by the controller.</p>
    <h3>Default orchestrator</h3>
    {#if !global}<p class="hint">Loading...</p>{:else}
      <form class="form" onsubmit={e => { e.preventDefault(); saveGlobal(); }}>
        <div class="split"><label class="field"><span>Name</span><input bind:value={g.name}></label><label class="field"><span>Model (empty leaves the choice to the caller)</span><input bind:value={g.model}></label></div>
        <label class="field"><span>SOUL.md</span><textarea rows="5" bind:value={g.soul_md}></textarea></label>
        <label class="field"><span>System prompt</span><textarea rows="5" bind:value={g.system_prompt}></textarea></label>
        <label class="field"><span>Tool allowlist (comma-separated)</span><input bind:value={g.tools}></label>
        <div><button class="btn primary" disabled={ui.busy}>Save orchestrator</button></div>
      </form>
    {/if}
    <h3>Defined agents {#if agents}<span class="count">{agents.length}</span>{/if}</h3>
    {#if !agents}<p class="hint">Loading...</p>{:else if !agents.length}<p class="hint">No named agents are defined.</p>{/if}
    {#each agents ?? [] as d (d.name)}
      <article class="item-card"><div class="between"><b>{d.name}</b><span class="faint">{scopeLabel(d.scope)} | model {d.model || 'caller decides'} | tools {d.tool_allow.length}</span>
        <button class="btn small" onclick={() => edit(d)}>Edit</button></div></article>
    {/each}
    <h3>Define or update an agent</h3>
    <form class="form" onsubmit={e => { e.preventDefault(); saveAgent(); }}>
      <div class="split"><label class="field"><span>Name (case-sensitive)</span><input required bind:value={a.name}></label>
        <label class="field"><span>Scope</span><select bind:value={a.scope}><option value="global">Global</option><option value="project" disabled={!ui.project}>This project</option></select></label></div>
      <label class="field"><span>Model</span><input bind:value={a.model}></label>
      <label class="field"><span>SOUL.md</span><textarea rows="4" bind:value={a.soul_md}></textarea></label>
      <label class="field"><span>System prompt</span><textarea rows="4" bind:value={a.system_prompt}></textarea></label>
      <label class="field"><span>Tool allowlist (comma-separated)</span><input bind:value={a.tools}></label>
      <div><button class="btn primary" disabled={ui.busy || !a.name.trim()}>Save agent</button></div>
    </form>

  {:else if tab === 'extensions'}
    <ExtensionsView />

  {:else}
    <h3>Usage, all sessions</h3>
    {#if usageErr}<p class="alert" role="alert">{usageErr}</p>{:else if !usage}<p class="hint">Loading usage...</p>
    {:else}
      <dl class="kv">
        <dt>Records</dt><dd>{num(usage.records)}</dd><dt>Input tokens</dt><dd>{num(usage.input_tokens)}</dd><dt>Output tokens</dt><dd>{num(usage.output_tokens)}</dd>
        <dt>Cache read / write</dt><dd>{num(usage.cache_read_tokens)} / {num(usage.cache_write_tokens)}</dd>
        <dt>Cache read share</dt><dd>{pct(stats.cacheShare)} <span class="faint">cache read / (input + cache read + cache write)</span></dd>
        <dt>Cost</dt><dd>{stats.cost === null ? 'not reported' : stats.cost.toFixed(4)}</dd><dt>Latency (sum)</dt><dd>{num(usage.latency_ms)} ms</dd>
      </dl>
      {#if !usage.records}<p class="hint">No usage has been recorded. Zero means nothing recorded.</p>{/if}
      <p><a href="/api/usage/export" target="_blank" rel="noopener">Open raw usage export (JSON)</a></p>
    {/if}
  {/if}
  </div>
</section>
