<script>
  // Schedules: recurring runs of a card or a prompt (GET /api/schedules?project=, POST /api/schedules, POST /:id/run, POST /:id/enable, DELETE /:id, POST /api/schedules/run-due).
  // The project comes from the loaded project list and the card from that project's loaded cards; nothing is typed as an id. "Run now" EXECUTES the schedule: a card is
  // readied and dispatched, a prompt is sent to orchestrator chat. The controller answers {ok, detail}, and this panel shows that answer as it is. Agents can create
  // schedules too (the `schedule` tool); they appear in this list, but the controller records no creator, so the list cannot say who made one.
  import {onMount} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Markdown from './Markdown.svelte';
  import {ui, submit, isBusy, need, projectRows, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('POST', '/schedules'));
  import {api, post, del, enc, outcomeUnknown} from '../lib/api.js';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {profileOptions, profilesPath} from '../lib/profiles.js';
  import {localAndUtc, nextDaily, intervalExample} from '../lib/scheduleTime.js';
  import {intervalSeconds, kindProblem} from '../lib/settings.js';
  import {projectOptions, cardOptions, relTime, clock, shortId, redactText} from '../lib/format.js';
  import {UNITS, blankSchedule, scheduleProblem, schedulePayload, frequentWarning, kindText, normaliseKind, sortSchedules, targetOf, runResult, runsSummary, waitingReason} from '../lib/settings.js';

  let project = $state(ui.project), list = $state(null), err = $state(''), cards = $state(null), cardsErr = $state(''), f = $state({...blankSchedule(), project: ui.project}), showForm = $state(false), actionErr = $state('');
  let results = $state({}), dueRuns = $state(null);
  let profiles = $state(null), profileError = $state(''), profile = $state('');
  const profileChoices = $derived(profileOptions(profiles));
  const uid = Math.random().toString(36).slice(2, 7);
  let token = 0, ctoken = 0;
  const rows = $derived(projectRows().rows);
  const rowsSorted = $derived(sortSchedules(list));
  const problem = $derived(scheduleProblem(f));
  const warn = $derived(frequentWarning(f));
  const preview = $derived(showForm && f.type === 'daily' ? nextDaily(f.time, ui.now) : '');
  const example = $derived(showForm && f.type === 'interval' && !kindProblem(f) ? intervalExample(intervalSeconds(f), Date.now()) : '');
  const missing = $derived(err && /\(404\)/.test(err));
  const cardTitle = id => (cards ?? []).find(c => c.id === id)?.title;
  const cardHref = (pid, id) => `?project=${enc(pid)}&view=board#card-${enc(id)}`;
  const name = s => { const t = targetOf(s); return t?.type === 'prompt' ? 'prompt' : (cardTitle(t?.id) ?? 'card not in the loaded list'); };
  const short = s => { const t = targetOf(s); return t?.type === 'prompt' ? 'prompt' : (cardTitle(t?.id) ?? shortId(t?.id ?? s.id)); };

  // A quiet read keeps the rows on screen until the answer comes.
  async function load(quiet = false) {
    const my = ++token; if (quiet !== true) list = null; err = ''; if (!project) return;
    try { const r = await api(`/schedules?project=${enc(project)}`); if (my === token) list = r; } catch (e) { if (my === token) err = e.message; }
  }
  async function loadCards(pid) {
    const my = ++ctoken; cards = null; cardsErr = ''; if (!pid) return;
    try { const r = await api(`/projects/${enc(pid)}/cards`); if (my === ctoken) cards = r; } catch (e) { if (my === ctoken) cardsErr = e.message; }
  }
  // 3.09: the effect also runs when the panel mounts, so it is the only first read (an onMount read doubled it).
  $effect(() => { project; load(); });
  $effect(() => { loadCards(project); });
  $effect(() => {
    const pid = project;
    profiles = null; profileError = ''; profile = '';
    if (!pid) return;
    let active = true;
    api(profilesPath(pid)).then(r => { if (active) profiles = r.profiles; })
      .catch(e => { if (active) profileError = e.status === 404 ? 'This controller does not have profiles.' : e.message; });
    return () => { active = false; };
  });
  // The form's project follows the list's project until the operator changes it there.
  $effect(() => { f.project = project; f.card = ''; });

  async function run(fn, msg, target) { actionErr = ''; const ok = await submit(fn, msg, target); if (!ok) actionErr = ui.failure; else await load(); return ok; }
  const create = async () => { if (problem) return; const ok = await run(() => post('/schedules', {...schedulePayload(f), ...(f.target === 'prompt' && profile ? {profile_id: profile} : {})}), 'Schedule created.', f.target === 'prompt' ? 'prompt schedule' : (cardTitle(f.card) ?? 'schedule')); if (ok) { showForm = false; f = {...blankSchedule(), project}; profile = ''; } };
  // The answer is the run itself. It is kept per schedule and shown under it, ok or not; a failed run is not an error of this page.
  const waitingText = reason => `Waiting: ${redactText(reason).slice(0, 240)}, will retry`;
  const dueSummary = ({n, ok, failed, waiting}) => n ? `${n} due ${n === 1 ? 'schedule' : 'schedules'}: ${ok} ok, ${failed} failed${waiting ? `, ${waiting} waiting` : ''}.` : 'No schedule was due.';
  // The answer comes when the run ends, and a model turn can take minutes. The wait is long and holds only the key of this schedule, so the rest of
  // the panel stays usable. An answer that does not come is not a failure: the panel reads the list again and never sends the run again.
  const LONG = 600000, DUE = 'schedules:due', runKey = id => `schedule:${id}`;
  async function longRun(key, label, path, target, msg, onanswer, onunknown) {
    if (isBusy(key)) return;
    actionErr = '';
    let failed = null;
    await submit(async () => {
      try { const r = await post(path, {}, LONG); onanswer(r); return r; }
      catch (e) { failed = e; throw e; }
    }, msg, target, {key, label});
    if (outcomeUnknown(failed)) onunknown(); else if (failed) actionErr = failed.message;
    await load(true);
  }
  // Follow the list while an outcome is not known: the controller sets the last run when the run ends.
  const recorded = s => (s.last_at ?? '') !== results[s.id]?.since;
  const waiting = $derived((list ?? []).some(s => results[s.id]?.unknown && !recorded(s)));
  $effect(() => { if (!waiting) return; const t = setInterval(() => { if (!document.hidden) load(true); }, 5000); return () => clearInterval(t); });
  const runNow = s => longRun(runKey(s.id), `Running the schedule for ${short(s)}`, `/schedules/${enc(s.id)}/run`, short(s), r => { const reason = waitingReason(r); return reason !== null ? waitingText(reason) : (runResult(r).known ? (r.ok ? (targetOf(s)?.type === 'card' ? 'Card dispatched.' : 'Schedule ran.') : 'Schedule ran and failed. See the result under it.') : 'The controller accepted the request but returned no run result.'); },
    r => { results[s.id] = {at: Date.now(), res: runResult(r), raw: r}; }, () => { results[s.id] = {unknown: true, since: s.last_at ?? ''}; });
  const runDue = () => { dueRuns = null; return longRun(DUE, 'Running due schedules', '/schedules/run-due', 'due schedules', r => dueSummary(runsSummary(r)),
    r => { dueRuns = {at: Date.now(), runs: Array.isArray(r) ? r : []}; for (const x of dueRuns.runs) results[x.schedule_id] = {at: Date.now(), res: runResult(x), raw: x}; }, () => { dueRuns = {unknown: true, runs: []}; }); };
  const enable = (s, on) => run(() => post(`/schedules/${enc(s.id)}/enable`, {enabled: on}), on ? 'Schedule enabled.' : 'Schedule disabled.', short(s));
  const scheduleDraft = {scope: 'view', label: 'new schedule',
    dirty: () => { const blank = blankSchedule(); return showForm && (!!profile || Object.keys(blank).some(k => k !== 'project' && f[k] !== blank[k])); },
    discard: () => { showForm = false; f = {...blankSchedule(), project}; profile = ''; }};
  let lastUiProject = ui.project;
  $effect(() => {
    const next = ui.project;
    if (next && next !== lastUiProject) {
      lastUiProject = next;
      if (next !== project && (!scheduleDraft.dirty() || allowDiscard(scheduleDraft))) {
        project = next;
      }
    }
  });
  function toggleForm() {
    if (showForm) { if (!allowDiscard(scheduleDraft)) return; scheduleDraft.discard(); }
    else showForm = true;
  }
  onMount(() => registerDraft(scheduleDraft));
  const remove = s => run(() => del(`/schedules/${enc(s.id)}`), 'Schedule deleted.', short(s));
