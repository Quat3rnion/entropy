<script>
  import {takeFailure} from '../lib/inlineFailure.js';
  import {needText} from '../lib/auth.js';
  import {untrack} from 'svelte';
  import {api, del, enc, post} from '../lib/api.js';
  import {need, submit, ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';
  import {opener, revealEditor, returnFocus} from '../lib/reveal.js';
  import {catalogueMatches, hasBlocked, hubPath, profileOptions, projectPath} from '../lib/upkeep.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import GitDiff from './GitDiff.svelte';
  import InfoNote from './InfoNote.svelte';
  import Tabs from './Tabs.svelte';

  let tab = $state('catalogue'), profiles = $state(null), data = $state(null), readError = $state(null);
  let profile = $state(''), kind = $state('local'), location = $state(''), query = $state('');
  let review = $state(null), approveWarnings = $state(false), errors = $state({});
  let token = 0, reviewToken = 0;
  // 2.03: the review opens above the list. Preview moves the focus to its heading; Close review and a finished action give it back.
  let trigger = null;
  const base = $derived(ui.project ? hubPath(ui.project) : '');
  const role = $derived(need('GET', base || '/projects/selected/skills-hub'));
  const choices = $derived(profileOptions(profiles));
  const rows = $derived(catalogueMatches(data?.catalogue, query));
  const disabled = $derived(ui.busy || !!role);
  const tabs = [
    {id: 'catalogue', label: 'Catalogue'}, {id: 'installed', label: 'Pinned skills'},
    {id: 'proposals', label: 'Improvements'}
  ];

  async function read(path, reset = false) {
    const id = ++token;
    if (reset) { data = null; profiles = null; profile = ''; closeReview(); errors = {}; }
    readError = null;
    if (!path || role) return;
    try {
      const [result, available] = await Promise.all([api(path), api(`${projectPath(ui.project)}/profiles`)]);
      if (token !== id || path !== base) return;
      data = result;
      profiles = available.profiles;
      if (!profileOptions(profiles).some(row => row.value === profile)) profile = profileOptions(profiles)[0]?.value ?? '';
    } catch (e) { if (token === id && path === base) readError = e; }
  }
  $effect(() => {
    const path = base; role;
    untrack(() => read(path, true));
    return () => { token++; reviewToken++; };
  });

  async function write(key, fn, message) {
    const path = base, reviewed = review?.key === key;
    errors[key] = '';
    const ok = await submit(fn, message, 'Skills Hub');
    if (path !== base) return;
    if (!ok) errors[key] = takeFailure();
    else { closeReview(); if (reviewed) returnFocus(trigger, `#hub-${tab}`); await read(path); }
    return ok;
  }
  function closeReview() { reviewToken++; review = null; approveWarnings = false; }
  function dismissReview() { closeReview(); returnFocus(trigger, `#hub-${tab}`); }
  async function preview(key, name, path, payload, commit, label, event) {
    closeReview();
    trigger = opener(event);
    const id = reviewToken;
    errors[key] = '';
    const selected = profile;
    try {
      const scan = await post(path, payload);
      if (id === reviewToken && profile === selected) { review = {key, name, scan, payload, commit, label, profile: selected}; revealEditor('hub-review', ['#hub-review-h']); }
    } catch (e) { if (id === reviewToken) errors[key] = e.message; }
  }
  const apply = () => {
    const item = review;
    if (item.profile !== profile || hasBlocked(item.scan) || (item.scan.findings.length && !approveWarnings)) return;
    return write(item.key, () => post(item.commit, {
      ...item.payload, review: item.scan.review, approve_warnings: approveWarnings,
      ...(item.payload.action === 'preview' ? {action: 'approve'} : {}),
    }), `${item.label}: ${item.name}.`);
  };
  async function addSource(e) {
    e.preventDefault();
    if (disabled) return;
    if (kind === 'git' && /^https?:\/\/[^/?#]*@/i.test(location.trim())) {
      location = ''; errors.source = 'Enter a Git URL without a user name or password.'; return;
    }
    const ok = await write('source', () => post(`${base}/sources`, {kind, location: location.trim()}), 'Source added. Refresh it to load skills.');
    if (ok) location = '';
  }
  const cataloguePath = entry => `${base}/catalogue/${enc(entry.id)}`;
  const installedPath = skill => `${base}/installed/${enc(skill.id)}`;
  const proposalPath = proposal => `${base}/proposals/${enc(proposal.id)}`;
  const sourcePath = source => `${base}/sources/${enc(source.id)}`;
  const sourceLabel = id => data?.sources?.find(s => s.id === id)?.location ?? 'Source no longer registered';
  const skillName = id => data?.installed?.find(s => s.id === id)?.name ?? 'Uninstalled skill';
</script>

<div class="stack" data-skills-hub>
  <section class="panel" aria-labelledby="skill-hub-h">
    <header>
      <span class="cluster"><h2 id="skill-hub-h">Skills Hub</h2><InfoNote topic="Skills Hub">Preview and pin SKILL.md text. The controller does not copy or execute scripts from a source.</InfoNote></span>
      <button class="btn small" onclick={() => read(base)} disabled={!base || !!role}>Refresh hub</button>
    </header>
    <div class="body">
      {#if !base}<div class="empty left"><h3>No project selected</h3><p>Open a project to use its catalogue and profile grants.</p></div>
      {:else if role}<p class="note warn" role="status" data-role-reason>{needText(role)}</p>
      {:else if readError}<p class="note {readError.status === 404 ? 'warn' : 'bad'}" role={readError.status === 404 ? 'status' : 'alert'}>{readError.status === 404 ? 'This controller has no Skills Hub endpoint. ' : ''}{readError.message}</p>
      {:else if !data}<p class="hint">Loading skills...</p>
      {:else}
        <Combo label="Skill profile" options={choices} bind:value={profile} onchange={closeReview} empty="No active profiles." />
        <details class="disclosure">
          <summary>Catalogue sources ({data.sources.length})</summary>
          <div class="dbody stack tight">
            <form class="form narrow" onsubmit={addSource}>
              <div class="split">
                <label class="field"><span>Source type</span><select bind:value={kind}><option value="local">Local directory</option><option value="git">Git URL</option></select></label>
                <label class="field"><span>{kind === 'local' ? 'Absolute path on the controller' : 'Git repository URL'}</span><input bind:value={location} aria-invalid={errors.source ? true : undefined} aria-describedby={errors.source ? "hub-source-error" : undefined} required spellcheck="false"></label>
              </div>
              <div><button class="btn" disabled={disabled || !location.trim()}>Add source</button></div>
            </form>
            {#if errors.source}<p id="hub-source-error" data-source-error data-row-error class="note bad" role="alert">{errors.source}</p>{/if}
            {#if !data.sources.length}<p class="hint">No catalogue sources. Add a directory or Git repository that contains SKILL.md files.</p>{/if}
            <ul class="plain stack tight">
              {#each data.sources as source (source.id)}
                <li class="item-card wrap-any">
                  <b>{redactText(source.location)}</b><span class="hint"> · {source.kind}</span>
                  <div class="cluster row-acts">
                    <button class="btn small" {disabled} onclick={() => write(source.id, () => post(`${sourcePath(source)}/refresh`, {}, 120000), result => `Loaded ${result.entries} entries${result.skipped ? `; skipped ${result.skipped} invalid files` : ''}${result.bounded ? '; reached the search limit' : ''}.`)}>Refresh source</button>
                    <ConfirmButton small label="Remove source" confirmLabel="Confirm source removal" {disabled} onconfirm={() => write(source.id, () => del(sourcePath(source)), 'Source removed. Pinned skills are unchanged.')} />
                  </div>
                  {#if errors[source.id]}<p data-row-error class="note bad" role="alert">{errors[source.id]}</p>{/if}
                </li>
              {/each}
            </ul>
          </div>
        </details>
      {/if}
    </div>
  </section>

  {#if data && !role && !readError}
    <div class="toolbar"><Tabs {tabs} bind:value={tab} label="Hub views" idPrefix="hub" onchange={closeReview} /></div>
    <div id="hub-panel" role="tabpanel" aria-labelledby="hub-{tab}" class="stack">
      {#if review}
        <section class="panel" id="hub-review" aria-labelledby="hub-review-h" data-skill-review>
          <header><h2 id="hub-review-h" class="wrap-any" tabindex="-1">Review {review.name}</h2><button class="btn small" onclick={dismissReview}>Close review</button></header>
          <div class="body">
            <p class="hint wrap-any">Content hash: <code>{review.scan.version}</code></p>
            {#if review.scan.findings.length}
              <ul class="plain stack tight" aria-label="Trust findings">
                {#each review.scan.findings as finding}
                  <li class="note {finding.blocked ? 'bad' : 'warn'} wrap-any"><b>{finding.blocked ? 'Blocked' : 'Warning'} · Line {finding.line}</b> {redactText(finding.detail)}</li>
                {/each}
              </ul>
              {#if !hasBlocked(review.scan)}<label class="check"><input type="checkbox" bind:checked={approveWarnings} {disabled} /> Approve these warnings for this version</label>{/if}
            {:else}<p class="note info" role="status">No static warnings found. Review the text before you continue.</p>{/if}
            {#if review.scan.diff}<GitDiff patch={redactText(review.scan.diff)} />
            {:else}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre tabindex="0">{redactText(review.scan.content)}</pre>
            {/if}
            <div><button class="btn primary" disabled={disabled || hasBlocked(review.scan) || (!!review.scan.findings.length && !approveWarnings)} onclick={apply}>{review.label}</button></div>
            {#if errors[review.key]}<p data-row-error class="note bad" role="alert">{errors[review.key]}</p>{/if}
          </div>
        </section>
      {/if}
      {#if tab === 'catalogue'}
        <section class="panel" aria-labelledby="hub-catalogue-h">
          <header><h2 id="hub-catalogue-h">Catalogue <span class="count">{rows.length}</span></h2></header>
          <div class="body">
            <label class="field"><span>Search catalogue</span><input type="search" bind:value={query} autocomplete="off"></label>
            {#if !rows.length}<div class="empty left"><h3>{query ? 'No matching skills' : 'No catalogue skills yet'}</h3><p>{query ? 'Change your search.' : 'Refresh a catalogue source to load SKILL.md files.'}</p></div>{/if}
            <ul class="plain stack tight">
              {#each rows as entry (entry.id)}
                <li class="item-card wrap-any">
                  <div class="between"><b>{entry.name}</b><button class="btn small" disabled={disabled || !profile} onclick={e => preview(entry.id, entry.name, `${cataloguePath(entry)}/preview`, {profile_id: profile}, `${cataloguePath(entry)}/install`, 'Install pinned skill', e)}>Preview skill</button></div>
                  <p>{redactText(entry.description)}</p><p class="hint">{redactText(sourceLabel(entry.source_id))}</p>
                  {#if errors[entry.id] && review?.key !== entry.id}<p data-row-error class="note bad" role="alert">{errors[entry.id]}</p>{/if}
                </li>
              {/each}
            </ul>
          </div>
        </section>
      {:else if tab === 'installed'}
        <section class="panel" aria-labelledby="hub-installed-h">
          <header><h2 id="hub-installed-h">Pinned skills</h2></header>
          <div class="body">
            {#if !data.installed.length}<div class="empty left"><h3>No pinned skills</h3><p>Preview and install a skill from the catalogue.</p></div>{/if}
            <ul class="plain stack tight">
              {#each data.installed as skill (skill.id)}
                <li class="item-card wrap-any">
                  <div class="between"><b>{skill.name}</b>{#if skill.update}<span class="badge" data-tone="info">Source version differs</span>{/if}</div>
                  <dl class="kv small-kv">
                    <dt>Pinned version</dt><dd><code>{skill.version}</code></dd>
                    <dt>Granted to</dt><dd>{skill.grants.map(id => choices.find(row => row.value === id)?.label ?? 'Archived profile').join(', ') || 'No profiles'}</dd>
                    <dt>Current version uses</dt><dd>{skill.uses} total · {skill.completed} completed · {skill.failed} failed</dd>
                  </dl>
                  <div class="cluster row-acts">
                    {#if skill.update}<button class="btn small" {disabled} onclick={e => preview(skill.id, skill.name, `${installedPath(skill)}/update-preview`, {}, `${installedPath(skill)}/update`, 'Apply pinned update', e)}>Review source version</button>{/if}
                    {#if skill.grants.includes(profile)}
                      <ConfirmButton small label="Revoke selected profile" confirmLabel="Confirm revoke" {disabled} onconfirm={() => write(skill.id, () => post(`${installedPath(skill)}/grant`, {profile_id: profile, granted: false}), 'Profile grant revoked.')} />
                    {:else}
                      <button class="btn small" disabled={disabled || !profile} onclick={e => preview(skill.id, skill.name, `${installedPath(skill)}/grant`, {profile_id: profile, granted: true}, `${installedPath(skill)}/grant`, 'Grant to selected profile', e)}>Review profile grant</button>
                    {/if}
                    <ConfirmButton small label="Uninstall" confirmLabel="Confirm uninstall" {disabled} onconfirm={() => write(skill.id, () => del(installedPath(skill)), 'Skill uninstalled.')} />
                  </div>
                  {#if errors[skill.id] && review?.key !== skill.id}<p data-row-error class="note bad" role="alert">{errors[skill.id]}</p>{/if}
                </li>
              {/each}
            </ul>
          </div>
        </section>
      {:else}
        <section class="panel" aria-labelledby="hub-proposals-h">
          <header><h2 id="hub-proposals-h">Skill improvements</h2></header>
          <div class="body">
            {#if !data.proposals.length}<div class="empty left"><h3>No improvement proposals</h3><p>Upkeep checks versions that a profile used. It never applies a change.</p></div>{/if}
            <ul class="plain stack tight">
              {#each data.proposals as proposal (proposal.id)}
                <li class="item-card wrap-any">
                  <div class="between"><b>{skillName(proposal.skill_id)}</b><span class="badge" data-tone={proposal.status === 'proposed' ? 'warn' : 'unknown'}>{proposal.status}</span></div>
                  <p>{redactText(proposal.reason)}</p>
                  {#if proposal.status === 'proposed'}
                    <div class="cluster row-acts">
                      <button class="btn small" {disabled} onclick={e => preview(proposal.id, skillName(proposal.skill_id), proposalPath(proposal), {action: 'preview'}, proposalPath(proposal), 'Approve improvement', e)}>Review improvement</button>
                      <ConfirmButton small label="Reject improvement" confirmLabel="Confirm reject" {disabled} onconfirm={() => write(proposal.id, () => post(proposalPath(proposal), {action: 'reject'}), 'Improvement rejected.')} />
                    </div>
                  {/if}
                  {#if errors[proposal.id] && review?.key !== proposal.id}<p data-row-error class="note bad" role="alert">{errors[proposal.id]}</p>{/if}
                </li>
              {/each}
            </ul>
            {#if data.jobs?.length}
              <details class="disclosure"><summary>Upkeep jobs</summary><div class="dbody"><ul class="plain stack tight">
                {#each data.jobs as job (job.id)}<li class="wrap-any">{skillName(job.work.improve.skill_id)}: <b>{job.status}</b>{job.error ? ` — ${job.error}` : ''}</li>{/each}
              </ul></div></details>
            {/if}
          </div>
        </section>
      {/if}
    </div>
  {/if}
</div>
