<script>
  // GitLab connection and settings of one project: GET/PUT /api/projects/:id/forge and GET /api/forge/whoami.
  // The token stays on the controller host; this page knows only the NAME of the environment variable that holds it.
  // A save makes the controller ask GitLab who the token belongs to at once, so a wrong name or a refused token shows here, not later.
  import InfoNote from './InfoNote.svelte';
  import {untrack} from 'svelte';
  import Combo from './Combo.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, put, enc} from '../lib/api.js';
  import {relTime, clock} from '../lib/format.js';
  import {DEFAULT_TOKEN_VAR, settingsView, connectionState, blankForm, settingsProblem, settingsPayload, sameSettings, projectOption, branchOption, projectSearch, forgeQuery, page} from '../lib/forge.js';
  let {project, settings = null, error = '', onsaved} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let who = $state(null), testing = $state(false), f = $state(blankForm(null)), formFor = $state(''), saveErr = $state(''), saved = $state(null), editing = $state(false);
  let projects = $state([]), projErr = $state(''), projLoading = $state(false), projNext = $state(null), projQ = '';
  let branches = $state([]), branchErr = $state(''), branchLoading = $state(false), branchFor = '';
  const v = $derived(settingsView(settings));
  const conn = $derived(connectionState(settings, who));
  const problem = $derived(settingsProblem(f));
  const dirty = $derived(!!settings && !sameSettings(settings, f));
  const canList = $derived(!!settings && !who?.error && ((v.tokenVar && v.account) || who?.ok));
  const missing = $derived(error && /\(404\)/.test(error));
  // Reset the form when another project's settings arrive, never while the operator is editing.
  $effect(() => { if (settings && settings.project_id !== formFor) { formFor = settings.project_id; f = blankForm(settings); who = null; saved = null; saveErr = ''; projects = []; branches = []; branchFor = ''; editing = !v.saved; } });
  // Read the project list again whenever the token that answers could have changed: another saved variable, another verified account, or a test that worked.
  let listKey = '';
  $effect(() => { const k = canList ? `${v.tokenVar}|${v.account}|${who?.ok ? who.username : ''}` : ''; if (k !== listKey) { listKey = k; projects = []; projErr = ''; projNext = null; branchFor = ''; if (k) untrack(() => loadProjects('')); } });
  $effect(() => { const g = f.gitlab; if (canList && g && g !== branchFor) { branchFor = g; loadBranches(g); } });

  async function test() {
    testing = true; who = null;
    try { const r = await api('/forge/whoami' + forgeQuery({project})); who = {ok: true, username: String(r.username ?? ''), name: String(r.name ?? '')}; }
    catch (e) { who = {error: e.message}; } finally { testing = false; }
  }
  async function loadProjects(word, append = false) {
    projLoading = true; projErr = ''; projQ = word;
    try { const r = page(await api('/forge/projects' + forgeQuery({project, search: word, page: append ? projNext : undefined}))); if (projQ !== word) return [];
      const opts = r.items.map(projectOption); const seen = new Set(projects.map(o => o.value)); projects = [...projects, ...opts.filter(o => !seen.has(o.value))]; projNext = r.next; return opts.map(o => o.value); }
    catch (e) { projErr = e.message; return []; } finally { projLoading = false; }
  }
  const searchProjects = q => { const s = projectSearch(q); if (!s.server) return Promise.resolve(null); return loadProjects(s.server); };
  async function loadBranches(g) {
    branchLoading = true; branchErr = ''; branches = [];
    try { const r = page(await api('/forge/branches' + forgeQuery({project, gitlab_project: g}))); if (branchFor === g) branches = r.items.map(branchOption); }
    catch (e) { if (branchFor === g) branchErr = e.message; } finally { branchLoading = false; }
  }
  async function save() {
    if (problem) return; saveErr = ''; saved = null;
    const ok = await submit(async () => { const r = await put(`/projects/${enc(project)}/forge`, settingsPayload(f)); saved = r; await onsaved?.(r); return r; },
      r => (r.account ? `GitLab settings saved. The controller verified the token as ${r.account}.` : 'GitLab settings saved.'), 'GitLab settings');
    // The controller stores the settings before it asks GitLab, so a refused token still leaves them saved, with the account of the last good check.
    // The connection badge then shows the refusal, not that older account.
    if (!ok) { saveErr = ui.failure; who = {error: ui.failure}; formFor = project; await onsaved?.(null); } else { editing = false; who = null; f = blankForm(saved); }
  }
  const fallbackProject = $derived(f.gitlab && !projects.some(o => o.value === f.gitlab) ? `GitLab project ${f.gitlab} (not in the loaded list)` : '');
  const fallbackBranch = $derived(f.branch && !branches.some(o => o.value === f.branch) ? `${f.branch} (not in the loaded list)` : '');
</script>