</script>

<div class="stack">
  <section class="panel" aria-labelledby="sc-h">
    <header><h2 id="sc-h">Schedules {#if list}<span class="count" data-count>{list.length}</span>{/if}</h2>
      <div class="cluster"><button class="btn small" onclick={() => load()}>Refresh</button><button class="btn small primary" aria-expanded={showForm} aria-controls="sc-form" disabled={!project || !!adminNeed} onclick={toggleForm}>{showForm ? 'Close form' : 'Add schedule'}</button><RoleNeed need={adminNeed} what="Add schedule" /></div></header>
    <div class="body">
      <p class="hint">A schedule runs a <b>card</b> (the controller readies it and dispatches it) or sends a <b>prompt</b> to orchestrator chat, <b>daily</b> at a time of day in UTC or at a fixed <b>interval</b>. Times are UTC. <b>Run now</b> really runs it and shows what the controller answered; <b>Disable</b> keeps the schedule but stops it from coming due. Agents can create schedules with their <code>schedule</code> tool, and those are listed here too. The controller does not record who created one.</p>
      <Combo label="Project" bind:value={project} options={projectOptions(rows)} loading={ui.projects === null && !ui.projectsError} error={ui.projectsError && !rows.length ? ui.projectsError : ''} empty="The controller has no projects." placeholder="Search projects" />
      <div class="cluster due-row"><ConfirmButton small danger={false} label="Run all due schedules" confirmLabel="Confirm: run every due schedule" disabled={ui.busy || isBusy(DUE) || !!adminNeed} onconfirm={runDue} />
        <span class="hint xs">Every project.<InfoNote topic="running due schedules" data-due-note>Runs every enabled schedule that is due now, in every project, not only the one chosen. The controller also sweeps due schedules about once a minute.</InfoNote></span></div>
      {#if isBusy(DUE)}<p class="note info" role="status" data-due-running>Still running. The controller continues, also if you leave this page.</p>{/if}
      {#if dueRuns?.unknown}<p class="note warn" role="status" data-due-unknown><b>Result not known.</b> The runs can still be active in the controller. Look at Last run of each schedule before you run them again.</p>
      {:else if dueRuns}
        <div class="note {dueRuns.runs.some(r => r.ok === false) ? 'warn' : 'ok'}" role="status" data-due-result>
          {#if !dueRuns.runs.length}<p>No schedule was due.</p>
          {:else}<p>{dueSummary(runsSummary(dueRuns.runs))}</p>
            <ul class="plain stack tight">{#each dueRuns.runs as r (r.schedule_id)}{@const reason = waitingReason(r)}<li class="xs" data-due-run={r.schedule_id}>{#if reason !== null}<code>{r.target}</code> {waitingText(reason)}{:else}<span class="badge" data-tone={r.ok ? 'ok' : 'bad'}><span class="shape" aria-hidden="true"></span>{r.ok ? (r.target?.startsWith('card:') ? 'dispatched' : 'ok') : 'failed'}</span> <code>{r.target}</code> {redactText(String(r.detail ?? '')).slice(0, 240)}{/if}</li>{/each}</ul>{/if}
        </div>
      {/if}
      {#if !project}<p class="hint">Choose a project to see its schedules.</p>
      {:else if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-sched-error>{missing ? 'This controller has no schedule endpoint (HTTP 404). ' : 'Schedules could not be read. '}{err}</p>
      {:else if !list}<p class="hint">Loading schedules...</p>
      {:else if !list.length}<div class="empty left" data-empty><h3>No schedules in {projectLabel(project)}</h3><p>Add one to run a card or a prompt on a timetable.</p></div>
      {:else}
        <ul class="plain stack tight" aria-label="Schedules of {projectLabel(project)}">
          {#each rowsSorted as s (s.id)}
            {@const k = normaliseKind(s.kind)}{@const t = targetOf(s)}{@const r = results[s.id]}
            {@const owner = profiles?.find(row => row.id === s.profile_id)}
            <li class="item-card" data-schedule={s.id} data-enabled={String(s.enabled)} data-target={t?.type ?? 'unknown'}>
              <div class="between"><b data-sched-card>{#if t?.type === 'prompt'}<span class="badge plain">prompt</span> {redactText(t.text).slice(0, 120)}{redactText(t.text).length > 120 ? '...' : ''}{:else}{name(s)}{/if}</b>
                <span class="badges"><span class="badge" data-tone={s.enabled ? 'ok' : 'warn'} data-sched-state><span class="shape" aria-hidden="true"></span>{s.enabled ? 'enabled' : 'disabled'}</span><span class="badge plain" data-sched-kind>{kindText(k)}</span></span></div>
              <dl class="kv small-kv">
                <dt>Runs</dt><dd data-sched-target>{t?.type === 'prompt' ? (s.profile_id && s.profile_id !== 'general' ? 'a prompt sent to the selected profile' : 'a prompt sent to orchestrator chat') : t?.type === 'card' ? 'a card, readied and dispatched' : 'unknown target'}</dd>
                {#if s.profile_id}<dt>Profile</dt><dd>{owner?.name ?? 'Unavailable'}{owner?.archived ? ' (archived)' : ''}</dd>{/if}
                <dt>Next</dt><dd data-next>{#if s.enabled}<time datetime={s.next_at}>{localAndUtc(s.next_at)}</time>{:else}<span class="muted">not while disabled</span>{/if}</dd>
                <dt>Last run</dt><dd data-last>{#if s.last_at}<time datetime={s.last_at}>{relTime(s.last_at, ui.now)} · {localAndUtc(s.last_at)}</time>{:else}<span class="muted">never</span>{/if}</dd>
                {#if t?.type === 'card'}<dt>Card</dt><dd><code class="faint">{shortId(t.id)}</code></dd>{/if}
              </dl>
              {#if isBusy(runKey(s.id))}<p class="note info" role="status" data-run-active><b>Still running.</b> The controller continues, also if you leave this page. The result shows here when the run ends.</p>
              {:else if r?.unknown}
                <p class="note warn" role="status" data-run-unknown>{#if recorded(s)}<b>The run ended.</b> The controller recorded it as the last run. The panel did not receive its result{t?.type === 'prompt' ? '; look for it in the chat session' : ''}.{:else}<b>Result not known.</b> The run can still be active in the controller. Wait until Last run changes before you run it again.{/if}</p>
              {:else if r}
                {@const reason = waitingReason(r.res)}
                <div class="note {reason !== null || !r.res.known ? 'warn' : r.res.ok ? 'ok' : 'bad'}" role="status" data-run-result data-run-ok={reason !== null ? 'waiting' : r.res.known ? String(r.res.ok) : 'unknown'}>
                  {#if reason !== null}<p>{waitingText(reason)}</p>
                  {:else if r.res.known}<p>{#if r.res.ok && t?.type === 'card'}<b>Dispatched.</b> <a href={cardHref(s.project_id, t.id)}>{cardTitle(t.id) ?? 'Open card'}</a>{:else}<b>{r.res.ok ? 'Run ok.' : 'Run failed.'}</b> <span class="faint xs">{r.res.target}</span>{/if} {#if r.res.at}<span class="faint xs">{clock(r.res.at)}</span>{/if}</p>
                    {#if r.res.detail}<div data-run-detail><Markdown text={r.res.detail} label="Run result" compact /></div>{:else}<p class="hint xs">The controller gave no detail.</p>{/if}
                  {:else}<p>The controller accepted the request but did not return a run result (an older controller returns the schedule record only), so nothing is claimed about whether it worked.</p>{/if}
                </div>
              {/if}
              <div class="cluster row-acts">
                <ConfirmButton small danger={false} label="Run now" confirmLabel="Confirm: run it now" disabled={ui.busy || isBusy(runKey(s.id)) || isBusy(DUE) || !!adminNeed} onconfirm={() => runNow(s)} />
                <button class="btn small" disabled={ui.busy || !!need('POST', `/schedules/${enc(s.id)}/enable`)} onclick={() => enable(s, !s.enabled)} aria-label="{s.enabled ? 'Disable' : 'Enable'} the schedule for {short(s)}">{s.enabled ? 'Disable' : 'Enable'}</button>
                <ConfirmButton small label="Delete" confirmLabel="Confirm delete" disabled={ui.busy || isBusy(runKey(s.id)) || !!adminNeed} onconfirm={() => remove(s)} />
              </div>
            </li>
          {/each}
        </ul>
      {/if}
      {#if actionErr}<p class="note bad" role="alert" data-sched-action-error>{actionErr}</p>{/if}
    </div>
  </section>

  {#if showForm}
    <section class="panel" id="sc-form" aria-labelledby="sf-h">
      <header><h2 id="sf-h">Add a schedule</h2></header>
      <form class="body form narrow" onsubmit={e => { e.preventDefault(); create(); }} aria-label="Add a schedule">
        <p class="hint xs">Project: <b>{projectLabel(project)}</b></p>
        <div class="field"><span id="tg-{uid}">Runs</span>
          <div class="seg" role="group" aria-labelledby="tg-{uid}"><button type="button" aria-pressed={f.target === 'card'} onclick={() => (f.target = 'card')}>A card</button><button type="button" aria-pressed={f.target === 'prompt'} onclick={() => (f.target = 'prompt')}>A prompt</button></div></div>
        {#if f.target === 'card'}
          <Combo label="Card to run" bind:value={f.card} options={cardOptions(cards)} loading={cards === null && !cardsErr && !!project} error={cardsErr} empty="This project has no cards." placeholder="Search cards by title" />
          <p class="hint xs"><InfoNote topic="card schedules">The controller readies the card and dispatches it when the schedule runs. It is dispatched only if the dispatch plan allows it, and the result says so.</InfoNote></p>
        {:else}
          <Combo label="Schedule profile" bind:value={profile} options={profileChoices} loading={profiles === null && !profileError}
            error={profileError} placeholder="Use General" clearable empty="No active profiles." />
          <label class="field"><span>Prompt (sent to the selected profile)</span><textarea rows="4" bind:value={f.prompt} data-sched-prompt></textarea></label>
          <p class="hint xs">A prompt cannot hold a secret: nothing here is encrypted.<InfoNote topic="prompt schedules">Sent as one chat message to the orchestrator of this project. The controller picks the model as chat does with no model chosen: the route <code>orchestrator</code>, the route of this project, then the first enabled provider with a credential and a default model. At a provider's concurrency cap the prompt is queued and runs later. A prompt cannot hold a secret: nothing here is encrypted.</InfoNote></p>
        {/if}
        <div class="field"><span id="st-{uid}">Repeat</span>
          <div class="seg" role="group" aria-labelledby="st-{uid}"><button type="button" aria-pressed={f.type === 'daily'} onclick={() => (f.type = 'daily')}>Daily at a time</button><button type="button" aria-pressed={f.type === 'interval'} onclick={() => (f.type = 'interval')}>Every interval</button></div></div>
        {#if f.type === 'daily'}
          <label class="field narrow-field"><span>Time of day (UTC)</span><input type="time" bind:value={f.time} aria-describedby={preview ? `preview-${uid}` : undefined} required></label>
          {#if preview}<p class="hint" id="preview-{uid}">Next daily time: <time datetime={preview}>{localAndUtc(preview)}</time></p>{/if}
        {:else}
          <div class="split">
            <label class="field"><span>Every</span><input type="number" min="1" step="1" bind:value={f.every} required></label>
            <label class="field"><span>Unit</span><select bind:value={f.unit}>{#each UNITS as [u] (u)}<option value={u}>{u}</option>{/each}</select></label>
          </div>
          {#if example}<p class="hint">Example first run for this interval: <time datetime={example}>{localAndUtc(example)}</time>. The interval starts when the controller creates the schedule.</p>{/if}
        {/if}
        {#if warn}<p class="hint warn-t" data-frequent>{warn}</p>{/if}
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!adminNeed}>Create schedule</button><button type="button" class="btn" onclick={toggleForm}>Cancel</button></div>
        {#if problem}<p class="hint" data-problem>Not ready: {problem}</p>{/if}
      </form>
    </section>
  {/if}
</div>
