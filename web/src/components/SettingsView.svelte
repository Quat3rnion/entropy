<script>
  import InfoNote from './InfoNote.svelte';
  import ThemeSettings from './ThemeSettings.svelte';
  import PluginsView from './PluginsView.svelte';
  import {onMount, tick, untrack} from 'svelte';
  import {leaveDrafts} from '../lib/unsaved.js';
  import UpdatesPanel from './UpdatesPanel.svelte';
  import AccessPanel from './AccessPanel.svelte';
  import PairingPanel from './PairingPanel.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import SchedulesPanel from './SchedulesPanel.svelte';
  import ProfilesPanel from './ProfilesPanel.svelte';
  import NotificationsPanel from './NotificationsPanel.svelte';
  import MessagingPanel from './MessagingPanel.svelte';
  import RuntimePanel from './RuntimePanel.svelte';
  import ResourcesPanel from './ResourcesPanel.svelte';
  import LspPanel from './LspPanel.svelte';
  import ProvidersView from './ProvidersView.svelte';
  import SessionNaming from './SessionNaming.svelte';
  import AgentsView from './AgentsView.svelte';
  import PermissionsView from './PermissionsView.svelte';
  import UsageRing from './UsageRing.svelte';
  import UsageTiles from './UsageTiles.svelte';
  import Combo from './Combo.svelte';
  import Receipts from './Receipts.svelte';
  import ProjectLocation from './ProjectLocation.svelte';
  import SshProfiles from './SshProfiles.svelte';
  import ProjectPlanMode from './ProjectPlanMode.svelte';
  import ProjectAutoTriage from './ProjectAutoTriage.svelte';
  import ProjectAutoDispatch from './ProjectAutoDispatch.svelte';
  import ProjectAutoRetry from './ProjectAutoRetry.svelte';
  import ProjectReviewer from './ProjectReviewer.svelte';
  import ProjectSandbox from './ProjectSandbox.svelte';
  import EnvironmentsPanel from './EnvironmentsPanel.svelte';
  import RepoMapSettings from './RepoMapSettings.svelte';
  import ProjectRunBudget from './ProjectRunBudget.svelte';
  import SpendingForm from './SpendingForm.svelte';
  import ForgeFeedSettings from './ForgeFeedSettings.svelte';
  import PathField from './PathField.svelte';
  import EnrollDirectoryAction from './EnrollDirectoryAction.svelte';
  import SshNote from './SshNote.svelte';
  import {ui, need, submit, refreshBoard, refreshHealth, refreshUsage, refreshAgents, projectLabel, locateProject, goTo} from '../lib/store.svelte.js';
  import {api, post, put, enc, apiUrl, outcomeUnknown} from '../lib/api.js';
  import {notificationCountQuery} from '../lib/settings.js';
  import {sessionOptions, usageStats, pct, num, shortId, relTime, level, THRESHOLDS, REDACTION_RULES, redactText} from '../lib/format.js';

  import {PUBLISH_POLICIES} from '../lib/review.js';
  import {gitWayOut} from '../lib/checks.js';
  import {fireworkAudio} from '../lib/fireworkAudio.js';
  import SettingsDraftStatus from './SettingsDraftStatus.svelte';
  import {track, rebase, accept, isDirty, conflictOf} from '../lib/settingsDraft.js';
  import SettingsActions from './SettingsActions.svelte';
  import {CC_GROUPS, sectionTopics, subsectionFor, focusSection} from '../lib/settingsSections.js';
  // Every group says whose setting it is (lib/settingsSections.js; the command palette lists the same sections).
  const GROUPS = CC_GROUPS;
  // Sections whose changes need the admin role while sign-in is on (lib/auth.js mirrors the controller's table).
  const ADMIN_CC = ['providers', 'agents', 'permissions', 'lsp', 'schedules'];
  // Setting names are indexed too: panels are mounted on demand, so DOM search misses them.
  // The page shows `section`. The section list, the palette and links in other panels set ui.cc; when an open form has unsaved changes, the
  // operator is asked before that form is removed, and ui.cc goes back when they stay.
  let section = $state(ui.cc);
  $effect.pre(() => {
    const next = ui.cc;
    untrack(() => { if (next !== section) { if (leaveDrafts()) section = next; else ui.cc = section; } });
  });
  const activeGroup = $derived(GROUPS.find(g => g[3].some(([id]) => id === section)));
  const scope = $derived(['providers', 'permissions'].includes(section) ? 'Global' : activeGroup?.[1]);
  const access = $derived.by(() => {
    const auth = ui.auth;
    if (auth.error || auth.absent) return 'Role unavailable';
    if (auth.status === 'loading') return 'Checking access…';
    if (auth.principal) return `Role: ${auth.principal.role}${auth.required ? '' : ' · Sign-in optional'}`;
    return auth.required ? 'Not signed in' : 'Sign-in not required';
  });
  let query = $state(''), search = $state();
  const terms = $derived(query.trim().toLowerCase().split(/\s+/));
  const matches = $derived(GROUPS.map(([name, scope, why, items]) => [
    name, scope, why, items.filter(([id, label]) => terms.every(term =>
      `${name} ${scope} ${label} ${id} ${sectionTopics(id)}`.toLowerCase().includes(term)))
  ]).filter(([, , , items]) => items.length));
  function findSetting() { search.focus(); search.select(); search.scrollIntoView({block: 'nearest'}); }
  function clearSearch() { query = ''; findSetting(); }
  $effect(() => {
    const request = ui.ccFocus;
    if (!request) return;
    ui.ccFocus = null;
    if (request.section === section && (document.activeElement === document.body || document.activeElement === request.opener)) {
      focusSection(request.section, request.heading);
    }
  });
  async function chooseSection(id) {
    ui.cc = id;
    await tick();
    if (section !== id) return; // the operator kept unsaved changes
    // A search that names one panel of the section (run budget, repository map, ...) moves focus to that panel (2.13).
    focusSection(id, query.trim() ? subsectionFor(id, terms) : undefined);
  }
  function searchKey(e) {
    if (e.isComposing) return;
    if (e.key === 'Escape' && query) { e.preventDefault(); e.stopPropagation(); clearSearch(); }
    if (e.key === 'Enter' && matches.length) { e.preventDefault(); chooseSection(matches[0][3][0][0]); }
  }
  let unread = $state(null);
  // 6.04: the controller answers the count exactly; the panel never downloads rows to count them.
  async function countUnread() { try { const r = await api('/notifications' + notificationCountQuery(true)); unread = Number.isInteger(r?.count) && r.count >= 0 ? r.count : null; } catch { unread = null; } }
  let usageSession = $state(''), scoped = $state(null), scopedErr = $state(''), allSessions = $state(null), allSessionsErr = $state('');
  async function loadScoped() {
    scoped = null; scopedErr = ''; const id = usageSession; if (!id) return;
    try { const u = await api(`/usage?session=${enc(id)}`); if (id === usageSession) scoped = u; } catch (e) { if (id === usageSession) scopedErr = e.message; }
  }
  async function loadAllSessions() { try { allSessions = await api('/sessions'); allSessionsErr = ''; } catch (e) { allSessionsErr = e.message; } }
  $effect(() => { usageSession; loadScoped(); });
  let probeText = $state('Authorization: Bearer abcd1234efgh5678 and token=hunter2 plus sk-abcdefghijkl');
  const stats = $derived(usageStats(ui.usage));
  const current = $derived(ui.projects?.find(r => r.id === ui.project));
  const settingsPath = $derived(`/projects/${enc(ui.project)}/settings`);
  const currentPolicy = $derived(ui.settings?.publish_policy);
  const policyNeed = $derived(need('PATCH', settingsPath));
  // The unsaved choice survives a board poll and a change that another operator saves (settingsDraft.js).
  let policy = $state(track(undefined, '')), policyError = $state(''), savingPolicy = $state(false), savedPolicy = $state(false);
  const policyChoice = $derived(policy.value ?? '');
  const policyDirty = $derived(isDirty(policy, currentPolicy));
  const policyConflict = $derived(conflictOf(policy, currentPolicy) ? `publication mode ${PUBLISH_POLICIES[currentPolicy]?.label ?? currentPolicy}` : '');
  $effect(() => {
    const saved = currentPolicy, project = ui.project;
    untrack(() => { if (policy.project !== project) { policyError = ''; savedPolicy = false; } policy = rebase(policy, saved, project); });
  });
  function resetPolicy() { policy = track(currentPolicy, ui.project); policyError = ''; savedPolicy = false; }
  async function savePolicy() {
    if (ui.busy || policyNeed || !PUBLISH_POLICIES[policyChoice] || policyChoice === currentPolicy) return;
    const path = settingsPath, publish_policy = policyChoice;
    savingPolicy = true; policyError = '';
    const ok = await submit(async () => {
      await api(path, {method: 'PATCH', body: JSON.stringify({publish_policy})});
      await refreshBoard();
    }, 'Publication policy saved.', projectLabel(ui.project));
    savingPolicy = false;
    if (path !== settingsPath) return;
    savedPolicy = ok;
    if (!ok) policyError = `${outcomeUnknown(ui.failure) ? 'Result not known.' : 'Policy not saved.'} ${ui.failure}`;
  }
  let relocate = $state('');
  const locationKey = $derived(JSON.stringify([ui.project, current?.directory, current?.ssh_location]));
  $effect(() => { void locationKey; relocate = ''; });
  let enrollment = $state();
  const lat = $derived(ui.health?.error ? 'bad' : level(ui.health?.ms, THRESHOLDS.latencyMs));
  const plain = typeof location !== 'undefined' && location.protocol === 'http:' && !['localhost', '127.0.0.1', '[::1]'].includes(location.hostname);

  onMount(() => { refreshHealth(); refreshUsage(); loadAllSessions(); if (section !== 'notifications') countUnread(); });
