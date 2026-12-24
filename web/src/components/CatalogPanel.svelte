<script>
  // The Installed tab of the Skills and MCP servers pages. One model for both:
  //  - every record starts as an UNTRUSTED PROPOSAL (added by hand or imported). Nothing is trusted or enabled automatically.
  //  - the operator reads it, approves it with a note (POST /api/extensions/:id/install), then enables or disables it.
  //  - an MCP server can then be connected (POST /api/mcp/:id/connect) and each tool classified read-only or blocked (PUT /api/mcp/:id/access).
  // The API path is /api/extensions; the interface calls these skills and MCP servers.
  import InfoNote from './InfoNote.svelte';
  import {invalidateCatalogue} from '../lib/catalogueReads.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import ConfigEditor from './ConfigEditor.svelte';
  import McpCredential from './McpCredential.svelte';
  import Markdown from './Markdown.svelte';
  import SkillSource from './SkillSource.svelte';
  import {ui, submit, need, projectRows, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  import {api, post, put, del, enc, outcomeUnknown} from '../lib/api.js';
  import {projectOptions, redactText, relTime, clock, shortId} from '../lib/format.js';
  import {looksLikeSecret} from '../lib/management.js';
  import {scopeOf, scopeText, isTrusted, statusLabel, sortRecords, filterRecords, originText, installProblem, mcpView, toolAccess, callableTools, transportText, connectOutcome, accessLabel,
    blankSkill, blankMcp, splitFrontMatter, manualProblem, manualPayload, SKILL_WHAT, SKILL_CONSENT, MCP_WHAT, mcpConsent} from '../lib/catalog.js';

  let {kind = 'skill', reloadKey = 0, onchanged} = $props();
  const mcp = $derived(kind === 'mcp');
  const adminNeed = $derived(need('POST', mcp ? '/registry/mcp/import' : '/registry/skills/import'));
  // Row actions check the same route hints as the controller (UI review AI-22). The id segment is a template match, so any id gives the same answer.
  const enableNeed = $derived(need('POST', '/extensions/id/enable')), connectNeed = $derived(need('POST', '/mcp/id/connect'));
  const accessNeed = $derived(need('PUT', '/mcp/id/access')), configNeed = $derived(need('PUT', '/extensions/id/config'));
  const noun = $derived(mcp ? 'MCP server' : 'skill'), nouns = $derived(mcp ? 'MCP servers' : 'skills');
  let list = $state(null), err = $state(''), scope = $state('all'), show = $state('all'), q = $state(''), trust = $state({}), conn = $state({}), rowErr = $state({}), showAdd = $state(false);
  let f = $state(mcp ? blankMcp() : blankSkill()), openId = $state('');
  const uid = Math.random().toString(36).slice(2, 7);
  const rows = $derived(projectRows().rows);
  const shown = $derived(sortRecords(filterRecords(list, {scope, show, q})));
  const missing = $derived(err && /\(404\)/.test(err));
  const scopeOpts = $derived([{value: 'all', label: 'All scopes'}, {value: 'user', label: 'User (every project)'}, ...rows.map(p => ({value: p.id, label: `Project ${p.name || shortId(p.id)}`, sub: shortId(p.id)}))]);
  const addScopeOpts = $derived([{value: 'user', label: 'User (every project)'}, ...rows.map(p => ({value: `project:${p.id}`, label: `Project ${p.name || shortId(p.id)}`, sub: shortId(p.id)}))]);
  const problem = $derived(manualProblem(kind, f, looksLikeSecret));
  let token = 0, reading = false;
  async function load() {
    const my = ++token;
    reading = true;
    try { const r = await api(mcp ? '/mcp' : '/skills'); if (my === token) { for (const x of r) trust[x.id] ??= {ok: false, note: ''}; list = r; err = ''; } } catch (e) { if (my === token) { err = e.message; list = null; } }
    finally { if (my === token) reading = false; }
  }
  $effect(() => { reloadKey; load(); });
  const setErr = (id, m) => { rowErr[id] = m; };
  const changed = r => { if (mcp) invalidateCatalogue(scopeOf(r).id); };
  function accept(r, saved) {
    changed(r);
    // A Refresh or Connect in flight may also have changed other rows.
    if (reading || !list || saved?.id !== r.id || (!saved.deleted && saved.kind !== kind)) return load();
    list = saved.deleted ? list.filter(x => x.id !== r.id) : list.map(x => x.id === r.id ? saved : x);
  }
  async function act(r, fn, msg) { setErr(r.id, ''); const ok = await submit(async () => { const saved = await fn(); await accept(r, saved); onchanged?.(); }, msg, r.name); if (!ok) setErr(r.id, ui.failure); return ok; }
  const install = r => act(r, async () => { const x = trust[r.id]; const saved = await post(`/extensions/${enc(r.id)}/install`, {trusted: x.ok, note: x.note.trim()}); trust[r.id] = {ok: false, note: ''}; return saved; }, `Approved ${r.name} with your note. It is not enabled yet.`);
  const enable = (r, on) => act(r, () => post(`/extensions/${enc(r.id)}/enable`, {enabled: on}), `${r.name} ${on ? 'enabled' : 'disabled'}.`);
  const remove = r => act(r, () => del(`/extensions/${enc(r.id)}`), `Removed ${r.name}.`);
  const addIt = () => submit(async () => { const r = await post('/extensions', manualPayload(kind, f)); f = mcp ? blankMcp() : blankSkill(); showAdd = false; await load(); onchanged?.(); return r; }, r => `Added ${r.name} as an untrusted proposal. It is not approved and not enabled.`, f.name.trim());
  async function connect(r) {
    setErr(r.id, ''); conn[r.id] = {loading: true};
    try { const res = connectOutcome(await post(`/mcp/${enc(r.id)}/connect`, {})); conn[r.id] = {res}; if (res.ok) { changed(r); await load(); } }
    catch (e) { conn[r.id] = {error: e.message}; }
  }
  const setAccess = (r, tool, access) => act(r, () => put(`/mcp/${enc(r.id)}/access`, {tool, access}), `${tool}: ${access === 'read_only' ? 'read-only, agents may call it' : 'blocked'}.`);
</script>

<div class="stack" data-catalog={kind}>
  <p class="hint">{mcp ? 'Tool servers: only read-only tools can be called.' : 'Instructions for a model, never run as code.'}<InfoNote topic="{mcp ? 'MCP servers' : 'skills'}" data-what>{mcp ? MCP_WHAT : SKILL_WHAT}</InfoNote></p>
  <section class="panel" aria-labelledby="cl-h-{uid}">
    <header><h2 id="cl-h-{uid}">Installed and proposed {nouns} {#if list}<span class="count" data-count>{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={load}>Refresh</button><button class="btn small primary" disabled={!!adminNeed} aria-expanded={showAdd} aria-controls="add-{uid}" onclick={() => { showAdd = !showAdd; if (showAdd) f = mcp ? blankMcp() : blankSkill(); }}>{showAdd ? 'Close form' : `Add a ${noun} by hand`}</button><RoleNeed need={adminNeed} what="Add by hand" /></div></header>
    <div class="body">
      <div class="catalog-filters">
        <Combo label="Scope" bind:value={scope} options={scopeOpts} empty="No scope." placeholder="All scopes" />
        <div class="field"><span id="sh-{uid}">Show</span><div class="seg scroll" role="group" aria-labelledby="sh-{uid}">{#each [['all', 'All'], ['trusted', 'Approved'], ['proposals', 'Proposals']] as [id, l] (id)}<button type="button" aria-pressed={show === id} onclick={() => (show = id)}>{l}</button>{/each}</div></div>
        <label class="field search-f"><span>Search</span><input type="search" bind:value={q} placeholder="Search {nouns}" autocomplete="off"></label>
      </div>

      {#if showAdd}
        <form id="add-{uid}" class="form item-card" aria-label="Add a {noun} by hand" onsubmit={e => { e.preventDefault(); if (!problem) addIt(); }}>
          <p class="hint">This records the {noun} as an <b>untrusted proposal</b>. It is not approved and not enabled until you do that yourself.</p>
          <Combo label="Scope of the new {noun}" bind:value={f.scope} options={addScopeOpts} empty="No scope." placeholder="User" />
          <label class="field"><span>Name</span><input bind:value={f.name} required autocomplete="off"></label>
          <label class="field"><span>Source (repository, package or path)</span><input bind:value={f.source} required autocomplete="off" spellcheck="false"></label>
          {#if !mcp}
            <label class="field"><span>Instructions (the SKILL.md text)</span><textarea rows="6" bind:value={f.instructions}></textarea></label>
          {:else}
            <div class="field"><span id="tp-{uid}">Transport</span><div class="seg" role="group" aria-labelledby="tp-{uid}"><button type="button" aria-pressed={f.transport === 'command'} onclick={() => (f.transport = 'command')}>Process (stdio)</button><button type="button" aria-pressed={f.transport === 'url'} onclick={() => (f.transport = 'url')}>Network (url)</button></div></div>
            {#if f.transport === 'command'}
              <label class="field"><span>Command (one program, no spaces)</span><input bind:value={f.command} autocomplete="off" spellcheck="false"></label>
              <label class="field"><span>Arguments (one per line, no secrets)</span><textarea rows="3" bind:value={f.args} spellcheck="false"></textarea></label>
            {:else}
              <label class="field"><span>Server URL (no user name, password or key)</span><input bind:value={f.url} type="url" autocomplete="off" spellcheck="false"></label>
            {/if}
            <p class="hint xs">Environment variable values are never entered here. A server that needs one reads it from the controller's own environment.</p>
          {/if}
          <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!adminNeed}>Add as a proposal</button><button type="button" class="btn" onclick={() => (showAdd = false)}>Cancel</button></div>
          {#if problem}<p class="hint" data-problem>Not ready: {problem}</p>{/if}
        </form>
      {/if}

      {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-list-error>{missing ? `This controller has no ${nouns} endpoint (HTTP 404). ` : `The ${nouns} could not be read. `}{err}</p>
      {:else if !list}<p class="hint">Loading {nouns}...</p>
      {:else if !shown.length}
        <div class="empty left" data-empty><h3>{list.length ? `No ${noun} matches` : `No ${nouns} yet`}</h3><p>{list.length ? 'Change the scope, the filter or the search.' : mcp ? 'Browse the registries to find a server and import it as a proposal, or add one by hand.' : 'Browse skills.sh to find a skill and import it as a proposal, or add one by hand.'}</p></div>
      {:else}
        <ul class="plain stack tight" aria-label="{nouns}">
          {#each shown as r (r.id)}
            {@const st = statusLabel(r)}{@const o = originText(r)}{@const mv = mcp ? mcpView(r) : null}{@const cn = conn[r.id]}{@const x = trust[r.id] ?? {ok: false, note: ''}}{@const why = installProblem(x.ok, x.note)}
            <li class="item-card" data-rec={r.id} data-name={r.name} data-trusted={String(isTrusted(r))} data-status={r.status}>
              <div class="between"><b>{r.name}</b>
                <span class="badges"><span class="badge plain" data-scope>{scopeText(r, projectLabel, shortId)}</span>
                  <span class="badge" data-tone={st.tone} data-state><span class="shape" aria-hidden="true"></span>{st.label}</span>
                  <span class="badge" data-tone={isTrusted(r) ? 'ok' : 'unknown'} data-trust><span class="shape" aria-hidden="true"></span>{isTrusted(r) ? 'trusted' : 'not trusted'}</span></span></div>
              <dl class="kv small-kv">
                <dt>Origin</dt><dd data-origin={o.kind}>{o.text}</dd>
                {#if mcp}
                  <dt>Transport</dt><dd data-transport><code class="wrap-any">{transportText(mv.transport)}</code></dd>
                  <dt>Environment variables</dt><dd data-env>{#if mv.envNames.length}{#each mv.envNames as n (n)}<code class="env-name">{n}</code> {/each}<span class="faint xs block">Names only. Values are read from the controller's environment, never shown or stored here.</span>{:else}<span class="muted">none declared</span>{/if}</dd>
                {/if}
                {#if isTrusted(r)}<dt>Approved</dt><dd>{#if r.installed_at}<time datetime={r.installed_at} title={clock(r.installed_at)}>{relTime(r.installed_at, ui.now)}</time>{/if}. Note: <span data-note>{r.note}</span></dd>{/if}
              </dl>

              {#if !mcp}
                <!-- A proposal is open and shows its exact source: the person who approves it must see all that a model would get. -->
                <details class="disclosure" open={!isTrusted(r)}><summary>View instructions</summary><div class="dbody" data-instructions>{#if !isTrusted(r)}{#if r.config?.instructions}<SkillSource text={r.config.instructions} name={r.name} />{/if}{:else}{#if splitFrontMatter(r.config?.instructions).front}<pre class="front" aria-label="Front matter of {r.name}" data-front>{redactText(splitFrontMatter(r.config?.instructions).front)}</pre>{/if}<Markdown text={splitFrontMatter(r.config?.instructions).body} label="Instructions of {r.name}" />{/if}
                  {#if !r.config?.instructions}<p class="hint">This record has no instructions text.</p>{/if}</div></details>
              {/if}

              {#if !isTrusted(r)}
                <form class="form install" aria-label="Approve {r.name}" onsubmit={e => { e.preventDefault(); if (!why) install(r); }} data-consent-form>
                  <p class="hint" data-consent-what>{mcp ? MCP_WHAT : SKILL_WHAT}</p>
                  <label class="check consent"><input type="checkbox" bind:checked={trust[r.id].ok}> <span data-consent-text>{mcp ? mcpConsent(mv.transport) : SKILL_CONSENT}</span></label>
                  <label class="field"><span>Note (why you trust this source)</span><input bind:value={trust[r.id].note} autocomplete="off"></label>
                  <div class="cluster"><button class="btn primary small" disabled={ui.busy || !!why || !!adminNeed}>Approve {noun}</button><RoleNeed need={adminNeed} what="Approve" />
                    <ConfirmButton small label="Remove" confirmLabel="Confirm remove" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(r)} /></div>
                  {#if why}<p class="hint xs">{why}</p>{/if}
                </form>
              {:else}
                <div class="cluster row-acts">
                  <button class="btn small" disabled={ui.busy || !!enableNeed} onclick={() => enable(r, r.status !== 'enabled')} aria-label="{r.status === 'enabled' ? 'Disable' : 'Enable'} {r.name}">{r.status === 'enabled' ? 'Disable' : 'Enable'}</button><RoleNeed need={enableNeed} what={r.status === 'enabled' ? 'Disable' : 'Enable'} />
                  {#if mcp}<button class="btn small" disabled={ui.busy || cn?.loading || !!connectNeed} onclick={() => connect(r)} aria-label="Connect and test {r.name}" data-connect>{cn?.loading ? 'Connecting...' : 'Connect and test'}</button><RoleNeed need={connectNeed} what="Connect and test" />{/if}
                  <button class="btn small" aria-expanded={openId === r.id} disabled={!!configNeed && openId !== r.id} onclick={() => (openId = openId === r.id ? '' : r.id)}>{openId === r.id ? 'Close configuration' : 'Edit configuration'}</button><RoleNeed need={configNeed} what="Edit configuration" />
                  <ConfirmButton small label="Remove" confirmLabel="Confirm remove" disabled={ui.busy || !!adminNeed} onconfirm={() => remove(r)} />
                </div>
                {#if !mcp && r.status === 'enabled'}<p class="hint xs">Enabled: chat loads this skill's text when a message names <code>${r.name}</code>, and agents can read it with <code>skill_view</code>.</p>{/if}
                {#if mcp && r.status === 'enabled'}<p class="hint xs">Enabled does not make a tool callable. Only tools you mark read-only below can be called by agents.</p>{/if}
              {/if}

              {#if mcp && isTrusted(r)}
                {#if cn?.error}{@const unknown = outcomeUnknown(cn.error)}<p class="note {unknown ? 'warn' : 'bad'}" role="alert" data-connect-error>{#if unknown}<b>Result not known.</b>{:else}Connect failed:{/if} {cn.error}</p>
                {:else if cn?.res && !cn.res.known}<p class="note warn" role="status" data-connect-unknown>The controller answered, but not with a handshake result, so nothing is claimed about this server.</p>
                {:else if cn?.res}
                  <div class="note {cn.res.ok ? 'ok' : 'bad'}" role="status" data-connect-result data-connect-ok={String(cn.res.ok)}>
                    {#if cn.res.ok}<p><b>Handshake worked.</b> Protocol <code data-protocol>{cn.res.protocol || 'not reported'}</code>, server <b data-server>{cn.res.server || 'not reported'}</b>, <span data-tool-count>{cn.res.tools.length} {cn.res.tools.length === 1 ? 'tool' : 'tools'}</span> found.</p>
                    {:else}<p><b>Handshake failed.</b> <span data-connect-reason>{redactText(cn.res.error || 'The controller gave no reason.')}</span></p>{/if}
                  </div>
                {/if}
                {#if mv.tools.length}
                  <div data-tools>
                    <h4>Tools {mv.serverName ? `of ${mv.serverName}` : ''} <span class="count">{mv.tools.length}</span> <span class="faint xs">{callableTools(mv).length} callable by agents</span></h4>
                    <p class="hint xs">Every tool starts <b>blocked</b>. Mark a tool read-only only when it cannot change anything. The controller cannot tell: you decide. Only read-only tools are callable, through the <code>mcp</code> tool.<RoleNeed need={accessNeed} what="changing tool access" /></p>
                    <ul class="plain stack tight" aria-label="Tools of {r.name}">
                      {#each mv.tools as t (t.name)}
                        {@const a = toolAccess(mv, t.name)}
                        <li class="tool-row" data-tool={t.name} data-access={a}>
                          <span class="grow"><code>{t.name}</code>{#if t.description}<span class="faint xs block">{redactText(t.description).slice(0, 240)}</span>{/if}</span>
                          <div class="seg" role="group" aria-label="Access of {t.name}"><button type="button" aria-pressed={a === 'blocked'} disabled={ui.busy || !!accessNeed} onclick={() => a !== 'blocked' && setAccess(r, t.name, 'blocked')}>Blocked</button><button type="button" aria-pressed={a === 'read_only'} disabled={ui.busy || !!accessNeed} onclick={() => a !== 'read_only' && setAccess(r, t.name, 'read_only')}>Read-only</button></div>
                          <span class="sr">{accessLabel(a)}</span>
                        </li>
                      {/each}
                    </ul>
                  </div>
                {:else if !cn?.res?.ok}<p class="hint xs" data-no-tools>No tools are known yet. Press Connect and test to ask the server for its tools.</p>{/if}
                <McpCredential rec={r} />
              {/if}

               {#if openId === r.id && isTrusted(r)}<ConfigEditor rec={r} onsaved={saved => accept(r, saved)} />{/if}
              {#if rowErr[r.id]}<p class="note bad" role="alert" data-row-error>{rowErr[r.id]}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>
</div>
