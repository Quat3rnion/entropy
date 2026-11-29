<script>
  import {onMount} from 'svelte';
  import Tabs from './Tabs.svelte';
  import {ui, cards, submit} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {planChecklist, todoState, PLAN_STATUS, PLAN_NEXT, reviewState, shortId, relTime, clock} from '../lib/format.js';

  let tab = $state('plans'), q = $state(''), data = $state({notes: null, todos: null, plans: null}), errors = $state([]);
  let found = $state(null), planArtifacts = $state({}), cardOwner = $state(''), cardArtifacts = $state(null);
  let selPlan = $state(''), editing = $state(false), draftMd = $state('');
  let reviewer = $state(localStorage.getItem('entropy.reviewer') ?? ''), rationale = $state('');
  let nTitle = $state(''), nBody = $state(''), editNote = $state(null);
  let tText = $state(''), tPlan = $state(''), tDeps = $state([]);
  let pTitle = $state('Untitled plan'), pMd = $state('## Steps\n- [ ] First step\n'), showNewPlan = $state(false);
  const now = () => new Date().toISOString();
  const P = () => enc(ui.project);

  async function load() {
    if (!ui.project) return;
    const project = ui.project, errs = [];
    const get = async (k, path) => { try { return await api(path); } catch (e) { errs.push(`${k}: ${e.message}`); return null; } };
    const [notes, todos, plans] = await Promise.all([
      get('notes', `/knowledge/notes?project=${P()}`), get('todos', `/knowledge/todos?project=${P()}`), get('plans', `/knowledge/plans?project=${P()}`)]);
    if (project !== ui.project) return;
    data = {notes, todos, plans}; errors = errs;
    if (plans) {
      const out = {};
      await Promise.all(plans.map(async p => { try { out[p.id] = await api(`/knowledge/artifacts?project=${P()}&kind=plan&owner=${enc(p.id)}`); } catch (e) { out[p.id] = null; } }));
      if (project === ui.project) planArtifacts = out;
    }
  }
  async function search() {
    const text = q.trim();
    if (!text || !ui.project) { found = null; return; }
    try { found = await api(`/knowledge/search?project=${P()}&q=${enc(text)}`); }
    catch (e) { found = null; errors = [`search: ${e.message}`]; }
  }
  let timer;
  $effect(() => { q; clearTimeout(timer); timer = setTimeout(search, 250); return () => clearTimeout(timer); });
  $effect(() => { ui.project; load(); });
  onMount(() => { const t = setInterval(() => !document.hidden && !ui.busy && load(), 5000); return () => clearInterval(t); });

  const notes = $derived(found ? found.notes : data.notes);
  const todos = $derived(found ? found.todos : data.todos);
  const plans = $derived(found ? found.plans : data.plans);
  const plan = $derived((data.plans ?? []).find(p => p.id === selPlan));
  const planTodos = $derived(plan ? (data.todos ?? []).filter(t => t.plan_id === plan.id) : []);
  const progress = $derived(plan ? planChecklist(plan.markdown) : null);
  const rs = $derived(plan ? reviewState(plan) : null);
  const next = $derived(plan ? PLAN_NEXT[plan.status] ?? [] : []);
  const needReview = $derived(!reviewer.trim() || !rationale.trim());
  const planName = id => (data.plans ?? []).find(p => p.id === id)?.title ?? shortId(id);
  const tabs = $derived([{id: 'notes', label: 'Notes', count: notes?.length}, {id: 'todos', label: 'Todos', count: todos?.length},
    {id: 'plans', label: 'Plans', count: plans?.length}, {id: 'artifacts', label: 'Artifacts'}]);

  const run = (fn, msg) => submit(async () => { await fn(); await load(); if (found) await search(); }, msg);
  const saveNote = () => run(async () => {
    const base = editNote ?? {id: '', project_id: ui.project, source: 'human', chat_ref: null, revision: '', created_at: now()};
    await post(`/knowledge/notes${editNote ? `?expected=${enc(editNote.revision)}` : ''}`, {...base, title: nTitle.trim(), body: nBody, updated_at: now()});
    editNote = null; nTitle = nBody = '';
  }, 'Note saved.');
  const saveTodo = () => run(async () => {
    await post('/knowledge/todos', {id: '', project_id: ui.project, text: tText.trim(), done: false, plan_id: tPlan || null,
      dependencies: tPlan ? tDeps : [], created_at: now(), updated_at: now()});
    tText = ''; tDeps = [];
  }, 'Todo added.');
  const toggleTodo = t => run(() => post('/knowledge/todos', {...t, done: !t.done}), t.done ? 'Todo reopened.' : 'Todo completed.');
  const createPlan = () => run(async () => {
    const p = await post('/knowledge/plans', {project_id: ui.project, title: pTitle.trim(), markdown: pMd});
    selPlan = p.id; showNewPlan = false;
  }, 'Plan created.');
  const review = status => run(async () => {
    localStorage.setItem('entropy.reviewer', reviewer.trim());
    const body = {status};
    if (status === 'approved' || status === 'changes_requested') Object.assign(body, {reviewer: reviewer.trim(), rationale: rationale.trim(), revision: plan.revision});
    await post(`/knowledge/plans/${enc(plan.id)}/review`, body);
    rationale = '';
  }, `Plan moved to ${PLAN_STATUS[status] ?? status}.`);
  const savePlan = () => run(async () => { await post(`/knowledge/plans/${enc(plan.id)}/edit`, {markdown: draftMd, revision: plan.revision}); editing = false; }, 'Plan saved. Review was cleared.');
  const LOCKED = new Set(['approved', 'in_progress', 'verified']);
  async function loadCardArtifacts() {
    cardArtifacts = null;
    if (!cardOwner) return;
    try { cardArtifacts = await api(`/knowledge/artifacts?project=${P()}&kind=card&owner=${enc(cardOwner)}`); } catch (e) { errors = [`artifacts: ${e.message}`]; }
  }
