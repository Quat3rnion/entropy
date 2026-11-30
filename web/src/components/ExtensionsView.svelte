<script>
  // Skills and MCP servers: a catalog the controller keeps. The browser only edits records. It never runs a skill, starts an MCP server or
  // opens a connection; the controller enforces trust (install needs an explicit trust decision and a note).
  import {onMount} from 'svelte';
  import Tabs from './Tabs.svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit, projectLabel} from '../lib/store.svelte.js';
  import {api, post, put, del, enc} from '../lib/api.js';
  import {redactDeep, relTime, clock} from '../lib/format.js';
  import {configDraft, configParse, configProblem, sameJson} from '../lib/settings.js';
  import {splitExtensions, statusInfo, trustInfo, scopeLabel, scopeKey, installProblem, extensionPayload, extensionFormProblem, listQuery} from '../lib/management.js';

  let tab = $state('installed'), kind = $state('skill'), scope = $state('all'), q = $state('');
  let list = $state(null), err = $state(''), tests = $state({}), trust = $state({}), cfgSel = $state(''), showAdd = $state(false);
  const blank = () => ({kind: 'skill', name: '', source: '', scope: 'user', instructions: '', transport: 'command', command: '', url: '', args: ''});
  let f = $state(blank());
  const tabs = [{id: 'installed', label: 'Installed'}, {id: 'catalog', label: 'Catalog'}, {id: 'config', label: 'Configuration'}];
  const uid = Math.random().toString(36).slice(2, 7);

  let token = 0;
  async function load() {
    const t = ++token, query = listQuery(kind, scope, ui.project);
    try { const r = await api(query); if (t === token) { for (const x of r) trust[x.id] ??= {ok: false, note: ''}; list = r; err = ''; } }
    catch (e) { if (t === token) { err = e.message; list = null; } }
  }
  onMount(load);
  $effect(() => { kind; scope; ui.project; list = null; load(); });
  $effect(() => { if (scope === 'project' && !ui.project) scope = 'all'; });

  const split = $derived(splitExtensions(list));
  const match = r => !q.trim() || [r.name, r.source, r.note, scopeLabel(r.scope, projectLabel)].join(' ').toLowerCase().includes(q.trim().toLowerCase());
  const installed = $derived(split.installed.filter(match));
  const catalog = $derived(split.catalog.filter(match));
  const missing = $derived(err && /\(404\)/.test(err));
  const KIND = {skill: 'skills', mcp: 'MCP servers'};
  const configChoices = $derived((list ?? []).map(r => ({value: r.id, label: r.name, sub: `${r.kind} | ${scopeLabel(r.scope, projectLabel)} | ${statusInfo(r).label}`})));
  const picked = $derived((list ?? []).find(r => r.id === cfgSel));
  const formProblem = $derived(extensionFormProblem(f));
  const addScope = $derived(f.scope === 'project' && ui.project ? `project:${ui.project}` : 'user');

  // Configuration editor. It edits the config only: the controller keeps trust, the install note and enabled state as they are, and the result says so.
  let cfgText = $state(''), cfgHidden = $state(false), cfgFor = $state(''), cfgErr = $state(''), cfgDone = $state(null);
  $effect(() => { const p = picked; if (!p) { cfgFor = ''; return; } if (cfgFor !== p.id) { cfgFor = p.id; const d = configDraft(p.config, redactDeep(p.config)); cfgText = d.text; cfgHidden = d.hidden; cfgErr = ''; cfgDone = null; } });
  const cfgParsed = $derived(configParse(cfgText));
  const cfgHint = $derived(cfgParsed.error ?? (picked ? configProblem(picked.kind, cfgParsed.value) : ''));
  const cfgDirty = $derived(!!picked && !cfgParsed.error && !sameJson(cfgParsed.value, picked.config));
  const resetCfg = () => { if (!picked) return; const d = configDraft(picked.config, redactDeep(picked.config)); cfgText = d.text; cfgHidden = d.hidden; cfgErr = ''; };
  async function saveCfg() {
    if (!picked || cfgParsed.error || ui.busy) return; cfgErr = ''; cfgDone = null; const before = {trusted: picked.trusted, status: picked.status, note: picked.note ?? '', id: picked.id};
    const ok = await submit(async () => { const r = await put(`/extensions/${enc(before.id)}/config`, {config: cfgParsed.value}); cfgDone = {before, after: {trusted: r.trusted, status: r.status, note: r.note ?? ''}}; await load(); return r; }, r => `Configuration of ${r.name} saved. Trust and enabled state were not changed.`, picked.name);
    if (!ok) cfgErr = ui.failure; else { cfgHidden = false; }
  }
  const add = () => submit(async () => { const r = await post('/extensions', extensionPayload(f, addScope)); kind = f.kind; f = blank(); showAdd = false; tab = 'catalog'; await load(); return r; }, r => `Added ${r.name} to the catalog. It is not installed.`, f.name.trim());
  const install = r => submit(async () => { const x = trust[r.id]; await post(`/extensions/${enc(r.id)}/install`, {trusted: x.ok, note: x.note.trim()}); trust[r.id] = {ok: false, note: ''}; await load(); }, `Installed ${r.name} with an explicit trust decision.`, r.name);
  const enable = (r, on) => submit(async () => { await post(`/extensions/${enc(r.id)}/enable`, {enabled: on}); await load(); }, `${r.name} ${on ? 'enabled' : 'disabled'}.`, r.name);
  const remove = r => submit(async () => { await del(`/extensions/${enc(r.id)}`); delete tests[r.id]; if (cfgSel === r.id) cfgSel = ''; await load(); }, `Removed ${r.name}.`, r.name);
  async function test(r) {
    tests[r.id] = {loading: true};
    try { tests[r.id] = {result: await post(`/extensions/${enc(r.id)}/test`, {})}; } catch (e) { tests[r.id] = {error: e.message}; }
  }
