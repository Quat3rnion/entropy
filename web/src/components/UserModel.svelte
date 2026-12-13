<script>
  import {takeFailure} from '../lib/inlineFailure.js';
  import {needText} from '../lib/auth.js';
  import {untrack} from 'svelte';
  import {api, del, enc, post, put} from '../lib/api.js';
  import {need, submit, ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';
  import {evidenceSessions, modelPath, profileOptions, projectPath, rating} from '../lib/upkeep.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';

  let profiles = $state(null), sessions = $state([]), profile = $state(''), session = $state('');
  let model = $state(null), error = $state(null), sourceError = $state(null), rowError = $state({}), loading = $state(false);
  let editing = $state(''), text = $state(''), merge = $state('');
  let confirmAuto = $state(false);
  let readToken = 0, sourceToken = 0;
  const base = $derived(ui.project && profile ? modelPath(ui.project, profile) : '');
  const role = $derived(need('GET', base || '/projects/selected/profiles/general/user-model'));
  const profileChoices = $derived(profileOptions(profiles));
  const sessionChoices = $derived(evidenceSessions(sessions, profile));
  const facts = $derived(model?.facts ?? []);
  const pending = $derived(model?.jobs?.some(job => ['queued', 'running'].includes(job.status)));
  const disabled = $derived(ui.busy || !!role);

  async function loadSources(project) {
    const token = ++sourceToken;
    profiles = null; sessions = []; sourceError = null; profile = ''; session = '';
    if (!project || role) return;
    try {
      const [data, rows] = await Promise.all([api(`${projectPath(project)}/profiles`), api(`/sessions?project=${enc(project)}`)]);
      if (token !== sourceToken || ui.project !== project) return;
      profiles = data.profiles; sessions = rows;
      profile = profileOptions(profiles)[0]?.value ?? '';
    } catch (e) { if (token === sourceToken && ui.project === project) sourceError = e; }
  }
  async function read(path, reset = false) {
    const token = ++readToken;
    if (reset) { confirmAuto = false; model = null; session = ''; editing = ''; rowError = {}; }
    error = null;
    if (!path || role) return;
    if (reset) loading = true;
    try {
      const data = await api(path);
      if (token === readToken && base === path) model = data;
    } catch (e) { if (token === readToken && base === path) error = e; }
    finally { if (token === readToken) loading = false; }
  }
  $effect(() => {
    const project = ui.project; role;
    untrack(() => loadSources(project));
    return () => { sourceToken++; };
  });
  $effect(() => {
    const path = base;
    untrack(() => read(path, true));
    return () => { readToken++; };
  });
  $effect(() => {
    const path = base;
    if (!path || !pending) return;
    const timer = setInterval(() => read(path), 4000);
    return () => clearInterval(timer);
  });

  async function write(id, fn, notice) {
    const path = base;
    rowError[id] = '';
    const ok = await submit(fn, notice, 'Operator facts');
    if (path !== base) return;
    if (!ok) rowError[id] = takeFailure();
    else { editing = ''; if (id === 'auto') confirmAuto = false; await read(path); }
  }
  const factPath = fact => `${base}/facts/${enc(fact.id)}`;
  const edit = (fact, changes) => write(fact.id, () => put(factPath(fact), changes), 'Fact updated.');
  const editFact = fact => { editing = fact.id; text = fact.text; merge = ''; };
  const mergeOptions = fact => facts.filter(row => row.id !== fact.id)
    .map(row => ({value: row.id, label: redactText(row.text), sub: row.status}));
</script>

<section class="panel" aria-labelledby="operator-facts-h" data-user-model>
  <header>
    <span class="cluster"><h2 id="operator-facts-h">Operator facts</h2><InfoNote topic="operator facts">Propose preferences from a session. Only accepted facts enter future requests for this profile.</InfoNote></span>
    <button class="btn small" onclick={() => base ? read(base) : loadSources(ui.project)} disabled={!ui.project || !!role || loading}>Refresh facts</button>
  </header>
  <div class="body">
    {#if !ui.project}<p class="hint">Open a project to inspect facts about its operator.</p>
    {:else if role}<p class="note warn" role="status" data-role-reason>{needText(role)}</p>
    {:else if sourceError}<p class="note {sourceError.status === 404 ? 'warn' : 'bad'}" role={sourceError.status === 404 ? 'status' : 'alert'}>{sourceError.message}</p>
    {:else}
      <Combo label="Fact profile" options={profileChoices} bind:value={profile} loading={!profiles} empty="No active profiles." />
      {#if error}<p class="note {error.status === 404 ? 'warn' : 'bad'}" role={error.status === 404 ? 'status' : 'alert'}>{error.status === 404 ? 'This controller has no operator facts endpoint. ' : ''}{error.message}</p>{/if}
      {#if loading}<p class="hint">Loading facts...</p>{/if}
      {#if model}
        <div class="stack tight">
          <div class="inline-form">
            <Combo label="Session for extraction" options={sessionChoices} bind:value={session} empty="No operator chat sessions in this profile." />
            <button class="btn" disabled={disabled || !session} onclick={() => write('extract', () => post(`${base}/extract`, {session_id: session}), 'Extraction queued.')}>Propose facts</button>
          </div>
          <p class="hint">Extraction sends recent operator messages to the profile's configured model. It skips turns from before a profile switch or from before this feature was available.</p>
          <p class="hint" id="facts-auto-hint">When automatic acceptance is on, new facts enter future requests for this profile without review. Existing proposals do not change.</p>
          <label class="check"><input type="checkbox" checked={model.auto_accept || confirmAuto} disabled={disabled} aria-describedby={rowError.auto ? 'facts-auto-hint facts-auto-error' : 'facts-auto-hint'}
            onchange={e => { if (model.auto_accept) { e.currentTarget.checked = true; write('auto', () => put(base, {auto_accept: false}), 'Fact acceptance setting saved.'); } else confirmAuto = e.currentTarget.checked; }} /> Automatically accept new facts for this profile</label>
          {#if confirmAuto}<div class="stack tight" data-auto-accept-confirm><p class="hint">After you turn this on, new facts are accepted immediately, without review.</p>
            <div class="cluster"><button class="btn" {disabled} onclick={() => write('auto', () => put(base, {auto_accept: true}), 'Fact acceptance setting saved.')}>Turn on automatic acceptance</button><button class="btn" {disabled} onclick={() => confirmAuto = false}>Cancel</button></div></div>{/if}
          {#if rowError.auto}<p class="note bad" role="alert" id="facts-auto-error">{rowError.auto}</p>{/if}
          {#if rowError.extract}<p data-row-error class="note bad" role="alert">{rowError.extract}</p>{/if}
          {#if model.jobs?.length}
            <details class="disclosure" open={pending}><summary>Extraction jobs</summary><div class="dbody">
              <ul class="plain stack tight">
                {#each model.jobs as job (job.id)}
                  <li class="wrap-any">{sessionChoices.find(row => row.value === job.work.extract.session_id)?.label ?? 'Recorded session'}: <b>{job.status}</b>{job.error ? ` — ${job.error}` : ''}</li>
                {/each}
              </ul>
            </div></details>
          {/if}
        </div>
        {#if !facts.length}<div class="empty left"><h3>No operator facts yet</h3><p>Choose a session and request an extraction.</p></div>
        {:else}
          <ul class="plain stack tight" aria-label="Facts">
            {#each facts as fact (fact.id)}
              <li class="item-card wrap-any" data-fact={fact.status}>
                <div class="between"><b>{redactText(fact.text)}</b><span class="badge" data-tone={fact.status === 'accepted' ? 'ok' : fact.status === 'proposed' ? 'warn' : 'unknown'}>{fact.status} · {rating(fact.confidence)} confidence</span></div>
                <details class="disclosure"><summary>Evidence ({fact.evidence.length})</summary>
                  <ul class="dbody plain stack tight">{#each fact.evidence as evidence}
                    <li><q>{redactText(evidence.quote)}</q><div class="hint">Session <code>{evidence.session_id}</code> · message {evidence.message}</div></li>
                  {/each}</ul>
                </details>
                <div class="cluster row-acts">
                  {#if fact.status !== 'accepted'}<button class="btn small primary" disabled={disabled} onclick={() => edit(fact, {status: 'accepted'})}>Accept</button>{/if}
                  {#if fact.status !== 'rejected'}<button class="btn small" disabled={disabled} onclick={() => edit(fact, {status: 'rejected'})}>Reject</button>{/if}
                  <button class="btn small" disabled={disabled} onclick={() => editFact(fact)}>Edit or merge</button>
                  <ConfirmButton small label="Delete fact" confirmLabel="Confirm delete" {disabled} onconfirm={() => write(fact.id, () => del(factPath(fact)), 'Fact deleted.')} />
                </div>
                {#if editing === fact.id}
                  <div class="form narrow">
                    <label class="field"><span>Fact text</span><textarea rows="2" maxlength="500" bind:value={text} aria-describedby={rowError[fact.id] ? `fact-error-${fact.id}` : undefined}></textarea></label>
                    <Combo label="Merge evidence from another fact" options={mergeOptions(fact)} bind:value={merge} clearable empty="No other facts in this profile." />
                    <div class="cluster">
                      {#if merge}<ConfirmButton small label="Merge and save" confirmLabel="Confirm merge" disabled={disabled || !text.trim()} onconfirm={() => edit(fact, {text, merge_id: merge})} />
                      {:else}<button class="btn small primary" disabled={disabled || !text.trim()} onclick={() => edit(fact, {text})}>Save fact</button>{/if}
                      <button class="btn small" onclick={() => (editing = '')}>Cancel</button>
                    </div>
                  </div>
                {/if}
                {#if rowError[fact.id]}<p id="fact-error-{fact.id}" data-row-error class="note bad" role="alert">{rowError[fact.id]}</p>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      {/if}
    {/if}
  </div>
</section>
