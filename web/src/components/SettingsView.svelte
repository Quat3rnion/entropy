<script>
  import {onMount} from 'svelte';
  import ExtensionsView from './ExtensionsView.svelte';
  import UsageRing from './UsageRing.svelte';
  import Receipts from './Receipts.svelte';
  import ProjectLocation from './ProjectLocation.svelte';
  import ProjectEnroll from './ProjectEnroll.svelte';
  import SshNote from './SshNote.svelte';
  import {ui, submit, refreshHealth, refreshUsage, refreshAgents, projectRows, projectLabel, locateProject} from '../lib/store.svelte.js';
  import {api, post, put} from '../lib/api.js';
  import {directoryProblem, usageStats, pct, num, shortId, relTime, level, THRESHOLDS, REDACTION_RULES, redactText} from '../lib/format.js';

  const POLICY = {patch_only: 'Export a local patch.', draft_pr_mr: 'Open a draft pull or merge request.', human_approval: 'Require human approval before merge.', auto_merge: 'Allow merge after required checks pass.'};
  const GROUPS = [
    ['Controller', [['health', 'Health'], ['security', 'Security'], ['receipts', 'Action receipts']]],
    ['Workspace', [['location', 'Project location'], ['project', 'Publication policy'], ['agents', 'Agents'], ['extensions', 'Extensions']]],
    ['Observability', [['usage', 'Usage']]],
    ['Interface', [['display', 'Display']]]
  ];
  let agents = $state(null), global = $state(null), err = $state(''), probeText = $state('Authorization: Bearer abcd1234efgh5678 and token=hunter2 plus sk-abcdefghijkl');
  let g = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: ''});
  let a = $state({name: '', soul_md: '', system_prompt: '', model: '', tools: '', scope: 'global'});
  const scopeLabel = s => (typeof s === 'string' ? s : s?.project ? `project ${shortId(s.project)}` : 'unknown');
  const toolsOf = text => text.split(',').map(x => x.trim()).filter(Boolean);
  const stats = $derived(usageStats(ui.usage));
  const current = $derived(projectRows().rows.find(r => r.id === ui.project));
  let relocate = $state('');
  const relocateBad = $derived(directoryProblem(relocate));
  const lat = $derived(ui.health?.error ? 'bad' : level(ui.health?.ms, THRESHOLDS.latencyMs));
  const plain = typeof location !== 'undefined' && location.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(location.hostname);

  async function loadAgents() {
    try {
      const r = await api('/agents'); agents = r.agents; global = r.global; err = ''; refreshAgents();
      if (r.global) g = {name: r.global.name, soul_md: r.global.soul_md, system_prompt: r.global.system_prompt, model: r.global.model, tools: r.global.tool_allow.join(', ')};
    } catch (e) { err = e.message; }
  }
  onMount(() => { refreshHealth(); refreshUsage(); loadAgents(); });

  const saveGlobal = () => submit(async () => {
    await put('/agents/global', {name: g.name.trim() || 'orchestrator', soul_md: g.soul_md, system_prompt: g.system_prompt, model: g.model.trim(), tool_allow: toolsOf(g.tools), scope: 'global'});
    await loadAgents();
  }, 'Default orchestrator saved.', 'orchestrator');
  const saveAgent = () => submit(async () => {
    await post('/agents', {name: a.name.trim(), soul_md: a.soul_md, system_prompt: a.system_prompt, model: a.model.trim(), tool_allow: toolsOf(a.tools),
      scope: a.scope === 'project' ? {project: ui.project} : 'global'});
    await loadAgents();
  }, 'Agent saved.', a.name.trim());
  const edit = d => { a = {name: d.name, soul_md: d.soul_md, system_prompt: d.system_prompt, model: d.model, tools: d.tool_allow.join(', '), scope: typeof d.scope === 'string' ? 'global' : 'project'}; };
</script>