</script>

{#snippet badges(r)}
  {@const st = statusInfo(r)}{@const tr = trustInfo(r)}
  <span class="badges">
    <span class="badge plain" data-scope>{scopeLabel(r.scope, projectLabel)}</span>
    <span class="badge plain">{r.kind === 'mcp' ? 'MCP server' : 'skill'}</span>
    <span class="badge" data-tone={st.tone} data-status={r.status}><span class="shape" aria-hidden="true"></span>{st.label}</span>
    <span class="badge" data-tone={tr.tone} data-trust><span class="shape" aria-hidden="true"></span>{tr.label}</span>
  </span>
{/snippet}

{#snippet testbox(r)}
  {@const x = tests[r.id]}
  {#if x?.error}<p class="note bad" role="alert">Test failed: {x.error}</p>
  {:else if x?.result}<p class="note {x.result.ok ? 'ok' : 'bad'}" role="status" data-test={r.id}><b>{x.result.ok ? 'Configuration looks valid.' : 'Configuration problem.'}</b> {x.result.detail} <span class="faint">Config-only check: nothing was run and no connection was made.</span></p>{/if}
{/snippet}

<div class="stack">
<div class="note info" role="note">
  <b>The controller enforces trust.</b> This page edits catalog records. It never runs a skill, starts an MCP server or connects to one. Installing needs an explicit trust decision and a note, and the controller refuses it without both. Secrets are never entered here; they stay on the controller host.
</div>

<section class="panel" aria-labelledby="ex-h">
  <header><h2 id="ex-h">Extensions</h2>
    <div class="cluster">
      <label class="sel"><span class="sr">Type</span><select bind:value={kind}><option value="skill">Skills</option><option value="mcp">MCP servers</option></select></label>
      <label class="sel"><span class="sr">Scope</span><select bind:value={scope}><option value="all">All scopes</option><option value="user">User</option><option value="project" disabled={!ui.project}>This project</option></select></label>
      <label class="search"><span class="sr">Search</span><input type="search" bind:value={q} placeholder="Search {KIND[kind]}"></label>
      <button class="btn small primary" aria-expanded={showAdd} aria-controls="ex-add" onclick={() => { showAdd = !showAdd; if (showAdd) f = {...blank(), kind}; }}>Add catalog entry</button>
    </div></header>
  <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Extension views" idPrefix="ex" /></div>
  <div id="ex-panel" class="body" role="tabpanel" aria-labelledby="ex-{tab}" tabindex="-1">
  {#if err}<div class="note {missing ? 'warn' : 'bad'}" role="alert"><b>{missing ? 'This controller has no extension endpoint (HTTP 404).' : 'Extensions could not be read.'}</b> {err} Nothing is listed rather than inventing a list.</div>
  {:else if !list}<p class="hint">Loading {KIND[kind]}...</p>
  {:else if tab === 'installed'}
    {#if !installed.length}<div class="empty left"><h3>Nothing installed</h3><p>{split.installed.length ? 'No installed entry matches the search.' : `No ${KIND[kind]} are installed${scope === 'all' ? '' : ' in this scope'}. Install one from the Catalog tab.`}</p></div>
    {:else}
      <ul class="plain stack tight" aria-label="Installed {KIND[kind]}">
        {#each installed as r (r.id)}
          <li class="item-card" data-ext={r.id}>
            <div class="between"><b>{r.name}</b>{@render badges(r)}</div>
            <dl class="kv small-kv"><dt>Source</dt><dd><code class="wrap-any">{r.source}</code></dd>
              <dt>Trust decision</dt><dd>Trusted <time datetime={r.installed_at} title={clock(r.installed_at)}>{relTime(r.installed_at, ui.now)}</time>. Note: <span data-note>{r.note}</span></dd></dl>
            <details class="disclosure"><summary>Configuration (secrets redacted)</summary><div class="dbody"><pre>{JSON.stringify(redactDeep(r.config), null, 2)}</pre></div></details>
            <div class="cluster" style="margin-top:var(--s-2)">
              <button class="btn small" disabled={ui.busy} aria-label="{r.status === 'enabled' ? 'Disable' : 'Enable'} {r.name}" onclick={() => enable(r, r.status !== 'enabled')}>{r.status === 'enabled' ? 'Disable' : 'Enable'}</button>
              <button class="btn small" disabled={tests[r.id]?.loading} aria-label="Test {r.name}" onclick={() => test(r)}>Test</button>
              <ConfirmButton small label="Remove" confirmLabel="Confirm remove" disabled={ui.busy} onconfirm={() => remove(r)} />
            </div>
            {@render testbox(r)}
          </li>
        {/each}
      </ul>
    {/if}
  {:else if tab === 'catalog'}
    {#if showAdd}
      <form id="ex-add" class="form narrow item-card" aria-label="Add catalog entry" onsubmit={e => { e.preventDefault(); if (!formProblem) add(); }} style="margin-bottom:var(--s-3)">
        <h3 class="eyebrow">Add catalog entry</h3>
        <p class="hint">Adding records the entry as available. It is not installed and not trusted until you install it.</p>
        <div class="split">
          <label class="field"><span>Type</span><select bind:value={f.kind}><option value="skill">Skill</option><option value="mcp">MCP server</option></select></label>
          <label class="field"><span>Scope</span><select bind:value={f.scope}><option value="user">User</option><option value="project" disabled={!ui.project}>This project</option></select></label>
        </div>
        <label class="field"><span>Name</span><input bind:value={f.name} required autocomplete="off"></label>
        <label class="field"><span>Source (repository, package or path)</span><input bind:value={f.source} required autocomplete="off" spellcheck="false"></label>
        {#if f.kind === 'skill'}
          <label class="field"><span>Instructions (what the skill tells the agent)</span><textarea rows="5" bind:value={f.instructions}></textarea></label>
        {:else}
          <div class="field"><span id="tp-{uid}">Transport</span>
            <div class="seg" role="group" aria-labelledby="tp-{uid}"><button type="button" aria-pressed={f.transport === 'command'} onclick={() => (f.transport = 'command')}>Command</button><button type="button" aria-pressed={f.transport === 'url'} onclick={() => (f.transport = 'url')}>URL</button></div></div>
          {#if f.transport === 'command'}
            <label class="field"><span>Command (one program, no spaces)</span><input bind:value={f.command} autocomplete="off" spellcheck="false"></label>
            <label class="field"><span>Arguments (one per line, no secrets)</span><textarea rows="3" bind:value={f.args} spellcheck="false"></textarea></label>
          {:else}
            <label class="field"><span>Server URL (no user name, password or key)</span><input bind:value={f.url} type="url" autocomplete="off" spellcheck="false"></label>
          {/if}
        {/if}
        <p class="hint">Environment variables and secrets are not entered here. The controller reads them from its own host.</p>
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!formProblem}>Add to catalog</button><button type="button" class="btn" onclick={() => (showAdd = false)}>Cancel</button></div>
        {#if formProblem}<p class="hint">Not ready: {formProblem}</p>{/if}
      </form>
    {/if}
    {#if !catalog.length}<div class="empty left"><h3>Catalog is empty</h3><p>{split.catalog.length ? 'No entry matches the search.' : `No ${KIND[kind]} are waiting to be installed${scope === 'all' ? '' : ' in this scope'}. Use Add catalog entry.`}</p></div>
    {:else}
      <ul class="plain stack tight" aria-label="Catalog {KIND[kind]}">
        {#each catalog as r (r.id)}
          {@const x = trust[r.id] ?? {ok: false, note: ''}}{@const why = installProblem(x.ok, x.note)}
          <li class="item-card" data-ext={r.id}>
            <div class="between"><b>{r.name}</b>{@render badges(r)}</div>
            <dl class="kv small-kv"><dt>Source</dt><dd><code class="wrap-any">{r.source}</code></dd></dl>
            <details class="disclosure"><summary>Configuration (secrets redacted)</summary><div class="dbody"><pre>{JSON.stringify(redactDeep(r.config), null, 2)}</pre></div></details>
            <form class="form install" aria-label="Install {r.name}" onsubmit={e => { e.preventDefault(); if (!why) install(r); }}>
              <label class="check"><input type="checkbox" bind:checked={trust[r.id].ok}> I trust this source. The controller may run it for agents.</label>
              <label class="field"><span>Trust note (why this source is trusted)</span><input bind:value={trust[r.id].note} autocomplete="off"></label>
              <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!why} aria-label="Install {r.name}">Install</button>
                <button type="button" class="btn small" disabled={tests[r.id]?.loading} aria-label="Test {r.name}" onclick={() => test(r)}>Test</button>
                <ConfirmButton small label="Remove" confirmLabel="Confirm remove" disabled={ui.busy} onconfirm={() => remove(r)} /></div>
              {#if why}<p class="hint">{why}</p>{/if}
            </form>
            {@render testbox(r)}
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    <p class="hint" data-config-intro>Edit the configuration of a catalog or installed entry. <b>Saving changes the configuration only.</b> It does not install, trust, enable or disable the entry, and it does not change the trust note. The controller checks the configuration and refuses one that is not valid.</p>
    <Combo label="Entry" bind:value={cfgSel} options={configChoices} empty="There are no {KIND[kind]} in this view." placeholder="Search {KIND[kind]} by name" />
    {#if picked}
      <div class="item-card" data-config={picked.id}>
        <div class="between"><b>{picked.name}</b>{@render badges(picked)}</div>
        <dl class="kv small-kv"><dt>Source</dt><dd><code class="wrap-any">{picked.source}</code></dd><dt>Scope</dt><dd>{scopeKey(picked.scope)}</dd>
          <dt>Trust</dt><dd>{picked.trusted ? 'trusted' : 'not trusted'}{picked.note ? ` (${picked.note})` : ''}</dd></dl>
        <h4>Configuration (secrets redacted)</h4>
        <pre aria-label="Configuration of {picked.name}">{JSON.stringify(redactDeep(picked.config), null, 2)}</pre>
        <form class="form cfg-edit" aria-label="Edit configuration of {picked.name}" onsubmit={e => { e.preventDefault(); saveCfg(); }} data-config-form>
          <label class="field"><span>Configuration (JSON object)</span>
            <textarea rows="8" bind:value={cfgText} spellcheck="false" autocomplete="off" aria-invalid={cfgText && cfgHint ? 'true' : undefined} aria-describedby="cfh-{uid}" data-config-text></textarea></label>
          {#if cfgHidden}<p class="note warn" role="status" data-config-hidden>This configuration holds a value that looks like a secret, so it is not shown here and the box starts empty. Saving replaces the whole configuration with what you write. Secrets belong on the controller host, not in a catalog record.</p>{/if}
          <p class="hint" id="cfh-{uid}" data-config-hint class:bad-t={cfgText && cfgHint}>{cfgText ? (cfgHint || (cfgDirty ? 'Valid. Not saved yet.' : 'No change from the saved configuration.')) : 'Skill: {"instructions": "..."}. MCP server: {"command": "program", "args": ["..."]} or {"url": "https://..."}.'}</p>
          <p class="hint xs" data-config-keeps>Stays as it is when you save: <b>{picked.trusted ? 'trusted' : 'not trusted'}</b>, <b>{statusInfo(picked).label}</b>{picked.note ? ', and the trust note' : ''}.</p>
          <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!cfgParsed.error || !cfgDirty}>Save configuration</button><button type="button" class="btn small" disabled={!cfgText && !cfgHidden} onclick={resetCfg}>Discard changes</button>
            <button type="button" class="btn small" disabled={tests[picked.id]?.loading} onclick={() => test(picked)}>Test configuration</button></div>
          {#if cfgHint && cfgText && cfgDirty}<p class="hint xs" data-config-warn>The controller decides: {cfgHint}</p>{/if}
        </form>
        {#if cfgDone && cfgDone.before.id === picked.id}
          {@const same = cfgDone.before.trusted === cfgDone.after.trusted && cfgDone.before.status === cfgDone.after.status && cfgDone.before.note === cfgDone.after.note}
          <p class="note {same ? 'ok' : 'warn'}" role="status" data-config-saved>{same ? 'Configuration saved. Trust, the trust note and enabled state are unchanged.' : 'Configuration saved, but the controller also reports a different trust or enabled state than before. Check the badges above.'}</p>{/if}
        {#if cfgErr}<p class="note bad" role="alert" data-config-error>The configuration was not saved: {cfgErr}</p>{/if}
        {@render testbox(picked)}
      </div>
    {/if}
    <h4>How secrets are shown</h4>
    <p class="hint">A field whose name looks secret (key, token, secret, password, authorization, credential, cookie) and any value shaped like a known token is displayed as <code>[redacted]</code>. Nothing on this page accepts a secret value.</p>
  {/if}
  </div>
</section>
</div>