</script>

{#if !ui.project}<div class="empty"><h2>No project open</h2><p>Notes, todos, plans and artifacts are scoped to a project.</p></div>
{:else}
<section class="pad knowledge">
  <div class="kbar">
    <label class="search"><span class="sr">Search project knowledge</span><input type="search" bind:value={q} placeholder="Search notes, todos and plans in this project" autocomplete="off"></label>
    {#if found}<span class="muted small-t">Matches: {found.notes.length} notes, {found.todos.length} todos, {found.plans.length} plans</span>{/if}
  </div>
  {#if errors.length}<p class="alert" role="alert">{errors.join(' | ')}</p>{/if}
  <Tabs {tabs} bind:value={tab} label="Knowledge sections" idPrefix="kn" />
  <div id="kn-panel" role="tabpanel" aria-labelledby="kn-{tab}" tabindex="-1">

  {#if tab === 'notes'}
    <div class="two-col">
      <div>
        {#if !notes}<p class="hint">Loading notes...</p>{:else if !notes.length}<div class="empty small"><h3>No notes</h3><p>{found ? 'No notes match the search.' : 'Add a note on the right.'}</p></div>{/if}
        {#each notes ?? [] as n (n.id)}
          <article class="item-card">
            <header class="between"><b>{n.title}</b><span class="faint small-t">{n.source} | {relTime(n.updated_at)} | rev {shortId(n.revision)}</span></header>
            <p class="pre-wrap">{n.body}</p>
            <button class="btn small" onclick={() => { editNote = n; nTitle = n.title; nBody = n.body; }}>Edit</button>
          </article>
        {/each}
      </div>
      <form class="form" onsubmit={e => { e.preventDefault(); saveNote(); }}>
        <h3>{editNote ? 'Edit note' : 'New note'}</h3>
        <label class="field"><span>Title</span><input required bind:value={nTitle}></label>
        <label class="field"><span>Body</span><textarea rows="5" bind:value={nBody}></textarea></label>
        <div class="actions"><button class="btn primary" disabled={ui.busy || !nTitle.trim()}>Save note</button>
          {#if editNote}<button type="button" class="btn" onclick={() => { editNote = null; nTitle = nBody = ''; }}>Cancel edit</button>{/if}</div>
        {#if editNote}<p class="hint">Saving checks revision <code>{shortId(editNote.revision)}</code>. A conflict means someone else changed the note.</p>{/if}
      </form>
    </div>

  {:else if tab === 'todos'}
    <div class="two-col">
      <div>
        {#if !todos}<p class="hint">Loading todos...</p>{:else if !todos.length}<div class="empty small"><h3>No todos</h3></div>{/if}
        {#each todos ?? [] as t (t.id)}
          {@const st = todoState(t, data.todos ?? [])}
          <article class="item-card todo" data-state={st.state}>
            <label class="check"><input type="checkbox" checked={t.done} disabled={ui.busy || st.state === 'blocked'} onchange={() => toggleTodo(t)}
              aria-describedby="todo-{t.id}"><span class:struck={t.done}>{t.text}</span></label>
            <div class="sub" id="todo-{t.id}">
              <code class="state {st.state}">{st.state}</code>
              {#if t.plan_id}plan {planName(t.plan_id)}{:else}standalone{/if}
              {#if st.waiting.length} | waiting on {st.waiting.map(w => w.text ?? shortId(w.id) + ' (' + w.why + ')').join(', ')}{/if}
            </div>
          </article>
        {/each}
      </div>
      <form class="form" onsubmit={e => { e.preventDefault(); saveTodo(); }}>
        <h3>New todo</h3>
        <label class="field"><span>Text</span><input required bind:value={tText}></label>
        <label class="field"><span>Plan</span><select bind:value={tPlan} onchange={() => (tDeps = [])}><option value="">Standalone (no dependencies)</option>
          {#each data.plans ?? [] as p (p.id)}<option value={p.id}>{p.title}</option>{/each}</select></label>
        {#if tPlan}
          <fieldset class="field"><legend>Depends on</legend>
            {#each (data.todos ?? []).filter(t => t.plan_id === tPlan) as t (t.id)}
              <label class="check"><input type="checkbox" value={t.id} bind:group={tDeps}> {t.text}</label>
            {:else}<p class="hint">No other todos in this plan yet.</p>{/each}
          </fieldset>
        {/if}
        <button class="btn primary" disabled={ui.busy || !tText.trim()}>Add todo</button>
      </form>
    </div>

  {:else if tab === 'plans'}
    <div class="two-col plans">
      <div>
        <div class="between"><h3>Plans</h3><button class="btn small" onclick={() => (showNewPlan = !showNewPlan)} aria-expanded={showNewPlan}>New plan</button></div>
        {#if showNewPlan}
          <form class="form" onsubmit={e => { e.preventDefault(); createPlan(); }}>
            <label class="field"><span>Title</span><input required bind:value={pTitle}></label>
            <label class="field"><span>Markdown. Progress counts items under a "## Steps" heading.</span><textarea rows="6" bind:value={pMd}></textarea></label>
            <button class="btn primary" disabled={ui.busy || !pTitle.trim()}>Create plan</button>
          </form>
        {/if}
        {#if !plans}<p class="hint">Loading plans...</p>{:else if !plans.length}<div class="empty small"><h3>No plans</h3><p>{found ? 'No plans match the search.' : 'Create a plan, then propose it for review.'}</p></div>{/if}
        {#each plans ?? [] as p (p.id)}
          {@const pr = planChecklist(p.markdown)}
          <button class="row" aria-pressed={selPlan === p.id} onclick={() => { selPlan = p.id; editing = false; }}>
            <span class="grow"><span class="title ellipsis block">{p.title}</span>
              <span class="sub faint">rev {shortId(p.revision)} | {pr.total ? `${pr.done}/${pr.total} steps` : 'no steps'}{p.reviewed_revision && p.reviewed_revision !== p.revision ? ' | edited after review' : ''}</span></span>
            <span class="pill" data-plan={p.status}>{PLAN_STATUS[p.status] ?? p.status}</span>
          </button>
        {/each}
      </div>

      <div>
        {#if !plan}<p class="hint">Select a plan to read it and act on its review.</p>
        {:else}
          <article class="plan" aria-labelledby="plan-title">
            <header><h3 id="plan-title">{plan.title}</h3>
              <span class="pill" data-plan={plan.status}>{PLAN_STATUS[plan.status] ?? plan.status}</span></header>
            <dl class="kv">
              <dt>Current revision</dt><dd><code>{shortId(plan.revision)}</code> <span class="faint">{plan.revision}</span></dd>
              <dt>Reviewed revision</dt>
              <dd>{#if !rs.reviewed}<span class="muted">Not reviewed</span>
                {:else}<code>{shortId(plan.reviewed_revision)}</code> {#if rs.stale}<b class="warn-t">Stale: the plan changed after this review</b>{:else}<span class="ok-t">matches the current revision</span>{/if}{/if}</dd>
              <dt>Reviewer</dt><dd>{plan.reviewer ?? 'none'}</dd>
              <dt>Rationale</dt><dd class="pre-wrap">{plan.rationale ?? 'none'}</dd>
              <dt>Updated</dt><dd><time datetime={plan.updated_at} title={clock(plan.updated_at)}>{relTime(plan.updated_at)}</time></dd>
            </dl>

            {#if progress.total}
              <div class="progress" role="progressbar" aria-valuemin="0" aria-valuemax={progress.total} aria-valuenow={progress.done} aria-label="Plan checklist progress">
                <span style="width:{(progress.done / progress.total) * 100}%"></span></div>
              <p class="muted">{progress.done} of {progress.total} steps done (from the "## Steps" checklist)</p>
              <ul class="plain steps">{#each progress.items as it, i (i)}<li><span class="box" aria-hidden="true">{it.done ? 'x' : ' '}</span><span class="sr">{it.done ? 'done' : 'open'}:</span> {it.text}</li>{/each}</ul>
            {:else}<p class="hint">No checklist progress: add a "## Steps" heading with "- [ ]" items.</p>{/if}

            {#if editing}
              <label class="field"><span>Markdown</span><textarea rows="10" bind:value={draftMd}></textarea></label>
              <div class="actions"><button class="btn primary" disabled={ui.busy} onclick={savePlan}>Save plan</button><button class="btn" onclick={() => (editing = false)}>Cancel</button></div>
              <p class="hint">Saving a changed plan returns it to draft and clears the review.</p>
            {:else}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre class="md" tabindex="0" aria-label="Plan markdown">{plan.markdown}</pre>
              <button class="btn small" disabled={LOCKED.has(plan.status)} title={LOCKED.has(plan.status) ? 'Approved plans cannot be edited' : ''} onclick={() => { draftMd = plan.markdown; editing = true; }}>Edit markdown</button>
            {/if}

            <h4>Review</h4>
            {#if next.length}
              {#if next.includes('approved') || next.includes('changes_requested')}
                <div class="split">
                  <label class="field"><span>Reviewer</span><input bind:value={reviewer} autocomplete="off"></label>
                  <label class="field"><span>Reviewing revision</span><input readonly value={plan.revision} aria-readonly="true"></label>
                </div>
                <label class="field"><span>Rationale (required to approve or request changes)</span><textarea rows="3" bind:value={rationale}></textarea></label>
              {/if}
              <div class="actions">
                {#each next as s (s)}
                  {#if s === 'proposed'}<button class="btn primary" disabled={ui.busy} onclick={() => review('proposed')}>Propose for review</button>
                  {:else if s === 'approved'}<button class="btn primary" disabled={ui.busy || needReview} onclick={() => review('approved')}>Approve revision</button>
                  {:else if s === 'changes_requested'}<button class="btn" disabled={ui.busy || needReview} onclick={() => review('changes_requested')}>Request changes</button>
                  {:else if s === 'in_progress'}<button class="btn primary" disabled={ui.busy} onclick={() => review('in_progress')}>Start work</button>
                  {:else if s === 'verified'}<button class="btn primary" disabled={ui.busy} onclick={() => review('verified')}>Mark verified</button>{/if}
                {/each}
              </div>
              {#if next.includes('approved') && needReview}<p class="hint">Enter a reviewer and a rationale to enable approval or change requests.</p>{/if}
            {:else}<p class="hint">No further review action. This plan is verified.</p>{/if}

            <h4>Review history</h4>
            {#if planArtifacts[plan.id] === undefined}<p class="hint">Loading...</p>
            {:else if planArtifacts[plan.id] === null}<p class="hint err">Review history unavailable.</p>
            {:else if !planArtifacts[plan.id].length}<p class="hint">No recorded review decisions.</p>
            {:else}<ul class="plain">{#each planArtifacts[plan.id] as a (a.id)}<li class="art"><b>{a.summary.split('\n')[0]}</b> <code class="faint">rev {shortId(a.reference)}</code><br><span class="muted pre-wrap">{a.summary.split('\n').slice(1).join('\n')}</span></li>{/each}</ul>{/if}

            <h4>Todos in this plan ({planTodos.length})</h4>
            {#each planTodos as t (t.id)}{@const st = todoState(t, data.todos ?? [])}
              <p class="sub"><code class="state {st.state}">{st.state}</code> {t.text}</p>
            {:else}<p class="hint">No todos linked to this plan.</p>{/each}
          </article>
        {/if}
      </div>
    </div>

  {:else}
    <h3>Plan review artifacts</h3>
    {#each data.plans ?? [] as p (p.id)}
      <div class="item-card"><b>{p.title}</b>
        {#each planArtifacts[p.id] ?? [] as a (a.id)}<p class="art"><b>{a.kind}</b> <code class="faint">rev {shortId(a.reference)}</code> {a.summary.split('\n')[0]}</p>{:else}<p class="hint">No artifacts.</p>{/each}</div>
    {:else}<p class="hint">No plans, so no plan artifacts.</p>{/each}
    <h3>Card artifacts</h3>
    <label class="field narrow"><span>Card</span><select bind:value={cardOwner} onchange={loadCardArtifacts}><option value="">Choose a card</option>
      {#each cards() as c (c.id)}<option value={c.id}>{c.title}</option>{/each}</select></label>
    {#if cardOwner && !cardArtifacts}<p class="hint">Loading...</p>
    {:else if cardArtifacts && !cardArtifacts.length}<p class="hint">No artifacts for this card.</p>
    {:else}{#each cardArtifacts ?? [] as a (a.id)}<p class="art"><b>{a.kind}</b> <code class="faint">{a.reference}</code> {a.summary}</p>{/each}{/if}
  {/if}
  </div>
</section>
{/if}
