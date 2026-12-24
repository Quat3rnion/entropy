<script>
  import StateArt from './StateArt.svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {onMount, tick, untrack} from 'svelte';
  import Tabs from './Tabs.svelte';
  import Combo from './Combo.svelte';
  import Markdown from './Markdown.svelte';
  import {ui, cardChoices, submit, need} from '../lib/store.svelte.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import {api, post, enc} from '../lib/api.js';
  import {polledRead} from '../lib/poll.js';
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {openPlanList, takePlanListFocus} from '../lib/planLists.js';
  import {listDetail} from '../lib/listDetail.js';
  import {redactText, cardOptions, planOptions, noteOptions, planChecklist, todoState, PLAN_STATUS, PLAN_NEXT, reviewState, shortId, relTime, clock} from '../lib/format.js';

  let tab = $state('plans'), q = $state(''), data = $state({notes: null, todos: null, plans: null}), errors = $state([]);
  let found = $state(null), history = $state({plan: '', items: undefined}), ownerKind = $state('plan'), ownerSel = $state(''), cardArtifacts = $state(null);
  let noteSel = $state(''), selPlan = $state(''), editing = $state(false), draftMd = $state('');
  let rationale = $state(''), editRevision = $state('');
  const noteNeed = $derived(need('POST', '/knowledge/notes'));
  const reviewer = $derived(ui.auth.required ? ui.auth.principal?.name ?? '' : 'operator');
  let nTitle = $state(''), nBody = $state(''), editNote = $state(null);
  let tText = $state(''), tPlan = $state(''), tDeps = $state([]);
  const NEW_TITLE = 'Untitled plan', NEW_MD = '## Steps\n- [ ] First step\n';
  let pTitle = $state(NEW_TITLE), pMd = $state(NEW_MD), showNewPlan = $state(false), originalMd = '';
  // Each form is its own record. Row, note and Cancel changes ask with that record only; view and project
  // changes reach all of them through the registry. Typed text stays in memory, never in browser storage.
  let noteConflict = $state.raw(null), planConflict = $state.raw(null);
  const noteDraft = {scope: 'view', label: 'note',
    dirty: () => editNote ? nTitle !== editNote.title || nBody !== editNote.body : !!(nTitle.trim() || nBody.trim()),
    discard: () => { editNote = noteConflict = null; noteSel = ''; nTitle = nBody = ''; }};
  const todoDraft = {scope: 'view', label: 'new todo', dirty: () => !!tText.trim(), discard: () => { tText = ''; tDeps = []; }};
  const newPlanDraft = {scope: 'view', label: 'new plan', dirty: () => pTitle !== NEW_TITLE || pMd !== NEW_MD, discard: () => { pTitle = NEW_TITLE; pMd = NEW_MD; }};
  const planDraft = {scope: 'view', label: 'plan edit or review',
    dirty: () => (editing && draftMd !== originalMd) || !!rationale.trim(),
    discard: () => { editing = false; planConflict = null; draftMd = rationale = ''; }};
  onMount(() => { const off = [noteDraft, todoDraft, newPlanDraft, planDraft].map(registerDraft); return () => off.forEach(f => f()); });
  const planNav = listDetail();
  let planDetail = $state(), showBack = $state(false);
  async function pickPlan(id, opener) {
    if (id !== selPlan) {
      if (!allowDiscard(planDraft)) return;
      selPlan = id; editing = false; rationale = '';
    }
    showBack = await planNav.reveal({list: planListHeading, detail: () => planDetail, opener, show: tick});
  }
  function cancelPlanEdit() { if (allowDiscard(planDraft)) editing = false; }
  function cancelNoteEdit() { if (allowDiscard(noteDraft)) noteDraft.discard(); }
  function takeNote(n) { editNote = n; noteConflict = null; noteSel = n.id; nTitle = n.title; nBody = n.body; }
  function chooseNote(id) {
    if (id === (editNote?.id ?? '')) return;
    if (!allowDiscard(noteDraft)) { noteSel = editNote?.id ?? ''; return; }
    const n = (data.notes ?? []).find(x => x.id === id);
    if (n) takeNote(n); else noteDraft.discard();
  }
  const now = () => new Date().toISOString();
  const P = () => enc(ui.project);
  let loadSeq = 0, searchSeq = 0, ownerSeq = 0, historySeq = 0, scope = 0;

  // 3.05: the lists only. Review history is read for the selected plan alone (see historyKey below).
  const load = polledRead(async () => {
    if (!ui.project) return;
    const seq = ++loadSeq, errs = [];
    const get = async (k, path) => { try { return await api(path); } catch (e) { errs.push(`${k}: ${e.message}`); return null; } };
    const [notes, todos, plans] = await Promise.all([
      get('notes', `/knowledge/notes?project=${P()}`), get('todos', `/knowledge/todos?project=${P()}`), get('plans', `/knowledge/plans?project=${P()}`)]);
    if (seq !== loadSeq) return;
    data = {notes, todos, plans}; errors = errs;
  });
  async function search() {
    const text = q.trim(), seq = ++searchSeq;
    if (!text || !ui.project) { found = null; return; }
    try {
      const matches = await api(`/knowledge/search?project=${P()}&q=${enc(text)}`);
      if (seq === searchSeq) found = matches;
    } catch (e) { if (seq === searchSeq) { found = null; errors = [`search: ${e.message}`]; } }
  }
  // 3.05: the last matches stay on screen while the next query waits for the debounce and the controller. A late answer
  // for an older query is dropped (searchSeq). An empty field shows every item at once. A project change clears q and
  // found, and its cleanup drops answers for the old project.
  let timer;
  $effect(() => { const text = q.trim(); searchSeq++; if (!text) { found = null; return; } timer = setTimeout(search, 250); return () => clearTimeout(timer); });
  // 3.05: the selected plan's review history, read when the selection changes and again only when that plan changes
  // (revision, status, review or update time). A poll with an unchanged plan sends no request. A refresh of the same plan
  // keeps the receipts it shows until the new answer arrives.
  const historyKey = $derived.by(() => {
    const p = (data.plans ?? []).find(x => x.id === selPlan);
    return p ? JSON.stringify([ui.project, p.id, p.revision, p.status, p.reviewed_revision ?? null, p.updated_at]) : '';
  });
  async function loadHistory(id) {
    const seq = ++historySeq;
    if (history.plan !== id) history = {plan: id, items: undefined};
    let items;
    try { items = await api(`/knowledge/artifacts?project=${P()}&kind=plan&owner=${enc(id)}`); } catch { items = null; }
    if (seq === historySeq) history = {plan: id, items};
  }
  $effect(() => { if (historyKey) { const id = selPlan; untrack(() => loadHistory(id)); } else historySeq++; });
  $effect(() => {
    ui.project;
    data = {notes: null, todos: null, plans: null}; errors = []; q = ''; found = null;
    history = {plan: '', items: undefined}; ownerSel = ''; cardArtifacts = null;
    editNote = noteConflict = planConflict = null; noteSel = nTitle = nBody = '';
    tText = tPlan = ''; tDeps = [];
    selPlan = draftMd = editRevision = rationale = originalMd = ''; editing = showNewPlan = false;
    pTitle = NEW_TITLE; pMd = NEW_MD;
    load();
    return () => { scope++; loadSeq++; searchSeq++; ownerSeq++; historySeq++; };
  });
  onMount(() => { const t = setInterval(() => !document.hidden && !ui.busy && load.tick(), 5000); return () => clearInterval(t); });
  // 2.01: arriving from the Work plan list opens the Plans section and puts focus on its heading.
  let planListHeading = $state();
  onMount(() => { if (takePlanListFocus('knowledge')) { tab = 'plans'; tick().then(() => planListHeading?.focus()); } });

  const notes = $derived(found ? found.notes : data.notes);
  const todos = $derived(found ? found.todos : data.todos);
  const plans = $derived(found ? found.plans : data.plans);
  const plan = $derived((data.plans ?? []).find(p => p.id === selPlan));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('knowledge', () => {
    const item = tab === 'plans' ? plan : tab === 'notes' ? data.notes?.find(n => n.id === noteSel) : null;
    return {tab, title: item?.title, excerpt: item?.markdown ?? item?.body};
  });
  const receipts = $derived(plan && history.plan === plan.id ? history.items : undefined);
  const planTodos = $derived(plan ? (data.todos ?? []).filter(t => t.plan_id === plan.id) : []);
  const progress = $derived(plan ? planChecklist(plan.markdown) : null);
  const rs = $derived(plan ? reviewState(plan) : null);
  const next = $derived(plan ? PLAN_NEXT[plan.status] ?? [] : []);
  const needReview = $derived(!reviewer.trim() || !rationale.trim());
  const planName = id => (data.plans ?? []).find(p => p.id === id)?.title ?? shortId(id);
  const tabs = $derived([{id: 'notes', label: 'Notes', count: notes?.length}, {id: 'todos', label: 'Todos', count: todos?.length},
    {id: 'plans', label: 'Plans', count: plans?.length}, {id: 'artifacts', label: 'Artifacts'}]);

  function run(fn, msg) {
    const origin = scope;
    return submit(async () => {
      const apply = await fn();
      if (scope !== origin) return;
      if (typeof apply === 'function') apply();
      await load();
      if (scope === origin && found) await search();
    }, msg);
  }
  // The stored row of a list, for a save that was refused as old or got no answer.
  const stored = (kind, id, form) => async () => {
    const row = (await api(`/knowledge/${kind}?project=${P()}`)).find(x => x.id === id);
    return row ? {form: form(row), version: row.revision, row} : null;
  };
  const saveNote = () => !noteNeed && run(async () => {
    const base = editNote, form = {title: nTitle.trim(), body: nBody};
    const write = note => post(`/knowledge/notes${base ? `?expected=${enc(base.revision)}` : ''}`, {...note, ...form, updated_at: now()});
    if (!base) await write({id: '', project_id: ui.project, source: 'human', chat_ref: null, revision: '', created_at: now()});
    else try {
      await saveOver({what: 'note', form, original: {title: base.title, body: base.body}, version: base.revision, write: () => write(base),
        read: stored('notes', base.id, row => ({title: row.title, body: row.body}))});
    } catch (e) {
      if (e.newer && editNote === base) { editNote = e.newer.row; nTitle = e.newer.form.title; nBody = e.newer.form.body; noteConflict = conflictRows(e.newer.changes, {title: 'Title', body: 'Body'}); }
      throw e;
    }
    return () => { editNote = noteConflict = null; noteSel = ''; nTitle = nBody = ''; };
  }, 'Note saved.');
  const saveTodo = () => run(async () => {
    await post('/knowledge/todos', {id: '', project_id: ui.project, text: tText.trim(), done: false, plan_id: tPlan || null,
      dependencies: tPlan ? tDeps : [], created_at: now(), updated_at: now()});
    return () => { tText = ''; tDeps = []; };
  }, 'Todo added.');
  // The checkbox changes before the controller answers. A refused or skipped change puts the saved value back at once.
  const toggleTodo = async (t, box) => {
    const ok = await run(async () => {
      // The save sends the whole todo, so the other fields come from the stored one.
      const now = await stored('todos', t.id, row => row)();
      if (!now) throw new Error('This todo was deleted. Nothing was changed.');
      await post('/knowledge/todos', {...now.row, done: !t.done});
    }, t.done ? 'Todo reopened.' : 'Todo completed.');
    if (!ok && box?.isConnected) box.checked = (data.todos ?? []).find(x => x.id === t.id)?.done ?? t.done;
  };
  const createPlan = () => !ui.busy && allowDiscard(planDraft) && run(async () => {
    const p = await post('/knowledge/plans', {project_id: ui.project, title: pTitle.trim(), markdown: pMd});
    return () => { selPlan = p.id; editing = false; rationale = ''; showNewPlan = false; pTitle = NEW_TITLE; pMd = NEW_MD; };
  }, 'Plan created.');
  const review = status => run(async () => {
    const body = {status};
    if (status === 'approved' || status === 'changes_requested') Object.assign(body, {rationale: rationale.trim(), revision: plan.revision});
    await post(`/knowledge/plans/${enc(plan.id)}/review`, body);
    return () => { rationale = ''; };
  }, `Plan moved to ${PLAN_STATUS[status] ?? status}.`);
  const savePlan = () => run(async () => {
    const id = plan.id, form = {markdown: draftMd}, version = editRevision;
    try {
      await saveOver({what: 'plan', form, original: {markdown: originalMd}, version, read: stored('plans', id, row => ({markdown: row.markdown})),
        write: () => post(`/knowledge/plans/${enc(id)}/edit`, {...form, revision: version})});
    } catch (e) {
      if (e.newer && selPlan === id && editing) { editRevision = e.newer.version; originalMd = e.newer.original.markdown; draftMd = e.newer.form.markdown; planConflict = conflictRows(e.newer.changes, {markdown: 'Markdown'}); }
      throw e;
    }
    return () => { if (selPlan === id) { editing = false; planConflict = null; } };
  }, 'Plan saved. Review was cleared.');
  const useNewerNote = () => { if (allowDiscard({...noteDraft, discard: () => {}})) takeNote(editNote); };
  const useNewerPlan = () => { if (allowDiscard({label: 'plan edit', dirty: () => draftMd !== originalMd, discard: () => {}})) { draftMd = originalMd; planConflict = null; } };
  const LOCKED = new Set(['approved', 'in_progress', 'verified']);
  const lockedWhy = status => `Plans that are ${PLAN_STATUS[status] ?? status} cannot be edited.`;
  let titleInput = $state();
  // Edit on a note also selects it in the Edit an existing note field and moves focus to the title (UI review AI-12).
  async function startNoteEdit(n) {
    if (editNote?.id !== n.id) { if (!allowDiscard(noteDraft)) return; takeNote(n); }
    await tick(); titleInput?.focus();
  }
  async function loadOwnerArtifacts() {
    const seq = ++ownerSeq;
    cardArtifacts = null;
    if (!ownerSel) return;
    const kind = ownerKind, id = ownerSel;
    const current = () => seq === ownerSeq && kind === ownerKind && id === ownerSel;
    try { const r = await api(`/knowledge/artifacts?project=${P()}&kind=${kind}&owner=${enc(id)}`); if (current()) cardArtifacts = r; } catch (e) { if (current()) errors = [`artifacts: ${e.message}`]; }
  }