</script>

<div class="stack">
  <div class="view-head"><h1 style="font-size:var(--fs-lg)">Control Center</h1><InfoNote topic="Control Center">Controller, workspace and interface settings in one place. A section is read-only unless it shows a form.</InfoNote></div>
  <div class="cc">
    <nav class="cc-nav" aria-label="Control Center sections">
      <div class="cc-search">
        <input type="search" aria-label="Search Control Center" aria-controls="cc-results" placeholder="Find a setting or section" bind:this={search} bind:value={query} onkeydown={searchKey} autocomplete="off" />
        {#if query.trim()}<div class="between"><span class="small" role="status">{matches.length ? `Matches: ${matches.reduce((count, g) => count + g[3].length, 0)}` : 'No matching sections.'}</span>
          <button class="btn small ghost" onclick={clearSearch}>Clear</button></div>{/if}
      </div>
      <div class="cc-results" id="cc-results">
        {#each matches as [name, scope, why, items] (name)}
          <div class="group" data-group={name}><div class="gh"><span class="eyebrow">{name}</span><span class="badge plain scope-badge" data-scope-badge title={why}>{scope}</span></div>
            {#each items as [id, label] (id)}
              <button aria-current={section === id ? 'page' : undefined} onclick={() => chooseSection(id)}>{label}{#if id === 'receipts' && ui.receipts.length}<span class="count">{ui.receipts.length}</span>{:else if id === 'notifications' && unread}<span class="count" data-unread>{unread}</span>{/if}</button>
            {/each}
          </div>
        {/each}
      </div>
    </nav>

    <div class="stack" id="cc-panel" tabindex="-1">
    {#if activeGroup}
      <div class="cc-context" data-cc-context>
        <div class="cluster">
          <strong>{activeGroup[3].find(([id]) => id === section)?.[1]}</strong>
          <span class="badge plain">{scope}</span>
          {#if scope === 'Project' || scope === 'Global and project'}<span class="small wrap-any">{ui.project ? projectLabel(ui.project) : 'No project selected'}</span>{/if}
          {#if scope !== 'Browser only'}<span class="small">{access}</span>{/if}
        </div>
        <button class="btn small ghost" onclick={findSetting}>Find setting</button>
      </div>
    {/if}
    {#if ADMIN_CC.includes(section) && need('PUT', '/projects/id/settings')}<p class="note info slim" role="status" data-role-banner>Signed in as <b>{ui.auth.principal?.name}</b> ({ui.auth.principal?.role}). You can read this section. Changes that need the admin role are disabled.<RoleNeed need={need('PUT', '/projects/id/settings')} what="changes in this section" /></p>{/if}
    {#if section === 'health'}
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
          </dl>
          <details class="disclosure">
            <summary>Polling and warning thresholds</summary>
            <dl class="kv">
            <dt>Polling</dt><dd>While the tab is visible, the board is read again after 5 seconds, or later if the controller is slow or does not answer. Chat and live card runs read a stream.</dd>
            <dt>Thresholds</dt><dd>Round trip: amber from {THRESHOLDS.latencyMs[0]} ms, red from {THRESHOLDS.latencyMs[1]} ms. Board age: amber from {THRESHOLDS.boardAgeS[0]} s, red from {THRESHOLDS.boardAgeS[1]} s. These are interface thresholds, not controller policy.</dd>
            </dl>
          </details>
        </div>
      </section>

    {:else if section === 'updates'}
      <UpdatesPanel />

    {:else if section === 'security'}
      <section class="panel" aria-labelledby="s1-h">
        <header><h2 id="s1-h">Connection and trust</h2>
          <span class="badge" data-tone={ui.health?.error ? 'bad' : ui.health ? 'ok' : 'unknown'}><span class="shape" aria-hidden="true"></span>{ui.health?.error ? 'controller unreachable' : ui.health ? 'controller connected' : 'checking'}</span></header>
        <div class="body">
          {#if plain}<p class="note warn"><b>Plain HTTP.</b> This page is served over HTTP on a non-loopback address, so traffic on the network path is not encrypted. Reach it through a private network path such as Tailscale or SSH, not a public address.</p>{/if}
          <dl class="kv">
            <dt>Origin</dt><dd><code>{typeof location !== 'undefined' ? location.origin : 'unknown'}</code>, same-origin <code>/api</code> proxy</dd>
            <dt>Sign-in</dt><dd data-security-signin>{ui.auth.required ? 'On' : 'Off'}{ui.auth.env_forced ? ' (forced by ENTROPY_REQUIRE_AUTH)' : ''}. {ui.auth.required ? 'Every request needs a session, and roles are enforced.' : 'Who may reach /api is decided by the network path.'} The session is an HttpOnly cookie that this page cannot read. <button class="btn small ghost" onclick={() => (ui.cc = 'auth')}>Open Access</button></dd>
            <dt>Trust</dt><dd>Enforced by the controller. This page is a management surface and not a security boundary. Tool allowlists, claims, budgets and publication policy are never decided here.</dd>
            <dt>Publication policy</dt><dd>{#if !ui.project}Open a project to read it.{:else if currentPolicy}<code>{currentPolicy}</code>, enforced by {ui.settings.enforced_by ?? 'unavailable'}{:else}Unavailable.{/if}</dd>
          </dl>
        </div>
      </section>
      <section class="panel" aria-labelledby="s2-h">
        <header><h2 id="s2-h">Log redaction policy</h2><span class="badge" data-tone="ok"><span class="shape" aria-hidden="true"></span>active in this page</span></header>
        <div class="body">
          <p class="muted">This page masks secrets before display.<InfoNote topic="the redaction policy" data-redaction-note>Before display, this page masks secrets in event details, raw event JSON, transcripts, trace events and extension configuration. It is a display filter in the browser. It does not replace redaction in the controller.</InfoNote></p>
          <ul class="plain stack tight">
            <li class="note">A field whose name contains key, token, secret, passw, authorization, credential or cookie shows <code>[redacted]</code>.</li>
            {#each REDACTION_RULES as r (r.id)}<li class="note">{r.label[0].toUpperCase() + r.label.slice(1)}.</li>{/each}
          </ul>
          <label class="field"><span>Try the filter (text stays in this page)</span><textarea rows="2" bind:value={probeText}></textarea></label>
          <pre class="block" aria-label="Redacted result">{redactText(probeText)}</pre>
        </div>
      </section>

    {:else if section === 'auth'}
      <AccessPanel />

    {:else if section === 'pairing'}
      <PairingPanel />

    {:else if section === 'schedules'}
      <SchedulesPanel />

    {:else if section === 'profiles'}
      {#if ui.project}{#key ui.project}<ProfilesPanel project={ui.project} />{/key}
      {:else}<p class="hint">Open a project to manage its profiles.</p>{/if}

    {:else if section === 'spending'}
      <section class="panel" aria-labelledby="spending-h">
        <header><h2 id="spending-h">Spending limits</h2>{#if ui.project}<span class="faint small">{projectLabel(ui.project)}</span>{/if}</header>
        <div class="body">
          {#if ui.project}{#key ui.project}<SpendingForm id={ui.project} project name={projectLabel(ui.project)} />{/key}
          {:else}<p class="hint">Open a project to set its spending limits.</p>{/if}
        </div>
      </section>

    {:else if section === 'notifications'}
      <NotificationsPanel onunread={n => (unread = n)} />
    {:else if section === 'forge-activity'}
      {#if ui.project}{#key ui.project}<ForgeFeedSettings project={ui.project} />{/key}
      {:else}<p class="hint">Open a project to set up forge activity.</p>{/if}

    {:else if section === 'runtime'}
      <RuntimePanel />

    {:else if section === 'resources'}
      <ResourcesPanel />

    {:else if section === 'lsp'}
      <LspPanel />

    {:else if section === 'plugins'}
      <PluginsView packageFirst={true} />

    {:else if section === 'receipts'}
      <section class="panel" aria-labelledby="r-h">
        <header><h2 id="r-h">This tab's action log {#if ui.receipts.length}<span class="count">{ui.receipts.length}</span>{/if}</h2><span class="badge plain">browser only</span></header>
        <div class="body flush"><div style="padding: var(--s-3) var(--s-4)"><p class="hint">Actions of this browser tab, in memory only.<InfoNote topic="the action log" data-log-note>Each row is an action this browser tab sent, with the controller's answer. It lives in memory and clears on reload. It is <b>not</b> the controller's event log, not the durable receipts that plugins leave (see Plugins), and not the delivery status of a message.</InfoNote></p></div>
          <Receipts limit={50} /></div>
      </section>

    {:else if section === 'location'}
      <section class="panel" aria-labelledby="pl-h">
        <header><h2 id="pl-h">Project location</h2>{#if ui.project}<span class="faint small">{projectLabel(ui.project)}</span>{/if}</header>
        <div class="body">
          {#if !ui.project}<p class="hint">Open a project to read its location.</p>
          {:else}
            {#if ui.projectsError}<p class="note warn" role="status">The project list could not be refreshed ({ui.projectsError}).{current ? ' The directory below is from the last list received.' : ''}</p>{/if}
            <ProjectLocation project={current} />
            {#if current && !current.ssh_location && ui.health?.platform !== 'android_local'}
            <p class="hint">A path on the controller host.<InfoNote topic="the project location">The directory is on the controller host. Git remote names and URLs come from that checkout. They do not set the project's publication policy.</InfoNote></p>
            <form class="form narrow" onsubmit={e => { e.preventDefault(); enrollment?.review(); }}>
              <PathField projectImport disabled={!!need('GET', '/fs/project-roots')} label={current?.directory ? 'Replace the project directory on the controller host' : 'Import a directory on the controller host'} bind:value={relocate} hint="Choose a Git checkout or a plain folder. A folder needs no Git." />
              {#key JSON.stringify([ui.project, relocate, current?.directory])}
                <EnrollDirectoryAction bind:this={enrollment} directory={relocate} replaces={current?.directory} label="Import directory" ready={!!relocate} requiredRole={need('GET', '/fs/project-roots') || need('POST', '/projects/id/location')}
                  onenroll={async options => { if (await locateProject(ui.project, relocate, projectLabel(ui.project), options)) relocate = ''; }} />
              {/key}
            </form>
            {/if}
          {/if}
        </div>
      </section>
      {#if current && ui.health?.platform !== 'android_local'}
        <section class="panel" aria-labelledby="ssh-profiles-h">
          <header><h2 id="ssh-profiles-h">SSH profiles</h2></header>
          <div class="body">
            {#if ui.auth.principal?.id && ['admin', 'owner'].includes(ui.auth.principal.role)}
              {#key JSON.stringify([locationKey, ui.auth.principal.id])}
                <SshProfiles project={current.id} {current} />
              {/key}
            {:else}
              <p class="hint">Sign in as an admin or owner to manage SSH profiles.</p>
            {/if}
          </div>
        </section>
      {/if}
      <section class="panel" aria-labelledby="pe-h">
        <header><h2 id="pe-h">Creating a project</h2></header>
        <div class="body"><p class="hint">Create or import projects on the Projects page.<InfoNote topic="creating projects" data-create-elsewhere>Choose New or Import on the <b>Projects page</b> (Work group, or All projects in the left sidebar). This page only changes where the open project's checkout is.</InfoNote></p>
          <div><button class="btn small primary" onclick={() => goTo('projects')}>Open the Projects page</button></div></div>
      </section>
      {#if ui.health?.platform !== 'android_local'}<SshNote />{/if}

    {:else if section === 'project'}
      <section class="panel cc-fields" aria-labelledby="p-h">
        <header><h2 id="p-h">Publication policy</h2></header>
        <div class="body">
          {#if !ui.project}<p class="hint">Open a project to read its policy.</p>
          {:else if currentPolicy}
            <dl class="kv"><dt>Policy</dt><dd><code>{currentPolicy}</code></dd><dt>Meaning</dt><dd>{PUBLISH_POLICIES[currentPolicy]?.detail ?? 'Unknown policy'}</dd>
              <dt>Enforced by</dt><dd>{ui.settings.enforced_by ?? 'Unavailable'}</dd><dt>Project ID</dt><dd><code>{ui.project}</code></dd></dl>
            {#if ui.settings.git_base === false}<p class="note info" role="status" data-publish-nogit>Publication needs a Git repository with a commit. Approval keeps the changes in the project folder. To publish, {gitWayOut(ui.settings)}.</p>{/if}
            {#if policyNeed}<p class="hint">Only admins can change this policy.<RoleNeed need={policyNeed} what="changing publication policy" /></p>
            {:else}
              <form class="form cc-divider" onsubmit={e => { e.preventDefault(); savePolicy(); }}>
                <label class="field"><span>Publication mode</span>
                  <select class="narrow" value={policyChoice} disabled={ui.busy} onchange={e => { policy = accept({...policy, value: e.currentTarget.value}, currentPolicy, ui.project); policyError = ''; savedPolicy = false; }}>
                    {#each Object.entries(PUBLISH_POLICIES) as [key, policy] (key)}
                      <option value={key}>{policy.label}</option>
                    {/each}
                  </select>
                </label>
                <SettingsDraftStatus conflict={policyConflict} />
                {#if policyChoice !== currentPolicy}<p class="hint">{PUBLISH_POLICIES[policyChoice]?.detail}</p>{/if}
                <SettingsActions label="Save publication policy" dirty={policyDirty} invalid={!PUBLISH_POLICIES[policyChoice]}
                  saving={savingPolicy} saved={savedPolicy} error={policyError} reset={resetPolicy} />
              </form>
            {/if}
          {:else}<p class="hint err">Publication policy unavailable.</p>{/if}
        </div>
      </section>

      <ProjectPlanMode />
      {#key ui.project}
        <ProjectAutoTriage project={ui.project} />
        <ProjectAutoDispatch project={ui.project} />
        <ProjectAutoRetry project={ui.project} />
        <ProjectSandbox project={ui.project} />
        <ProjectReviewer project={ui.project} />
      {/key}
      <RepoMapSettings />
      <ProjectRunBudget />

    {:else if section === 'environments'}
      <EnvironmentsPanel />
    {:else if section === 'messaging'}
      {#key JSON.stringify([ui.auth.principal?.id, ui.auth.principal?.role, ui.auth.required, need('GET', '/messaging')])}
        <MessagingPanel />
      {/key}
    {:else if section === 'agents'}
      <AgentsView />

    {:else if section === 'permissions'}
      <PermissionsView />

    {:else if section === 'providers'}
      <ProvidersView />

    {:else if section === 'naming'}
      <SessionNaming />

    {:else if section === 'usage'}
      <section class="panel" aria-labelledby="u-h">
        <header><h2 id="u-h">Usage, all sessions</h2><span class="cluster"><button class="btn small" onclick={() => { ui.view = 'stats'; setTimeout(() => document.getElementById('stats-prices')?.scrollIntoView({block: 'start'}), 400); }} data-open-stats>Open Stats and Prices</button><a class="btn small" href={apiUrl('/usage/export')} target="_blank" rel="noopener">Open raw usage export (JSON)</a></span></header>
        <div class="body">
          {#if ui.usageError}<p class="note bad" role="alert">{ui.usageError}</p>{:else if !ui.usage}<p class="hint">Loading usage...</p>
          {:else}
            <div class="usage-cue"><UsageRing share={stats.cacheShare} /><p class="muted small">Cache read share.<InfoNote topic="the usage ring">The ring shows the cache read share of input-side tokens: cache read / (input + cache read + cache write). The API reports no context window size, so there is no "context used" gauge.</InfoNote></p></div>
            <UsageTiles summary={ui.usage} label="Usage of all sessions" />
            <dl class="kv">
              <dt>Records</dt><dd>{num(ui.usage.records)}</dd>
              <dt>Cache read share</dt><dd>{pct(stats.cacheShare)}</dd>
            </dl>
            {#if !ui.usage.records}<p class="note info">No usage has been recorded. Zero means nothing recorded.</p>{/if}
          {/if}
        </div>
      </section>
      <section class="panel" aria-labelledby="us2-h">
        <header><h2 id="us2-h">Usage of one session</h2></header>
        <div class="body">
          <Combo label="Session" bind:value={usageSession} options={sessionOptions(allSessions)} clearable loading={allSessions === null && !allSessionsErr} error={allSessionsErr}
            empty="The controller has no sessions recorded." placeholder="Search sessions by goal, agent or status" hint="Choose a session to see its own usage. Leave it empty for the all-sessions figures above." />
          {#if usageSession}<UsageTiles summary={scoped} error={scopedErr} label="Usage of the selected session" />{/if}
        </div>
      </section>

    {:else}
      <section class="panel cc-fields" aria-labelledby="d-h">
        <header><h2 id="d-h">Appearance and behavior</h2><span class="hint">Saved in this browser.<InfoNote topic="display settings">Every theme uses the same geometry. Changes apply immediately.</InfoNote></span></header>
        <div class="body">
          <ThemeSettings part="choice" />
          <div class="split cc-divider">
          <fieldset class="field"><legend>Row density</legend>
            <div class="cluster"><label class="check"><input type="radio" name="dens" value="compact" bind:group={ui.density}> Compact</label>
              <label class="check"><input type="radio" name="dens" value="comfortable" bind:group={ui.density}> Comfortable</label></div></fieldset>
          <fieldset class="field" data-chat-density-setting><legend>Chat density</legend>
            <div class="cluster"><label class="check"><input type="radio" name="chat-dens" value="comfy" bind:group={ui.chatDensity}> Comfy</label>
              <label class="check"><input type="radio" name="chat-dens" value="compact" bind:group={ui.chatDensity}> Compact</label>
              <InfoNote topic="chat density">Comfy shows each message as a block with its own header. Compact shows one line per message, <code>HH:MM nick&gt; text</code>, like an IRC client, so about twice as many messages fit on the screen. It applies to the chat, card transcripts and the Sessions transcript, together with Zen.</InfoNote></div></fieldset>
          </div>
          <div class="stack tight cc-divider">
          <div class="cluster"><label class="check"><input type="checkbox" bind:checked={ui.reopenChat}> Reopen the last chat per project</label>
            <InfoNote topic="reopening chats">When you return to Chat, show the last recorded session you viewed in this project. This does not start a run.</InfoNote></div>
          <div class="cluster" data-celebrate-setting><label class="check"><input type="checkbox" bind:checked={ui.celebrate}> Celebrate completed cards</label>
            <InfoNote topic="celebrating completed cards">When this browser sees a card move to done, a short fireworks show plays over the page and a note names the card. Cards that were already done when the board loaded never celebrate. With reduced motion turned on in the system, only the note shows.</InfoNote></div>
          {#if ui.celebrate}
            <div class="sub-setting" data-firework-sound-setting>
              <div class="cluster"><label class="check"><input type="checkbox" bind:checked={ui.fireworkSounds} onchange={() => { if (ui.fireworkSounds) fireworkAudio().unlock(); }}> Firework sounds</label>
                <InfoNote topic="firework sounds">The fireworks also play a launch whistle, a bang and a crackle, made in the browser. Off by default. The browser allows sound only after you click or press a key on the page. There is no sound with reduced motion, in a hidden tab, or when the fireworks are off.</InfoNote></div>
              {#if ui.fireworkSounds}
                <label class="range-row" data-firework-volume><span>Volume</span><input type="range" min="0" max="1" step="0.05" bind:value={ui.fireworkVolume} aria-valuetext="{Math.round(ui.fireworkVolume * 100)} percent"><output class="num">{Math.round(ui.fireworkVolume * 100)}%</output></label>
              {/if}
            </div>
          {/if}
          </div>
        </div>
      </section>
      <ThemeSettings part="custom" />
    {/if}
    </div>
  </div>
</div>
