<script>
  import ForgeCredential from './ForgeCredential.svelte';
  import ForgeAuthOff from './ForgeAuthOff.svelte';
  import LegacyGitLabToken from './LegacyGitLabToken.svelte';
  import {untrack, onDestroy} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import {allowDiscard} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {ui, need} from '../lib/store.svelte.js';
  import {api, put, enc} from '../lib/api.js';
  import {relTime, clock, redactText} from '../lib/format.js';
  import {settingsView, connectionState, blankForm, settingsProblem, settingsPayload, sameSettings, projectOption, branchOption, projectSearch, forgeQuery, page, controllerReason} from '../lib/forge.js';
  let {project, settings = null, error = '', onsaved} = $props();
  const uid = $props.id();
  let who = $state(null), testing = $state(false), f = $state(blankForm(null)), base = $state.raw(blankForm(null)), conflict = $state.raw(null), formFor = $state(''), saveErr = $state(''), saved = $state(null), editing = $state(false);
  let projects = $state([]), projErr = $state(''), projLoading = $state(false), projNext = $state(null), projQ = '';
  let branches = $state([]), branchErr = $state(''), branchLoading = $state(false), branchFor = '';
  const v = $derived(settingsView(settings));
  const conn = $derived(connectionState(who));
  const problem = $derived(settingsProblem(f));
  const dirty = $derived(!!settings && !sameSettings(settings, f));
  const canList = $derived(!!settings && who?.ok);
  const credential = $derived(`/projects/${enc(project)}/forge/gitlab/credential`);
  const principal = $derived(ui.auth.principal);
  const authOff = $derived(ui.auth.status === 'ready' && !ui.auth.required);
  const admin = $derived(!!principal?.id && ['admin', 'owner'].includes(principal.role));
  const credentialNeed = $derived(need('GET', credential, {signedIn: true}) || need('PUT', credential, {signedIn: true}) || need('POST', `${credential}/remove`, {signedIn: true}));
  // The connection test, the project list and the branch list need the same role. The lists load only after a test.
  const testNeed = $derived(need('GET', '/forge/whoami') || need('GET', '/forge/projects') || need('GET', '/forge/branches'));
  const saveNeed = $derived(need('PUT', `/projects/${enc(project)}/forge`));
  let changing = $state(false), saving = $state(false), generation = 0, live = true;
  onDestroy(() => { live = false; });
  function restart(from) { f = blankForm(from); base = blankForm(from); conflict = null; }
  const useNewer = () => { if (allowDiscard({label: 'GitLab settings', dirty: () => dirty, discard: () => {}})) { f = {...base}; conflict = null; } };
  const FORGE_LABELS = {tokenVar: 'Legacy token variable', gitlab: 'GitLab project', branch: 'Default branch'};
  function invalidate() {
    generation++; who = null; saved = null; testing = false;
    projects = []; projLoading = false; projNext = null; projErr = '';
    branches = []; branchFor = ''; branchLoading = false; branchErr = '';
  }
  const missing = $derived(error && /\(404\)/.test(error));
  // Reset the form when another project's settings arrive, never while the operator is editing.
  $effect(() => { if (settings && settings.project_id !== formFor) { formFor = settings.project_id; restart(settings); who = null; saved = null; saveErr = ''; projects = []; branches = []; branchFor = ''; editing = !v.saved; } });
  // Only a successful test can start discovery.
  $effect(() => { if (canList) untrack(() => loadProjects('')); });
  $effect(() => { const g = f.gitlab; if (canList && g && g !== branchFor) { branchFor = g; loadBranches(g); } });

  async function test() {
    if (testNeed) return;
    invalidate(); const g = generation; testing = true;
    try {
      const r = await api('/forge/whoami' + forgeQuery({project}), {cache: 'no-store', redirect: 'error'});
      if (!r?.username) throw new Error();
      if (live && g === generation) who = {ok: true, username: redactText(r.username), name: redactText(r.name ?? '')};
    } catch (e) {
      const reason = controllerReason(e);
      if (live && g === generation) who = {error: 'Check the controller host sign-in or the project token, then try again.', reason};
    }
    finally { if (live && g === generation) testing = false; }
  }
  async function loadProjects(word, append = false) {
    const g = generation; projLoading = true; projErr = ''; projQ = word;
    try { const r = page(await api('/forge/projects' + forgeQuery({project, search: word, page: append ? projNext : undefined}))); if (!live || g !== generation || projQ !== word) return [];
      const opts = r.items.map(projectOption); const seen = new Set(projects.map(o => o.value)); projects = [...projects, ...opts.filter(o => !seen.has(o.value))]; projNext = r.next; return opts.map(o => o.value); }
    catch { if (live && g === generation && projQ === word) projErr = 'Could not load GitLab projects.'; return []; } finally { if (live && g === generation && projQ === word) projLoading = false; }
  }
  const searchProjects = q => { const s = projectSearch(q); if (!s.server) return Promise.resolve(null); return loadProjects(s.server); };
  async function loadBranches(g) {
    const version = generation; branchLoading = true; branchErr = ''; branches = [];
    const current = () => live && generation === version && f.gitlab === g;
    try { const r = page(await api('/forge/branches' + forgeQuery({project, gitlab_project: g}))); if (current()) branches = r.items.map(branchOption); }
    catch { if (current()) branchErr = 'Could not load branches for this project.'; } finally { if (current()) branchLoading = false; }
  }
  async function save() {
    if (saveNeed || problem || !dirty || saving || changing || testing) return; saveErr = ''; saved = null; saving = true;
    if (v.tokenVar !== f.tokenVar.trim()) invalidate();
    const form = {...$state.snapshot(f), tokenVar: f.tokenVar.trim()}, path = `/projects/${enc(project)}/forge`;
    try {
      const done = await saveOver({what: 'GitLab settings', form, original: base, joined: [['gitlab', 'branch']], write: () => put(path, settingsPayload(form)),
        read: async () => { const row = await api(path); return {form: blankForm(row), row}; }});
      const r = done.result ?? done.stored.row;
      if (live) { await onsaved?.(); if (live) { saved = r; restart(r); editing = false; } }
    } catch (e) {
      if (live && e.newer) { f = e.newer.form; base = e.newer.original; conflict = conflictRows(e.newer.changes, FORGE_LABELS); await onsaved?.(); return; }
      // The controller stores the settings before it tests the connection. The stored values are then the ones of this save, not of another user.
      const now = await api(path).catch(() => null);
      if (live && now && sameSettings(now, form)) base = blankForm(now);
      if (live) { invalidate(); saveErr = 'The controller did not confirm the settings. Check the saved values and test the connection again.'; await onsaved?.(); } }
    finally { if (live) saving = false; }
  }
  const fallbackProject = $derived(f.gitlab && !projects.some(o => o.value === f.gitlab) ? `GitLab project ${f.gitlab} (not in the loaded list)` : '');
  const fallbackBranch = $derived(f.branch && !branches.some(o => o.value === f.branch) ? `${f.branch} (not in the loaded list)` : '');