</script>

{#if !ui.project}<div class="view-head"><h2 style="font-size:var(--fs-lg)">Knowledge</h2></div><NoProject text="Notes, todos, plans and artifacts are scoped to a project." />
{:else}
<div class="stack">
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Knowledge</h2><InfoNote topic="knowledge">Notes, todos, plans and artifacts of this project. You write these plans yourself, and they go through review before work starts. Plans that planning agents draft from a prompt are in Work → Plans. Work itself is tracked on the board.</InfoNote></div>
  <section class="panel" aria-labelledby="kn-h">
    <header><h2 id="kn-h">Project knowledge</h2>
      {#if found}<span class="faint small">Matches: {found.notes.length} notes, {found.todos.length} todos, {found.plans.length} plans</span>{/if}</header>
    <div class="toolbar">
      <label class="search"><span class="sr">Search project knowledge</span><input type="search" bind:value={q} placeholder="Search notes, todos and plans in this project" autocomplete="off"></label>
      <Tabs {tabs} bind:value={tab} label="Knowledge sections" idPrefix="kn" />
    </div>
  </section>
  {#if errors.length}<p class="note bad" role="alert">{errors.join(' | ')}</p>{/if}
  <div id="kn-panel" class="stack" role="tabpanel" aria-labelledby="kn-{tab}" tabindex="-1">

  {#if tab === 'notes'}
    <div class={noteNeed ? 'stack' : 'grid-2'}>
      <section class="panel" aria-labelledby="nl-h">
        <header><h2 id="nl-h">Notes {#if notes}<span class="count">{notes.length}</span>{/if}</h2></header>
        <div class="body">
          {#if noteNeed}<div class="cluster">Notes are read-only. <RoleNeed need={noteNeed} what="editing notes" /></div>{/if}
          {#if !notes}<p class="hint">Loading notes...</p>{:else if !notes.length}<div class="empty"><StateArt name={found ? 'search' : 'plans'} /><h3>No notes</h3>{#if found}<p>No notes match the search.</p>{:else if !noteNeed}<p>Add a note on the right.</p>{/if}</div>{/if}
          {#each notes ?? [] as n (n.id)}
            <article class="item-card">
              <header class="between"><b>{n.title}</b><span class="faint xs">{n.source} | {relTime(n.updated_at)} | rev {shortId(n.revision)}</span></header>
              <div style="margin: var(--s-2) 0"><Markdown text={n.body} toggle label="Note {n.title}" /></div>
              {#if !noteNeed}<button class="btn small" onclick={() => startNoteEdit(n)} aria-label="Edit note {n.title}">Edit</button>{/if}
            </article>
          {/each}
        </div>
      </section>
      {#if !noteNeed}
      <section class="panel" aria-labelledby="nf-h">
        <header><h2 id="nf-h">{editNote ? 'Edit note' : 'New note'}</h2></header>
        <form class="body form" onsubmit={e => { e.preventDefault(); saveNote(); }}>
          <Combo label="Edit an existing note" bind:value={noteSel} options={noteOptions(data.notes)} clearable loading={data.notes === null && !errors.length}
            empty="This project has no notes yet." placeholder="Search notes by title"
            onchange={chooseNote} />
          <label class="field"><span>Title</span><input required bind:value={nTitle} bind:this={titleInput}></label>
          <label class="field"><span>Body</span><textarea rows="5" bind:value={nBody}></textarea></label>
          {#if noteConflict}{#key noteConflict}<EditConflict what="note" save="Save note" rows={noteConflict} disabled={ui.busy} onuse={useNewerNote} />{/key}{/if}
          <div class="cluster"><button class="btn primary" disabled={ui.busy || !nTitle.trim()}>Save note</button>
            {#if editNote}<button type="button" class="btn" onclick={cancelNoteEdit}>Cancel edit</button>{/if}</div>
          {#if editNote}<p class="hint">Saving checks revision <code>{shortId(editNote.revision)}</code>. A conflict means someone else changed the note.</p>{/if}
        </form>
      </section>
      {/if}
    </div>

  {:else if tab === 'todos'}
    <div class="grid-2">
      <section class="panel" aria-labelledby="tl-h">
        <header><h2 id="tl-h">Todos {#if todos}<span class="count">{todos.length}</span>{/if}</h2></header>
        <div class="body">
          {#if !todos}<p class="hint">Loading todos...</p>{:else if !todos.length}<div class="empty"><StateArt name={found ? 'search' : 'plans'} /><h3>No todos</h3></div>{/if}
          {#each todos ?? [] as t (t.id)}
            {@const st = todoState(t, data.todos ?? [])}
            <article class="item-card todo" data-state={st.state}>
              <label class="check"><input type="checkbox" checked={t.done} disabled={ui.busy || st.state === 'blocked'} onchange={e => toggleTodo(t, e.currentTarget)}
                aria-describedby="todo-{t.id}"><span class:struck={t.done}>{t.text}</span></label>
              <div class="sub" id="todo-{t.id}">
                <code class="state {st.state}">{st.state}</code>
                {#if t.plan_id}plan {planName(t.plan_id)}{:else}standalone{/if}
                {#if st.waiting.length} | waiting on {st.waiting.map(w => w.text ?? shortId(w.id) + ' (' + w.why + ')').join(', ')}{/if}
              </div>
            </article>
          {/each}
        </div>
      </section>
      <section class="panel" aria-labelledby="tf-h">
        <header><h2 id="tf-h">New todo</h2></header>
        <form class="body form" onsubmit={e => { e.preventDefault(); saveTodo(); }}>
          <label class="field"><span>Text</span><input required bind:value={tText}></label>
          <Combo label="Plan (optional; empty means standalone)" bind:value={tPlan} options={planOptions(data.plans)} clearable loading={data.plans === null && !errors.length}
            empty="This project has no plans, so the todo will be standalone." placeholder="Search plans" onchange={() => (tDeps = [])} />
          {#if tPlan}
            <fieldset class="field"><legend>Depends on</legend>
              {#each (data.todos ?? []).filter(t => t.plan_id === tPlan) as t (t.id)}
                <label class="check"><input type="checkbox" value={t.id} bind:group={tDeps}> {t.text}</label>
              {:else}<p class="hint">No other todos in this plan yet.</p>{/each}
            </fieldset>
          {/if}
          <div><button class="btn primary" disabled={ui.busy || !tText.trim()}>Add todo</button></div>
        </form>
      </section>
    </div>

  {:else if tab === 'plans'}
    <div class="grid-2 wide-r">
      <section class="panel" aria-labelledby="pl-h" data-kn-plans>
        <header><h2 id="pl-h" tabindex="-1" bind:this={planListHeading}>Handwritten plans {#if plans}<span class="count">{plans.length}</span>{/if}</h2><button class="btn small" onclick={() => (showNewPlan = !showNewPlan)} aria-expanded={showNewPlan}>Write a plan</button></header>
        <div class="body stack tight" style="border-bottom:1px solid var(--line-soft)" data-plan-kind>
          <p class="hint">You write these plans in Markdown. No agent runs: you propose, review and track them with todos. To have planning agents draft a plan from a prompt, use Work → Plans.</p>
          <button type="button" class="link small" style="align-self:flex-start" onclick={() => openPlanList('plans')}>Open agent-drafted plans in Work</button>
        </div>
        {#if showNewPlan}
          <form class="body form" style="border-bottom:1px solid var(--line-soft)" onsubmit={e => { e.preventDefault(); createPlan(); }}>
            <label class="field"><span>Title</span><input required bind:value={pTitle}></label>
            <label class="field"><span>Markdown. Progress counts items under a "## Steps" heading.</span><textarea rows="6" bind:value={pMd}></textarea></label>
            <div><button class="btn primary" disabled={ui.busy || !pTitle.trim()}>Create plan</button></div>
          </form>
        {/if}
        <div class="body flush">
          {#if !plans}<p class="hint" style="padding:var(--s-4)">Loading plans...</p>{:else if !plans.length}<div class="empty"><StateArt name={found ? 'search' : 'plans'} /><h3>{found ? 'No plans' : 'No handwritten plans'}</h3><p>{found ? 'No plans match the search.' : 'Choose Write a plan to write one in Markdown, then propose it for review. No agent runs for these plans.'}</p></div>{/if}
          <ul class="rows">
          {#each plans ?? [] as p (p.id)}
            {@const pr = planChecklist(p.markdown)}
            <li><button class="rowbtn" aria-pressed={selPlan === p.id} onclick={e => pickPlan(p.id, e.currentTarget)}>
              <span class="grow"><span class="title truncate block">{p.title}</span>
                <span class="sub">rev {shortId(p.revision)} | {pr.total ? `${pr.done}/${pr.total} steps` : 'no steps'}{p.reviewed_revision && p.reviewed_revision !== p.revision ? ' | edited after review' : ''}</span></span>
              <span class="pill" data-plan={p.status}>{PLAN_STATUS[p.status] ?? p.status}</span>
            </button></li>
          {/each}
          </ul>
        </div>
      </section>

      <div class="stack">
        {#if !plan}<section class="panel"><div class="empty left"><p>Select a plan to read it and act on its review.</p></div></section>
        {:else}
          <section class="panel" aria-labelledby="plan-title" bind:this={planDetail}>
            <header><h2 id="plan-title">{plan.title}</h2>
              {#if showBack}<button class="btn small" onclick={() => { showBack = false; planNav.back(); }}>Back to plans</button>{/if}
              <span class="pill" data-plan={plan.status}>{PLAN_STATUS[plan.status] ?? plan.status}</span></header>
            <div class="body">
              <dl class="kv">
                <dt>Current revision</dt><dd><code>{shortId(plan.revision)}</code> <span class="faint">{plan.revision}</span></dd>
                <dt>Reviewed revision</dt>
                <dd>{#if !rs.reviewed}<span class="muted">Not reviewed</span>
                  {:else}<code>{shortId(plan.reviewed_revision)}</code> {#if rs.stale}<b class="warn-t">Stale: the plan changed after this review</b>{:else}<span class="ok-t">matches the current revision</span>{/if}{/if}</dd>
                <dt>Reviewer</dt><dd>{plan.reviewer ?? 'none'}</dd>
                <dt>Rationale</dt><dd>{#if plan.rationale}<Markdown text={plan.rationale} label="Rationale" compact />{:else}none{/if}</dd>
                <dt>Updated</dt><dd><time datetime={plan.updated_at} title={clock(plan.updated_at)}>{relTime(plan.updated_at)}</time></dd>
              </dl>

              {#if progress.total}
                <div class="progress" role="progressbar" aria-valuemin="0" aria-valuemax={progress.total} aria-valuenow={progress.done} aria-label="Plan checklist progress">
                  <span style="width:{(progress.done / progress.total) * 100}%"></span></div>
                <p class="muted">{progress.done} of {progress.total} steps done (from the "## Steps" checklist)</p>
              {:else}<p class="hint">No checklist progress: add a "## Steps" heading with "- [ ]" items.</p>{/if}

              {#if editing}
                <label class="field"><span>Markdown</span><textarea rows="10" bind:value={draftMd}></textarea></label>
                {#if planConflict}{#key planConflict}<EditConflict what="plan" save="Save plan" rows={planConflict} disabled={ui.busy} onuse={useNewerPlan} />{/key}{/if}
                <div class="cluster"><button class="btn primary" disabled={ui.busy} onclick={savePlan}>Save plan</button><button class="btn" onclick={cancelPlanEdit}>Cancel</button></div>
                <p class="hint">Saving a changed plan returns it to draft and clears the review.</p>
              {:else}
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <Markdown text={plan.markdown} toggle label="Plan markdown" />
                <div class="cluster"><button class="btn small" disabled={LOCKED.has(plan.status)} aria-describedby={LOCKED.has(plan.status) ? 'plan-lock' : undefined} onclick={() => { planConflict = null; draftMd = originalMd = plan.markdown; editRevision = plan.revision; editing = true; }}>Edit markdown</button>
                  {#if LOCKED.has(plan.status)}<span class="hint xs" id="plan-lock" data-plan-locked>{lockedWhy(plan.status)}</span>{/if}</div>
              {/if}
            </div>
          </section>

          <section class="panel" aria-labelledby="rv-h">
            <header><h2 id="rv-h">Review</h2></header>
            <div class="body">
              {#if next.length}
                {#if next.includes('approved') || next.includes('changes_requested')}
                  <div class="split">
                    <label class="field"><span>Reviewer</span><input readonly value={reviewer} aria-describedby={ui.auth.required ? undefined : 'rv-who'}></label>
                    <label class="field"><span>Reviewing revision</span><input readonly value={plan.revision} aria-readonly="true"></label>
                  </div>
                  {#if !ui.auth.required}<p class="hint xs" id="rv-who">Sign-in is off. The controller records operator, not a personal identity.</p>{/if}
                  <label class="field"><span>Rationale (required to approve or request changes)</span><textarea rows="3" bind:value={rationale}></textarea></label>
                {/if}
                <div class="cluster">
                  {#each next as s (s)}
                    {#if s === 'proposed'}<button class="btn primary" disabled={ui.busy} onclick={() => review('proposed')}>Propose for review</button>
                    {:else if s === 'approved'}<button class="btn primary" disabled={ui.busy || needReview} onclick={() => review('approved')}>Approve revision</button>
                    {:else if s === 'changes_requested'}<button class="btn" disabled={ui.busy || needReview} onclick={() => review('changes_requested')}>Request changes</button>
                    {:else if s === 'in_progress'}<button class="btn primary" disabled={ui.busy} onclick={() => review('in_progress')}>Start work</button>
                    {:else if s === 'verified'}<button class="btn primary" disabled={ui.busy} onclick={() => review('verified')}>Mark verified</button>{/if}
                  {/each}
                </div>
                {#if next.includes('approved') && needReview}<p class="hint">Enter a rationale to enable approval or change requests.</p>{/if}
              {:else}<p class="hint">No further review action. This plan is verified.</p>{/if}
              <h4>Approval receipts (recorded by the controller)</h4>
              {#if receipts === undefined}<p class="hint">Loading...</p>
              {:else if receipts === null}<p class="hint err">Review history unavailable.</p>
              {:else if !receipts.length}<p class="hint">No recorded review decisions.</p>
              {:else}<ul class="plain">{#each receipts as a (a.id)}<li class="art"><b>{a.summary.split('\n')[0]}</b> <code class="faint">rev {shortId(a.reference)}</code><div class="muted"><Markdown text={a.summary.split('\n').slice(1).join('\n')} label="Review decision" compact /></div></li>{/each}</ul>{/if}
              <h4>Todos in this plan ({planTodos.length})</h4>
              {#each planTodos as t (t.id)}{@const st = todoState(t, data.todos ?? [])}
                <p class="sub"><code class="state {st.state}">{st.state}</code> {t.text}</p>
              {:else}<p class="hint">No todos linked to this plan.</p>{/each}
            </div>
          </section>
        {/if}
      </div>
    </div>

  {:else}
    <section class="panel" aria-labelledby="ap-h">
      <header><h2 id="ap-h">Artifacts</h2></header>
      <div class="body">
        <p class="hint"><InfoNote topic="artifact owners">The controller lists artifacts by owner. Choose the kind of owner, then the object from the loaded list.</InfoNote></p>
        <div class="seg" role="group" aria-label="Owner kind">
          <button aria-pressed={ownerKind === 'plan'} onclick={() => { ownerKind = 'plan'; ownerSel = ''; cardArtifacts = null; }}>Plan</button>
          <button aria-pressed={ownerKind === 'card'} onclick={() => { ownerKind = 'card'; ownerSel = ''; cardArtifacts = null; }}>Card</button>
        </div>
        {#if ownerKind === 'plan'}
          <Combo label="Plan" bind:value={ownerSel} options={planOptions(data.plans)} loading={data.plans === null && !errors.length} empty="This project has no plans, so there are no plan artifacts." placeholder="Search plans by title" onchange={loadOwnerArtifacts} />
        {:else}
          <Combo label="Card" bind:value={ownerSel} options={cardOptions(cardChoices())} loading={ui.cardList === null && !ui.cardsError} error={ui.cardsError} empty="This project has no cards." placeholder="Search cards by title or id" onchange={loadOwnerArtifacts} />
        {/if}
        {#if ownerSel && cardArtifacts === null}<p class="hint">Loading artifacts...</p>
        {:else if ownerSel && cardArtifacts && !cardArtifacts.length}<p class="hint">No artifacts are recorded for this {ownerKind}.</p>
        {:else}{#each cardArtifacts ?? [] as a (a.id)}<div class="art"><b>{a.kind}</b> <code class="faint">{ownerKind === 'plan' ? 'rev ' + shortId(a.reference) : a.reference}</code> <Markdown text={ownerKind === 'plan' ? a.summary.split('\n')[0] : a.summary} label="Artifact summary {a.kind}" compact /></div>{/each}{/if}
      </div>
    </section>
  {/if}
  </div>
</div>
{/if}