<div class="stack">
  <div class="view-head"><h1 style="font-size:var(--fs-lg)">Control Center</h1><span class="faint">Controller, workspace and interface settings in one place. Read-only unless a form is shown.</span></div>
  <div class="cc">
    <nav class="cc-nav" aria-label="Control Center sections">
      {#each GROUPS as [name, items] (name)}
        <div class="group"><span class="eyebrow">{name}</span>
          {#each items as [id, label] (id)}
            <button aria-current={ui.cc === id ? 'page' : undefined} onclick={() => (ui.cc = id)}>{label}{#if id === 'receipts' && ui.receipts.length}<span class="count">{ui.receipts.length}</span>{/if}</button>
          {/each}
        </div>
      {/each}
    </nav>

    <div class="stack" id="cc-panel">
    {#if ui.cc === 'health'}
      <section class="panel" aria-labelledby="h-h">
        <header><h2 id="h-h">Controller health</h2>
          <span class="badge" data-tone={lat}><span class="shape" aria-hidden="true"></span>{ui.health?.error ? 'unreachable' : ui.health ? ui.health.status : 'checking'}</span></header>
        <div class="body">
          {#if ui.health?.error}<p class="note bad" role="alert">GET /api/health failed: {ui.health.error}</p>{/if}
          <dl class="kv">
            <dt>Status</dt><dd>{ui.health?.status ?? 'checking...'}</dd>
            <dt>Round trip</dt><dd>{ui.health?.ms != null ? `${ui.health.ms} ms` : 'not measured'} <span class="faint">measured by this browser</span></dd>
            <dt>Checked</dt><dd>{ui.health?.at ? relTime(new Date(ui.health.at).toISOString(), ui.now) : 'not yet'}</dd>
            <dt>Board refreshed</dt><dd>{ui.loadedAt ? relTime(new Date(ui.loadedAt).toISOString(), ui.now) : 'not yet'}</dd>
            <dt>Polling</dt><dd>Every 5 seconds while the tab is visible. No push stream is used.</dd>
            <dt>Thresholds</dt><dd>Round trip: amber from {THRESHOLDS.latencyMs[0]} ms, red from {THRESHOLDS.latencyMs[1]} ms. Board age: amber from {THRESHOLDS.boardAgeS[0]} s, red from {THRESHOLDS.boardAgeS[1]} s. These are interface thresholds, not controller policy.</dd>
          </dl>
        </div>
      </section>

    {:else if ui.cc === 'security'}
      <section class="panel" aria-labelledby="s1-h">
        <header><h2 id="s1-h">Connection and trust</h2>
          <span class="badge" data-tone={ui.health?.error ? 'bad' : ui.health ? 'ok' : 'unknown'}><span class="shape" aria-hidden="true"></span>{ui.health?.error ? 'controller unreachable' : ui.health ? 'controller connected' : 'checking'}</span></header>
        <div class="body">
          {#if plain}<p class="note warn"><b>Plain HTTP.</b> This page is served over HTTP on a non-loopback address, so traffic on the network path is not encrypted. Reach it through a private network path such as Tailscale or SSH, not a public address.</p>{/if}
          <dl class="kv">
            <dt>Origin</dt><dd><code>{typeof location !== 'undefined' ? location.origin : 'unknown'}</code>, same-origin <code>/api</code> proxy</dd>
            <dt>Login</dt><dd>None in this page. It holds no credential, token or session. Who may reach <code>/api</code> is decided by the network path and the controller.</dd>
            <dt>Trust</dt><dd>Enforced by the controller. This page is a management surface and not a security boundary. Tool allowlists, claims, budgets and publication policy are never decided here.</dd>
            <dt>Publication policy</dt><dd>{#if !ui.project}Open a project to read it.{:else if ui.settings}<code>{ui.settings.policy ?? 'unavailable'}</code>, enforced by {ui.settings.enforced_by ?? 'unavailable'}{:else}Unavailable.{/if}</dd>
          </dl>
        </div>
      </section>
      <section class="panel" aria-labelledby="s2-h">
        <header><h2 id="s2-h">Log redaction policy</h2><span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>active in this page</span></header>
        <div class="body">
          <p class="muted">Before display, this page masks secrets in event details, raw event JSON, transcripts, trace events and extension configuration. It is a display filter in the browser. It does not replace redaction in the controller.</p>
          <ul class="plain stack tight">
            <li class="note">A field whose name contains key, token, secret, passw, authorization, credential or cookie shows <code>[redacted]</code>.</li>
            {#each REDACTION_RULES as r (r.id)}<li class="note">{r.label}.</li>{/each}
          </ul>
          <label class="field"><span>Try the filter (text stays in this page)</span><textarea rows="2" bind:value={probeText}></textarea></label>
          <pre class="block" aria-label="Redacted result">{redactText(probeText)}</pre>
        </div>
      </section>

    {:else if ui.cc === 'receipts'}
      <section class="panel" aria-labelledby="r-h">
        <header><h2 id="r-h">Action receipts {#if ui.receipts.length}<span class="count">{ui.receipts.length}</span>{/if}</h2></header>
        <div class="body flush"><div style="padding: var(--s-3) var(--s-4)"><p class="hint">Each row is an action this browser tab sent, with the controller's answer. Receipts live in memory and clear on reload. The controller's own event log is authoritative.</p></div>
          <Receipts limit={50} /></div>
      </section>

    {:else if ui.cc === 'location'}
      <section class="panel" aria-labelledby="pl-h">
        <header><h2 id="pl-h">Project location</h2>{#if ui.project}<span class="faint small">{projectLabel(ui.project)}</span>{/if}</header>
        <div class="body">
          {#if !ui.project}<p class="hint">Open a project to read its location.</p>
          {:else}
            {#if ui.projectsError}<p class="note warn" role="status">The project list could not be refreshed ({ui.projectsError}). The location below is the last list received.</p>{/if}
            <ProjectLocation project={current} />
            <p class="hint">Read from <code>GET /api/projects</code>. The directory is a path on the controller host, and it is shown in full here.</p>
            <form class="form narrow" onsubmit={async e => { e.preventDefault(); if (await locateProject(ui.project, relocate, projectLabel(ui.project))) relocate = ''; }}>
              <label class="field"><span>{current?.directory ? 'Replace the enrolled checkout' : 'Enroll an existing checkout'} (directory on the controller host)</span>
                <input bind:value={relocate} autocomplete="off" spellcheck="false" placeholder="/path/to/checkout" aria-invalid={relocateBad ? 'true' : undefined} aria-describedby="reloc-h"></label>
              <p id="reloc-h" class="hint" class:bad-t={relocateBad}>{relocateBad || 'The controller checks that it is a Git checkout and reads the branch. A rejected path shows the controller error and changes nothing.'}</p>
              <div><button class="btn primary" disabled={ui.busy || !relocate.trim() || !!relocateBad}>Enroll checkout</button></div>
            </form>
          {/if}
        </div>
      </section>
      <section class="panel" aria-labelledby="pe-h">
        <header><h2 id="pe-h">Create, enroll or clone a project</h2></header>
        <div class="body"><ProjectEnroll wide /></div>
      </section>
      <SshNote />

    {:else if ui.cc === 'project'}
      <section class="panel" aria-labelledby="p-h">
        <header><h2 id="p-h">Publication policy</h2></header>
        <div class="body">
          {#if !ui.project}<p class="hint">Open a project to read its policy.</p>
          {:else if ui.settings}
            <dl class="kv"><dt>Policy</dt><dd><code>{ui.settings.policy ?? 'Unavailable'}</code></dd><dt>Meaning</dt><dd>{POLICY[ui.settings.policy] ?? 'Unknown policy'}</dd>
              <dt>Enforced by</dt><dd>{ui.settings.enforced_by ?? 'Unavailable'}</dd><dt>Project ID</dt><dd><code>{ui.project}</code></dd></dl>
            <p class="note info">Read-only. This page cannot change the policy; the controller enforces it.</p>
          {:else}<p class="hint err">Settings unavailable.</p>{/if}
        </div>
      </section>

    {:else if ui.cc === 'agents'}
      {#if err}<p class="note bad" role="alert">{err}</p>{/if}
      <p class="note info">A SOUL.md and a system prompt shape identity. They do not grant permissions: the tool allowlist is enforced by the controller.</p>
      <section class="panel" aria-labelledby="ao-h">
        <header><h2 id="ao-h">Default orchestrator</h2></header>
        {#if !global}<div class="body"><p class="hint">Loading...</p></div>{:else}
          <form class="body form" onsubmit={e => { e.preventDefault(); saveGlobal(); }}>
            <div class="split"><label class="field"><span>Name</span><input bind:value={g.name}></label><label class="field"><span>Model (empty leaves the choice to the caller)</span><input bind:value={g.model}></label></div>
            <label class="field"><span>SOUL.md</span><textarea rows="5" bind:value={g.soul_md}></textarea></label>
            <label class="field"><span>System prompt</span><textarea rows="5" bind:value={g.system_prompt}></textarea></label>
            <label class="field"><span>Tool allowlist (comma-separated)</span><input bind:value={g.tools}></label>
            <div><button class="btn primary" disabled={ui.busy}>Save orchestrator</button></div>
          </form>
        {/if}
      </section>
      <section class="panel" aria-labelledby="ad-h">
        <header><h2 id="ad-h">Defined agents {#if agents}<span class="count">{agents.length}</span>{/if}</h2></header>
        <div class="body">
          {#if !agents}<p class="hint">Loading...</p>{:else if !agents.length}<p class="hint">No named agents are defined.</p>{/if}
          {#each agents ?? [] as d (d.name)}
            <article class="item-card"><div class="between"><b>{d.name}</b><span class="faint small">{scopeLabel(d.scope)} | model {d.model || 'caller decides'} | tools {d.tool_allow.length}</span>
              <button class="btn small" onclick={() => edit(d)}>Edit</button></div></article>
          {/each}
        </div>
      </section>
      <section class="panel" aria-labelledby="au-h">
        <header><h2 id="au-h">Define or update an agent</h2></header>
        <form class="body form" onsubmit={e => { e.preventDefault(); saveAgent(); }}>
          <div class="split"><label class="field"><span>Name (case-sensitive)</span><input required bind:value={a.name}></label>
            <label class="field"><span>Scope</span><select bind:value={a.scope}><option value="global">Global</option><option value="project" disabled={!ui.project}>This project</option></select></label></div>
          <label class="field"><span>Model</span><input bind:value={a.model}></label>
          <label class="field"><span>SOUL.md</span><textarea rows="4" bind:value={a.soul_md}></textarea></label>
          <label class="field"><span>System prompt</span><textarea rows="4" bind:value={a.system_prompt}></textarea></label>
          <label class="field"><span>Tool allowlist (comma-separated)</span><input bind:value={a.tools}></label>
          <div><button class="btn primary" disabled={ui.busy || !a.name.trim()}>Save agent</button></div>
        </form>
      </section>

    {:else if ui.cc === 'extensions'}
      <ExtensionsView />

    {:else if ui.cc === 'usage'}
      <section class="panel" aria-labelledby="u-h">
        <header><h2 id="u-h">Usage, all sessions</h2><a class="btn small" href="/api/usage/export" target="_blank" rel="noopener">Open raw usage export (JSON)</a></header>
        <div class="body">
          {#if ui.usageError}<p class="note bad" role="alert">{ui.usageError}</p>{:else if !ui.usage}<p class="hint">Loading usage...</p>
          {:else}
            <div class="usage-cue"><UsageRing share={stats.cacheShare} /><p class="muted small">Ring: cache read share of input-side tokens. The API reports no context window size, so there is no "context used" gauge.</p></div>
            <dl class="kv">
              <dt>Records</dt><dd>{num(ui.usage.records)}</dd><dt>Input tokens</dt><dd>{num(ui.usage.input_tokens)}</dd><dt>Output tokens</dt><dd>{num(ui.usage.output_tokens)}</dd>
              <dt>Cache read / write</dt><dd>{num(ui.usage.cache_read_tokens)} / {num(ui.usage.cache_write_tokens)}</dd>
              <dt>Cache read share</dt><dd>{pct(stats.cacheShare)} <span class="faint">cache read / (input + cache read + cache write)</span></dd>
              <dt>Cost</dt><dd>{stats.cost === null ? 'not reported' : stats.cost.toFixed(4)}</dd><dt>Latency (sum)</dt><dd>{num(ui.usage.latency_ms)} ms</dd>
            </dl>
            {#if !ui.usage.records}<p class="note info">No usage has been recorded. Zero means nothing recorded.</p>{/if}
          {/if}
        </div>
      </section>

    {:else}
      <section class="panel" aria-labelledby="d-h">
        <header><h2 id="d-h">Display</h2></header>
        <div class="body">
          <fieldset class="field"><legend>Theme</legend>
            <div class="cluster"><label class="check"><input type="radio" name="theme" value="dark" bind:group={ui.theme}> Dark</label>
              <label class="check"><input type="radio" name="theme" value="light" bind:group={ui.theme}> Light</label></div></fieldset>
          <fieldset class="field"><legend>Row density</legend>
            <div class="cluster"><label class="check"><input type="radio" name="dens" value="compact" bind:group={ui.density}> Compact</label>
              <label class="check"><input type="radio" name="dens" value="comfortable" bind:group={ui.density}> Comfortable</label></div></fieldset>
          <p class="hint">Both themes use the same geometry. Choices are saved in this browser.</p>
        </div>
      </section>
    {/if}
    </div>
  </div>
</div>