</script>

<section class="panel" aria-labelledby="gc-h-{uid}" data-forge-connection>
  <header><h2 id="gc-h-{uid}">Connection</h2>
    <span class="cluster"><span class="badge wrap" data-tone={conn.tone} data-conn-state><span class="shape" aria-hidden="true"></span>{conn.label}</span>
      <button class="btn small" disabled={testing || changing || saving || !settings || !!testNeed} onclick={test} data-test-connection>{testing ? 'Testing...' : 'Test connection'}</button><RoleNeed need={testNeed} what="Test connection" /></span></header>
  <div class="body">
    {#if error}<div class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-settings-error>{missing ? 'This controller has no GitLab endpoint (HTTP 404). ' : 'The GitLab settings could not be read. '}{error}
      {#if missing}<p>Use a controller that supports GitLab settings, then retry here.</p>{/if}
      <div class="cluster" style="margin-top:var(--s-2)"><button class="btn small" onclick={() => onsaved?.()} data-settings-retry>Retry settings</button></div></div>
    {:else if !settings}<p class="hint">Reading the GitLab settings...</p>
    {:else}
      {#if who?.error}<div class="note bad" role="alert" data-whoami-error><b>Test failed.</b> {who.error}
        {#if who.reason}<p class="reason">The controller said: <span data-whoami-reason>{who.reason}</span></p>{/if}</div>
      {:else if who?.ok}<p class="note ok" role="status" data-whoami-ok><b>Connected as <span data-account>{who.username}</span></b>{who.name ? ` (${who.name})` : ''}.</p>{/if}
      {#if !testNeed}<section class="stack tight" aria-labelledby="{uid}-glab">
        <h3 id="{uid}-glab">Controller host sign-in</h3>
        <p class="hint">The controller uses the first of these that it finds: a saved project token, a token in the controller's environment (<code>{v.tokenVar || 'GITLAB_TOKEN'}</code>), then the <code>glab</code> sign-in of the account that runs the controller. To use host sign-in, run <code>glab auth login</code> as that account on the controller host and choose the GitLab host for this project. Then select <b>Test connection</b> here.</p>
      </section>{/if}
      {#if admin && !credentialNeed}
        <ForgeCredential {project} onchange={() => { changing = true; invalidate(); }} onsettled={() => changing = false} />
      {:else if authOff}
        <section class="stack tight" aria-labelledby="{uid}-pat"><h3 id="{uid}-pat">Personal access token</h3><ForgeAuthOff /></section>
      {:else}
        <section class="stack tight" aria-labelledby="{uid}-pat"><h3 id="{uid}-pat">Personal access token</h3>
          <p class="hint">{admin ? 'This controller does not offer project token management for this account. Use host sign-in or update the controller.' : 'Only a signed-in Admin or Owner can add, replace or remove a token for this Entropy project.'}</p></section>
      {/if}
      {#if admin}
        <LegacyGitLabToken {project} onchange={() => { changing = true; invalidate(); }} onsettled={() => changing = false} />
      {/if}
      {#if v.saved}
        <dl class="kv small-kv" data-forge-settings>
          {#if v.tokenVar}<dt>Legacy token variable</dt><dd><code data-token-var>{v.tokenVar}</code></dd>{/if}
          {#if v.account}<dt>Last saved account</dt><dd data-cached-account>{v.account}</dd>{/if}
          <dt>GitLab project</dt><dd data-gitlab-project>{#if v.gitlab}{projects.find(o => o.value === v.gitlab)?.label ?? `project ${v.gitlab}`}{:else}<span class="muted">not chosen</span>{/if}</dd>
          <dt>Default branch</dt><dd>{v.branch || 'not chosen'}</dd>
          {#if v.at}<dt>Saved</dt><dd><time datetime={v.at} title={clock(v.at)}>{relTime(v.at, ui.now)}</time></dd>{/if}
        </dl>
        <div class="cluster"><button class="btn small" disabled={!!saveNeed} aria-expanded={editing && !saveNeed} aria-controls="gf-{uid}" onclick={() => { editing = !editing; if (editing) restart(settings); }}>{editing && !saveNeed ? 'Close settings' : 'Edit settings'}</button><RoleNeed need={saveNeed} what="Edit settings" /></div>
      {/if}

      {#if saveNeed}
        {#if !v.saved}<p class="hint" data-settings-reader>No GitLab project is saved.{' '}{saveNeed === 'unknown' ? 'The controller did not report who can choose one.' : `Choosing one needs the ${saveNeed} role.`}</p>{/if}
      {:else if editing || !v.saved}
        <form class="form narrow" id="gf-{uid}" aria-label="GitLab settings" onsubmit={e => { e.preventDefault(); save(); }} data-forge-form>
          {#if v.tokenVar}
            <label class="field"><span>Legacy token variable (name only)</span><input bind:value={f.tokenVar} autocomplete="off" spellcheck="false" data-token-input></label>
            <p class="hint xs">Used when there is no stored project token. The name must contain GITLAB and end with TOKEN or _PAT. Clear this name and save to use host sign-in instead. Do not enter a token here.</p>
          {/if}
          {#if canList}
            <Combo label="GitLab project" bind:value={f.gitlab} onchange={() => { f.branch = ''; branches = []; branchFor = ''; }} options={projects} loading={projLoading && !projects.length} error={projErr} onquery={searchProjects} fallback={fallbackProject} clearable
              empty="No projects available to this account." placeholder="Search GitLab projects" hint="Type a word to search the projects this account can access." />
            {#if projNext}<div><button type="button" class="btn small" disabled={projLoading} onclick={() => loadProjects(projQ, true)}>Load more projects</button></div>{/if}
            {#if projErr}<button type="button" class="btn small" disabled={projLoading} onclick={() => loadProjects(projQ)}>Retry projects</button>{/if}
            <Combo label="Default branch" bind:value={f.branch} options={branches} loading={branchLoading} error={branchErr} fallback={fallbackBranch} clearable
              empty={f.gitlab ? 'This project has no branches.' : 'Choose the GitLab project first.'} placeholder="Search branches" />
            {#if branchErr}<button type="button" class="btn small" disabled={branchLoading} onclick={() => loadBranches(f.gitlab)}>Retry branches</button>{/if}
          {:else}
            <p class="hint" data-lists-wait>Select <b>Test connection</b> to load GitLab projects. Then choose a project to load its branches.</p>
          {/if}
          {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
          {#if conflict}{#key conflict}<EditConflict what="GitLab connection" save="Save settings" rows={conflict} disabled={saving} onuse={useNewer} />{/key}{/if}
          {#if canList || v.saved}<div class="cluster"><button class="btn primary" disabled={saving || testing || changing || !!problem || !dirty} data-save-settings>{saving ? 'Saving...' : 'Save settings'}</button>
            {#if v.saved}<button type="button" class="btn" disabled={saving} onclick={() => { editing = false; restart(settings); }}>Cancel</button>{/if}</div>{/if}
          {#if saveErr}<p class="note bad" role="alert" data-save-error>{saveErr}</p>{/if}
        </form>
      {/if}
      {#if saved && !editing}<p class="note ok" role="status" data-saved>GitLab settings saved.</p>{/if}
    {/if}
  </div>
</section>

<style>
  .reason { margin: var(--s-1) 0 0; overflow-wrap: anywhere; }
</style>
