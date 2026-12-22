<script>
  import {registerDraft} from '../lib/unsaved.js';
  import PanelSkeleton from './PanelSkeleton.svelte';
  // Plugins: sandboxed Lua hook code with capability grants (GET/POST /api/plugins, POST /:id/enable and /disable, PUT /:id/config, DELETE /:id, GET receipts, POST /api/plugins/emit).
  // An installed plugin is only a PROPOSAL: not trusted, not running, no SDK access. The operator grants capabilities one by one in a dialog that explains each. This page never
  // runs plugin code; the controller does. The SDK is documented in docs/plugin-api.md.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import PluginFrame from './PluginFrame.svelte';
  import PluginSettingsForm from './PluginSettingsForm.svelte';
  import {pluginTrust} from '../lib/plugin-panels.js';
  import {invalidateCatalogue} from '../lib/catalogueReads.js';
  import {ui, submit, isBusy, need, projectRows, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/plugins'));
  import {api, post, del, enc} from '../lib/api.js';
  import {projectOptions, redactText, relTime, clock, shortId} from '../lib/format.js';
  import {PLUGIN_WHAT, CAPABILITIES, capLabel, blankPlugin, pluginProblem, pluginPayload, slug, pluginScope, pluginStatus, grantedCaps, requestedCaps, grantProblem, receiptTone, receiptSummary, eventOptions, emitOutcome, emitRisk, configParse} from '../lib/catalog.js';

  // packageFirst is kept for callers; the install form always starts on Local package (UI review AI-20).
  let {packageFirst = false} = $props();
  let list = $state(null), err = $state(''), showForm = $state(false), f = $state(blankPlugin()), grant = $state(null), rowErr = $state({}), receipts = $state({}), openRc = $state(''), allRc = $state(null), allRcErr = $state('');
  let ev = $state('session_start'), evData = $state('{}'), evRes = $state(null), evErr = $state('');
  let installKind = $state('path'), location = $state(''), openPanels = $state({});
  const uid = Math.random().toString(36).slice(2, 7);
  const rows = $derived(projectRows().rows);
  const handle = $derived(slug(f.name));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('plugins', () => ({plugins: list?.length, receiptsFor: openRc}));
  const replaces = $derived(!!handle && (list ?? []).some(p => p.manifest.id === handle));
  const problem = $derived(pluginProblem(f));
  const missing = $derived(err && /\(404\)/.test(err));
  const evParsed = $derived(configParse(evData));
  const risky = $derived(emitRisk(list));
  let token = 0;
  async function load() { const my = ++token; try { const r = await api('/plugins'); if (my === token) { list = r; err = ''; } } catch (e) { if (my === token) { err = e.message; list = null; } } }
  async function loadAll() { try { allRc = await api('/plugins/receipts?limit=20'); allRcErr = ''; } catch (e) { allRcErr = e.message; } }
  async function loadRc(id) { receipts[id] = {loading: true}; try { receipts[id] = {list: await api(`/plugins/${enc(id)}/receipts?limit=30`)}; } catch (e) { receipts[id] = {error: e.message}; } }
  onMount(() => { load(); loadAll(); });
  onMount(() => registerDraft({scope: 'view', label: 'plugin install form', dirty: () => showForm && (!!location.trim() || JSON.stringify(f) !== JSON.stringify(blankPlugin())), discard: () => { showForm = false; location = ''; f = blankPlugin(); }}));
  const setErr = (id, m) => { rowErr[id] = m; };
  // Only enabled, trusted packages with the tools grant can contribute dispatch names.
  function registrationChanged(p) {
    if (p?.revision && p.enabled && grantedCaps(p).includes('tools')) invalidateCatalogue(pluginScope(p).id);
  }
  // 1.06: scoped keys. Each plugin holds its own key, an install holds the install key and an emit holds the emit key. A package
  // build that runs for minutes does not block the rest of the app or another plugin; a second press on the same target starts nothing.
  const pluginKey = id => `plugin:${id}`, INSTALL = 'plugins:install', EMIT = 'plugins:emit';
  const BUSY_TEXT = 'This action is already in progress. Wait for it to finish.';
  const installing = $derived(isBusy(INSTALL)), emitting = $derived(isBusy(EMIT));
  // Run fn under key; the error shown is this action's own, never another action's shared failure.
  async function scoped(key, label, target, fn, msg, onfail) {
    if (isBusy(key)) return false;
    let failure = BUSY_TEXT;
    const ok = await submit(async () => { failure = ''; try { return await fn(); } catch (e) { failure = e.message; throw e; } }, msg, target, {key, label});
    if (!ok) onfail?.(failure);
    return ok;
  }
  async function act(p, fn, msg, label) {
    const id = p.manifest.id;
    if (isBusy(pluginKey(id))) return false;
    setErr(id, '');
    return scoped(pluginKey(id), label, p.manifest.name, async () => { const saved = await fn(); registrationChanged(p); registrationChanged(saved); await load(); if (openRc === id) await loadRc(id); await loadAll(); }, msg, m => setErr(id, m));
  }
  let installErr = $state('');
  const install = () => { installErr = ''; const name = f.name.trim(); return scoped(INSTALL, `Installing plugin ${name}`, name, async () => { const r = await post('/plugins', pluginPayload(f)); showForm = false; f = blankPlugin(); await load(); return r; }, r => `Installed ${r.manifest.name} as a proposal. It is not trusted and not running.`, m => { installErr = m; }); };
  const installPackage = () => {
    installErr = ''; const source = location.trim();
    return scoped(INSTALL, `Installing plugin from ${installKind === 'git_url' ? 'Git' : 'a local package'}`, source, async () => {
      const r = await post('/plugins/install', {[installKind]: source}, 600000);
      registrationChanged(list?.find(p => p.manifest.id === r.manifest.id));
      showForm = false; location = ''; await load(); return r;
    }, r => `Installed ${r.manifest.name} as a proposal. Review its grants to enable it.`, m => { installErr = m; });
  };
  const disable = p => act(p, () => post(`/plugins/${enc(p.manifest.id)}/disable`, {}), `${p.manifest.name} disabled.`, `Disabling ${p.manifest.name}`);
  const remove = p => act(p, () => del(`/plugins/${enc(p.manifest.id)}`), `Removed ${p.manifest.name} with its storage and receipts.`, `Removing ${p.manifest.name}`);
  function openGrant(p) { grant = {p, caps: [], trusted: false, process: false, err: ''}; }
  function grantError(g) {
    if (g.p.revision) {
      if (!g.trusted) return 'Confirm trust for this revision.';
      if (pluginTrust(g.p).process && !g.process) return 'Approve the higher trust level separately.';
      return '';
    }
    return grantProblem(g.caps, g.trusted);
  }
  async function doGrant() {
    const g = grant; if (!g || grantError(g) || isBusy(pluginKey(g.p.manifest.id))) return; g.err = '';
    let failure = '';
    const ok = await act(g.p, async () => {
      const request = {trusted: true, capabilities: g.caps};
      if (g.p.revision) Object.assign(request, {revision: g.p.revision, allow_process: g.process});
      const r = await post(`/plugins/${enc(g.p.manifest.id)}/enable`, request, g.p.revision ? 300000 : undefined);
      if (!r?.enabled) throw new Error('The controller kept this plugin as a proposal: it was not enabled.');
      return r;
    }, `${g.p.manifest.name} enabled with ${g.caps.length} ${g.caps.length === 1 ? 'capability' : 'capabilities'}.`, `Enabling ${g.p.manifest.name}`);
    failure = rowErr[g.p.manifest.id] ?? '';
    if (grant !== g) return;
    if (ok) grant = null; else grant.err = failure;
  }
  const toggleCap = id => { grant.caps = grant.caps.includes(id) ? grant.caps.filter(x => x !== id) : [...grant.caps, id]; };
  const toggleReq = id => { f.caps = f.caps.includes(id) ? f.caps.filter(x => x !== id) : [...f.caps, id]; };
  function toggleRc(p) { const id = p.manifest.id; if (openRc === id) { openRc = ''; return; } openRc = id; loadRc(id); }
  async function emit() {
    if (evParsed.error || isBusy(EMIT)) return; evErr = ''; evRes = null;
    const event = ev;
    await scoped(EMIT, `Emitting event ${event}`, event, async () => { const r = emitOutcome(await post('/plugins/emit', {event, data: evParsed.value})); evRes = r; await loadAll(); return r; },
      r => (r.known ? `Event ${event} emitted: ${r.handled} handled.` : 'The controller answered with nothing readable.'), m => { evErr = m; });
  }
</script>

<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Plugins</h2><InfoNote topic="plugins" data-view-note>Manage plugin packages and their grants.</InfoNote></div>
  <p class="hint">Install a package, then review its capabilities before you enable it.<InfoNote topic="what a plugin is" data-what>{PLUGIN_WHAT} See <code>docs/plugin-api.md</code> for the SDK and events. Plugins are not skills and not MCP servers.</InfoNote></p>
  <p class="note warn slim" role="status">Plugin HTTP calls are not metered. Spending limits do not include their cost.</p>

  <section class="panel" aria-labelledby="pl-h">
    <header><h2 id="pl-h">Plugins {#if list}<span class="count" data-count>{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={() => { load(); loadAll(); }}>Refresh</button><button class="btn small primary" disabled={!!adminNeed} aria-expanded={showForm} aria-controls="pf-{uid}" onclick={() => { showForm = !showForm; if (showForm) { f = blankPlugin(); installKind = 'path'; } }}>{showForm ? 'Close form' : 'Install a plugin'}</button><RoleNeed need={adminNeed} what="Install a plugin" /></div></header>
    <div class="body">
      {#if showForm}
        <section class="install-form" id="pf-{uid}" aria-labelledby="pf-h-{uid}">
          <h3 id="pf-h-{uid}">Install a plugin</h3>
          <div>
            <label class="field narrow"><span>Install source</span><select bind:value={installKind}>
              <option value="path">Local package</option><option value="git_url">Git repository</option><option value="lua">Inline Lua</option>
            </select></label>
          </div>
          {#if installKind !== 'lua'}
            <form class="form narrow" aria-label="Install a plugin" onsubmit={e => { e.preventDefault(); if (location.trim() && !adminNeed) installPackage(); }}>
              <p class="hint">The directory must contain <code>manifest.json</code>. A build can take several minutes. The plugin stays disabled until you approve its grants.</p>
              <label class="field"><span>{installKind === 'path' ? 'Package path on the controller' : 'Git URL'}</span><input bind:value={location} required autocomplete="off" spellcheck="false"></label>
              <div class="cluster"><button class="btn primary" disabled={installing || !!adminNeed || !location.trim()}>{installing ? 'Installing...' : 'Install as a proposal'}</button><button type="button" class="btn" onclick={() => (showForm = false)}>Cancel</button></div>
            </form>
          {:else}
          <form class="form narrow" aria-label="Install a plugin" onsubmit={e => { e.preventDefault(); if (!problem) install(); }}>
            <p class="hint">Installing stores the plugin as a <b>proposal</b>: not trusted, not running, no SDK access. You grant capabilities afterwards.</p>
            <label class="field"><span>Name</span><input bind:value={f.name} required autocomplete="off"></label>
            <p class="hint xs" data-handle>{handle ? `Stored as ${handle}.` : 'The stored name is made from the name.'}{replaces ? ' A plugin with this name exists: installing replaces its source and configuration.' : ''}</p>
            <div class="split"><label class="field"><span>Version</span><input bind:value={f.version} required autocomplete="off"></label>
              <div class="field"><span id="ps-{uid}">Applies in</span><div class="seg" role="group" aria-labelledby="ps-{uid}"><button type="button" aria-pressed={f.scope === 'global'} onclick={() => (f.scope = 'global')}>Every project</button><button type="button" aria-pressed={f.scope === 'project'} onclick={() => (f.scope = 'project')}>One project</button></div></div></div>
            {#if f.scope === 'project'}<Combo label="Project for the plugin" bind:value={f.project} options={projectOptions(rows)} empty="The controller has no projects." placeholder="Search projects" />{/if}
            <label class="field"><span>Description (optional)</span><input bind:value={f.description} autocomplete="off"></label>
            <fieldset class="field"><legend>Capabilities it will ask for (you still decide at enable time)</legend>
              <div class="stack tight">{#each CAPABILITIES.filter(c => c.id !== 'ui:panels') as c (c.id)}<label class="check"><input type="checkbox" checked={f.caps.includes(c.id)} onchange={() => toggleReq(c.id)}> {c.label} <code class="faint xs">{c.id}</code></label>{/each}</div></fieldset>
            <label class="field"><span>Lua source (a global function setup(entropy))</span><textarea rows="10" bind:value={f.source} spellcheck="false" data-plugin-source></textarea></label>
            <label class="field"><span>Configuration (JSON object)</span><textarea rows="3" bind:value={f.config} spellcheck="false"></textarea></label>
            <div class="cluster"><button class="btn primary" disabled={installing || !!problem || !!adminNeed}>{installing ? 'Installing...' : 'Install as a proposal'}</button><button type="button" class="btn" onclick={() => (showForm = false)}>Cancel</button></div>
            {#if problem}<p class="hint" data-problem>Not ready: {problem}</p>{/if}
          </form>
          {/if}
          {#if installErr}<p class="note bad" role="alert" data-install-error>{installErr}</p>{/if}
        </section>
      {/if}
      {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-list-error>{missing ? 'This controller has no plugin endpoint (HTTP 404). ' : 'Plugins could not be read. '}{err}</p>
      {:else if !list}<PanelSkeleton label="Loading plugins..." />
      {:else if !list.length}<div class="empty left" data-empty><h3>No plugins</h3><p>Install one to react to agent events. A new plugin is only a proposal until you grant it capabilities.</p></div>
      {:else}
        <ul class="plain divided-list" aria-label="Plugins">
          {#each list as p (p.manifest.id)}
            {@const id = p.manifest.id}{@const st = pluginStatus(p)}{@const sc = pluginScope(p)}{@const granted = grantedCaps(p)}{@const rc = receipts[id]}
            <li class="item-card" data-plugin={id} data-status={p.status}>
              <div class="between"><b>{p.manifest.name} <span class="faint xs">v{p.manifest.version}</span></b>
                <span class="badges"><span class="badge plain" data-scope>{sc.type === 'project' ? `project ${projectLabel(sc.id) || shortId(sc.id)}` : 'global'}</span>
                  <span class="badge" data-tone={st.tone} data-state><span class="shape" aria-hidden="true"></span>{st.label}</span></span></div>
              {#if p.manifest.description}<p>{p.manifest.description}</p>{/if}
              <dl class="kv small-kv">
                <dt>Handle</dt><dd><code>{id}</code> <span class="faint xs">its storage namespace</span></dd>
                <dt>Runtime</dt><dd>{p.runtime ?? 'lua'} · {pluginTrust(p).label}</dd>
                <dt>Granted</dt><dd data-granted>{#if granted.length}{#each granted as c (c)}<span class="badge plain" data-cap={c}>{capLabel(c)}</span> {/each}{:else}<span class="muted">nothing: it has no SDK access</span>{/if}</dd>
                {#if (!granted.length || p.revision) && requestedCaps(p).length}<dt>Asked for</dt><dd data-requested>{#each requestedCaps(p) as c (c)}<span class="badge plain">{capLabel(c)}</span> {/each}<span class="faint xs">only a request until you grant it</span></dd>{/if}
                {#if p.error}<dt>Error</dt><dd class="bad-t" data-plugin-error>{redactText(p.error)}</dd>{/if}
                <dt>Installed</dt><dd><time datetime={p.installed_at} title={clock(p.installed_at)}>{relTime(p.installed_at, ui.now)}</time></dd>
              </dl>
              <div class="cluster row-acts">
                {#if p.enabled && p.trusted}<button class="btn small" disabled={isBusy(pluginKey(p.manifest.id)) || !!adminNeed} onclick={() => disable(p)} aria-label="Disable {p.manifest.name}">Disable</button>
                {:else}<button class="btn small primary" disabled={isBusy(pluginKey(p.manifest.id)) || !!adminNeed} onclick={() => openGrant(p)} aria-label="Review and enable {p.manifest.name}" data-enable>Review and enable</button>{/if}
                <button class="btn small" aria-expanded={openRc === id} onclick={() => toggleRc(p)}>{openRc === id ? 'Hide receipts' : 'Receipts'}</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={isBusy(pluginKey(p.manifest.id)) || !!adminNeed} onconfirm={() => remove(p)} />
              </div>
              {#if !p.revision}<details class="disclosure"><summary>Lua source</summary><div class="dbody"><pre aria-label="Source of {p.manifest.name}" data-source>{redactText(p.source)}</pre><p class="hint xs">Shown as text. This page never runs it.</p></div></details>{/if}
              {#if p.panels?.length}
                <h4>UI extensions</h4>
                <ul class="plain stack tight">
                  {#each p.panels as panel (panel.id)}
                    {@const key = `${p.revision}:${panel.id}`}
                    <li data-plugin-panel={panel.id}><div class="cluster"><span>{panel.title} · {panel.kind}</span>
                      {#if p.enabled && granted.includes('ui:panels') && panel.html}
                        <button class="btn small" disabled={!!adminNeed} aria-expanded={!!openPanels[key]} onclick={() => (openPanels[key] = !openPanels[key])}>{openPanels[key] ? 'Close panel' : 'Open panel'}</button>
                      {:else}<span class="hint xs">Unavailable until UI panels are granted.</span>{/if}
                    </div>
                    {#if openPanels[key] && p.enabled && granted.includes('ui:panels') && panel.html && !adminNeed}
                      {#key key}<PluginFrame plugin={p} {panel} grants={granted} />{/key}
                    {/if}</li>
                  {/each}
                </ul>
              {/if}
              <details class="disclosure"><summary>Configuration{#if p.manifest.settings?.length} <span class="faint xs">{p.manifest.settings.length} {p.manifest.settings.length === 1 ? 'setting' : 'settings'}</span>{/if}</summary><div class="dbody">
                <PluginSettingsForm plugin={p} {adminNeed} onsaved={load} /></div></details>
              {#if openRc === id}
                <div data-receipts={id}>
                  <h4>Receipts <span class="faint xs">kept by the controller</span></h4>
                  {#if rc?.loading}<p class="hint">Loading receipts...</p>{:else if rc?.error}<p class="note bad" role="alert" data-rc-error>Receipts could not be read: {rc.error}</p>
                  {:else if !rc?.list?.length}<p class="hint" data-no-receipts>No receipts yet. A plugin leaves one each time it runs for an event.</p>
                  {:else}<p class="faint xs">{receiptSummary(rc.list).ok} ok, {receiptSummary(rc.list).failed} failed, newest first.</p>
                    <ul class="plain stack tight" aria-label="Receipts of {p.manifest.name}">{#each rc.list as r (r.id)}<li class="xs rc-row" data-receipt={r.ok ? 'ok' : 'failed'}><span class="badge" data-tone={receiptTone(r)}><span class="shape" aria-hidden="true"></span>{r.ok ? 'ok' : 'failed'}</span> <code>{r.event}</code> <time datetime={r.at} title={clock(r.at)}>{relTime(r.at, ui.now)}</time> <span class="block">{redactText(r.detail)}</span></li>{/each}</ul>{/if}
                </div>
              {/if}
              {#if rowErr[id]}<p class="note bad" role="alert" data-row-error>{rowErr[id]}</p>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="em-h">
    <header><h2 id="em-h">Emit a test event</h2></header>
    <div class="body">
      <p class="hint">Sends one event to every <b>enabled</b> plugin, as the controller would. Their handlers really run, so a plugin with control capability can answer with a block. Use it to see whether a plugin reacts. Disabled and proposed plugins do not run.</p>
      <Combo label="Event" bind:value={ev} options={eventOptions()} empty="No events." placeholder="Search events" />
      <label class="field"><span>Event data (JSON object, optional)</span><textarea rows="3" bind:value={evData} spellcheck="false" data-emit-data></textarea></label>
      {#if evParsed.error}<p class="hint bad-t">{evParsed.error}</p>{/if}
      {#if risky.length}<p class="note warn" role="note" data-emit-risk>These enabled plugins can block actions or send data to a public address, and their handlers run: {#each risky as r, i (r.id)}<b>{r.name}</b> <span class="faint xs">({r.caps.map(capLabel).join(', ')})</span>{i < risky.length - 1 ? ', ' : '.'}{/each}</p>{/if}
      <div>{#if risky.length}<ConfirmButton label="Emit event" confirmLabel="Confirm: run {risky.length} risky {risky.length === 1 ? 'plugin' : 'plugins'}" danger={false} disabled={emitting || !!evParsed.error || !ev || !!adminNeed} onconfirm={emit} />{:else}<button class="btn primary" disabled={emitting || !!evParsed.error || !ev || !!adminNeed} onclick={emit}>Emit event</button>{/if}<RoleNeed need={adminNeed} what="Emit event" /></div>
      {#if evErr}<p class="note bad" role="alert" data-emit-error>{evErr}</p>{/if}
      {#if evRes?.known}
        <div class="note {evRes.blocked || evRes.errors.length ? 'warn' : 'ok'}" role="status" data-emit-result>
          <p><b>{evRes.handled} {evRes.handled === 1 ? 'handler' : 'handlers'} ran.</b></p>
          {#if evRes.blocked}<p data-emit-blocked><b>Blocked:</b> {redactText(evRes.blocked)}</p>{/if}
          {#if evRes.errors.length}<ul class="plain" data-emit-errors>{#each evRes.errors as e (e)}<li class="bad-t xs">{redactText(e)}</li>{/each}</ul>{/if}
          {#if evRes.logs.length}<ul class="plain" data-emit-logs>{#each evRes.logs as l (l)}<li class="xs"><code>{redactText(l)}</code></li>{/each}</ul>{/if}
          {#if !evRes.handled}<p class="hint xs">No enabled plugin handles this event.</p>{/if}
        </div>
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="ar-h">
    <header><h2 id="ar-h">Recent plugin receipts</h2><button class="btn small" onclick={loadAll}>Refresh</button></header>
    <div class="body">
      <p class="hint">One receipt per plugin run.<InfoNote topic="plugin receipts">Durable receipts kept by the controller, one per plugin run. They are not the same as the action log of this browser tab, and not the delivery status of a message.</InfoNote></p>
      {#if allRcErr}<p class="note bad" role="alert" data-all-rc-error>Receipts could not be read: {allRcErr}</p>
      {:else if !allRc}<p class="hint">Loading...</p>{:else if !allRc.length}<p class="hint" data-no-all-receipts>No plugin has run yet.</p>
      {:else}<ul class="plain stack tight" aria-label="Recent plugin receipts">{#each allRc as r (r.id)}<li class="xs rc-row" data-all-receipt={r.ok ? 'ok' : 'failed'}><span class="badge" data-tone={receiptTone(r)}><span class="shape" aria-hidden="true"></span>{r.ok ? 'ok' : 'failed'}</span> <code>{r.plugin_id}</code> <code>{r.event}</code> <time datetime={r.at} title={clock(r.at)}>{relTime(r.at, ui.now)}</time> <span class="block">{redactText(r.detail)}</span></li>{/each}</ul>{/if}
    </div>
  </section>
</div>

{#if grant}
  {@const gp = grantError(grant)}
  {@const trust = pluginTrust(grant.p)}
  <Dialog title="Enable {grant.p.manifest.name}" onclose={() => (grant = null)} label="Cancel enabling this plugin">
    <p class="note {trust.process ? 'warn' : 'info'}">{trust.label}.{#if trust.process} The controller starts native code inside bwrap. Enable it only when you trust the package and its dependencies.{/if}</p>
    <p class="hint" data-grant-intro>Grant this plugin only what it needs. Each capability is separate and off until you tick it. {requestedCaps(grant.p).length ? 'The plugin asked for the ones marked requested.' : 'The plugin asked for nothing, so it can do very little.'}</p>
    <ul class="plain stack tight" aria-label="Capabilities">
      {#each CAPABILITIES.filter(c => grant.p.revision ? requestedCaps(grant.p).includes(c.id) : c.id !== 'ui:panels') as c (c.id)}
        <li class="item-card cap" data-cap-row={c.id}>
          <label class="check"><input type="checkbox" checked={grant.caps.includes(c.id)} onchange={() => toggleCap(c.id)} data-autofocus={c.id === CAPABILITIES[0].id ? '' : undefined}> <b>{c.label}</b> <code class="faint xs">{c.id}</code>{#if requestedCaps(grant.p).includes(c.id)}<span class="badge plain">requested</span>{/if}</label>
          <p class="xs" data-cap-plain>{c.plain}</p><p class="faint xs">Risk: {c.risk}.</p>
        </li>
      {/each}
    </ul>
    {#if trust.process}<label class="check consent"><input type="checkbox" bind:checked={grant.process}> <span>I approve the higher-trust separate process.</span></label>{/if}
    <label class="check consent"><input type="checkbox" bind:checked={grant.trusted}> <span>{grant.p.revision ? 'I have reviewed this plugin and trust it with the selected capabilities.' : 'I have read the source of this plugin and trust it with the selected capabilities.'}</span></label>
    {#if gp}<p class="hint xs" data-grant-problem>{gp}</p>{/if}
    {#if grant.err}<p class="note bad" role="alert" data-grant-error>{grant.err}</p>{/if}
    {#snippet foot()}<button class="btn primary" disabled={isBusy(pluginKey(grant.p.manifest.id)) || !!gp} onclick={doGrant} data-grant-confirm>Enable with {grant.caps.length} {grant.caps.length === 1 ? 'capability' : 'capabilities'}</button><button class="btn" onclick={() => (grant = null)}>Cancel</button>{/snippet}
  </Dialog>
{/if}

<style>
  .install-form { display: grid; gap: var(--s-3); padding-bottom: var(--s-4); margin-bottom: var(--s-4); border-bottom: 1px solid var(--line-soft); }
  .install-form h3 { margin: 0; }
</style>