<section class="panel" aria-labelledby="gc-h-{uid}" data-forge-connection>
  <header><h2 id="gc-h-{uid}">Connection</h2>
    <span class="cluster"><span class="badge" data-tone={conn.tone} data-conn-state><span class="shape" aria-hidden="true"></span>{conn.label}</span>
      <button class="btn small" disabled={testing || !settings} onclick={test} data-test-connection>{testing ? 'Testing...' : 'Test connection'}</button></span></header>
  <div class="body">
    {#if error}<div class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-settings-error>{missing ? 'This controller has no GitLab endpoint (HTTP 404). ' : 'The GitLab settings could not be read. '}{error}
      {#if !missing}<div class="cluster" style="margin-top:var(--s-2)"><button class="btn small" onclick={() => onsaved?.()} data-settings-retry>Retry</button></div>{/if}</div>
    {:else if !settings}<p class="hint">Reading the GitLab settings...</p>
    {:else}
      {#if who?.error}<p class="note bad" role="alert" data-whoami-error><b>Test failed.</b> {who.error}</p>
      {:else if who?.ok}<p class="note ok" role="status" data-whoami-ok><b>Connected.</b> The token belongs to <b data-account>{who.username}</b>{who.name ? ` (${who.name})` : ''}.</p>{/if}
      {#if !v.saved}
        <div class="empty left" data-forge-empty>
          <h3>GitLab is not set up for this project</h3>
          <ol class="steps-list">
            <li>On the controller host, put a GitLab personal access token with the <code>api</code> scope in an environment variable, for example <code>{DEFAULT_TOKEN_VAR}</code>. The controller reads its environment when it starts, so restart it after you set the variable.</li>
            <li>Enter the variable <b>name</b> below and save. The controller asks GitLab who the token belongs to at once and shows the account here.</li>
            <li>Choose the GitLab project and its default branch from the lists, then save again.</li>
          </ol>
          <p class="hint xs"><InfoNote topic="testing the connection">Test connection works before you save: with no saved name the controller tries <code>{DEFAULT_TOKEN_VAR}</code>.</InfoNote></p>
        </div>
      {:else}
        <dl class="kv small-kv" data-forge-settings>
          <dt>Token variable</dt><dd><code data-token-var>{v.tokenVar || DEFAULT_TOKEN_VAR}</code> <span class="faint xs">{v.tokenVar ? 'name only; the value stays on the controller host' : 'not saved; the controller uses this name by default'}</span></dd>
          <dt>Account</dt><dd data-cached-account>{v.account || 'not verified yet'}</dd>
          <dt>GitLab project</dt><dd data-gitlab-project>{#if v.gitlab}{projects.find(o => o.value === v.gitlab)?.label ?? `project ${v.gitlab}`}{:else}<span class="muted">not chosen</span>{/if}</dd>
          <dt>Default branch</dt><dd>{v.branch || 'not chosen'}</dd>
          {#if v.at}<dt>Saved</dt><dd><time datetime={v.at} title={clock(v.at)}>{relTime(v.at, ui.now)}</time></dd>{/if}
        </dl>
        <div><button class="btn small" aria-expanded={editing} aria-controls="gf-{uid}" onclick={() => { editing = !editing; if (editing) f = blankForm(settings); }}>{editing ? 'Close settings' : 'Edit settings'}</button></div>
      {/if}

      {#if editing || !v.saved}
        <form class="form narrow" id="gf-{uid}" aria-label="GitLab settings" onsubmit={e => { e.preventDefault(); save(); }} data-forge-form>
          <label class="field"><span>Token variable (name only)</span><input bind:value={f.tokenVar} placeholder={DEFAULT_TOKEN_VAR} autocomplete="off" spellcheck="false" data-token-input></label>
          <p class="hint xs">The name of an environment variable on the controller host, such as <code>{DEFAULT_TOKEN_VAR}</code>. Never paste the token itself: a value that looks like a token is refused here.</p>
          {#if canList}
            <Combo label="GitLab project" bind:value={f.gitlab} options={projects} loading={projLoading && !projects.length} error={projErr} onquery={searchProjects} fallback={fallbackProject} clearable
              empty="The token sees no projects." placeholder="Search GitLab projects" hint="Projects the token can see. Typing searches GitLab for one plain word." />
            {#if projNext}<div><button type="button" class="btn small" disabled={projLoading} onclick={() => loadProjects(projQ, true)}>Load more projects</button></div>{/if}
            <Combo label="Default branch" bind:value={f.branch} options={branches} loading={branchLoading} error={branchErr} fallback={fallbackBranch} clearable
              empty={f.gitlab ? 'This project has no branches.' : 'Choose the GitLab project first.'} placeholder="Search branches" />
          {:else}
            <p class="hint" data-lists-wait>The project and branch lists appear once a token works: save the variable name (the controller verifies it), or press Test connection.</p>
          {/if}
          {#if problem}<p class="hint bad-t" data-problem>{problem}</p>{/if}
          <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || (v.saved && !dirty)} data-save-settings>Save and verify</button>
            {#if v.saved}<button type="button" class="btn" onclick={() => { editing = false; f = blankForm(settings); }}>Cancel</button>{/if}</div>
          {#if saveErr}<p class="note bad" role="alert" data-save-error><b>The token was not verified.</b> {saveErr} <span class="block xs">The controller stores the settings before it checks the token, so they are saved, but not verified. Fix the variable on the host or the name here, then save again.</span></p>{/if}
        </form>
      {/if}
      {#if saved && !editing}<p class="note ok" role="status" data-saved>Saved{saved.account ? `. The controller verified the token as ${saved.account}` : ''}.</p>{/if}
    {/if}
  </div>
</section>
