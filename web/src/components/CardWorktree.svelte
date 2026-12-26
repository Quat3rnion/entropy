<script>
  // The card's own git worktree. GET /api/cards/:id/worktree PROVISIONS one on its first call (branch entropy/<card id>, from the base branch),
  // so this section first looks for an existing one read-only, in the branch list (GET /api/git/branches), and calls GET only on request.
  // Base branch and the worktree switch are the card's execution override (GET/PUT /api/cards/:id/execution). Remove (DELETE) refuses while
  // the worktree has uncommitted files; this page offers no forced removal.
  import InfoNote from './InfoNote.svelte';
  import {onMount, untrack} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import PhaseModelFields from './PhaseModelFields.svelte';
  import {phaseKey} from '../lib/phaseModels.js';
  import {ui, need, submit, projectRows} from '../lib/store.svelte.js';
  import EditConflict from './EditConflict.svelte';
  import {allowDiscard} from '../lib/unsaved.js';
  import {api, put, del, enc, outcomeUnknown} from '../lib/api.js';
  import {gitQuery, groupBranches, branchOptions, worktreeBranch, saveExecution, executionRows, dirtyRefusal, isNoDirectory, enrolledDirectory, NO_DIRECTORY} from '../lib/git.js';
  import {modeChoice, modeValue} from '../lib/planMode.js';
  import {gitWayOut} from '../lib/checks.js';
  import {provisionChoice} from '../lib/cardDetail.js';
  let {card} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  let branches = $state(null), brErr = $state(''), wt = $state(null), wtErr = $state(''), loading = $state(false), removeErr = $state(''), removed = $state(false), gonePath = $state('');
  let ov = $state(null), ovErr = $state(''), useWt = $state(false), base = $state(''), ovSaved = $state(''), ovSaveErr = $state(''), conflict = $state.raw(null);
  let planMode = $state('inherit');
  let planner = $state(null), editor = $state(null);
  // Every poll replaces `card`. Only another card resets the forms; another status or project directory reads the branches again.
  const cardId = $derived(card.id), status = $derived(card.status);
  const directory = $derived(enrolledDirectory(projectRows().rows, card.project_id || ui.project));
  const overridePath = $derived(`/cards/${enc(card.id)}/execution`);
  const role = $derived(need('PUT', overridePath));
  const mine = $derived((branches ?? []).find(b => b.name === worktreeBranch(card.id)));
  const branchName = $derived(worktreeBranch(cardId));
  // A removal keeps the branch, so it exists also when the list could not be read again.
  const provision = $derived(provisionChoice(brErr || branches === null ? (removed || null) : !!mine, branchName));
  const known = $derived(wt ?? (mine?.worktree && mine.worktree !== gonePath ? {path: mine.worktree, branch: mine.name, base_branch: '', existing: true, fromList: true} : null));
  const bOpts = $derived(branchOptions(groupBranches(branches ?? []).local, {exclude: [worktreeBranch(card.id)]}));
  const dirty = $derived(dirtyRefusal(removeErr));
  const plannerDirty = $derived(phaseKey(planner) !== phaseKey(ov?.planner_model));
  const editorDirty = $derived(phaseKey(editor) !== phaseKey(ov?.editor_model));
  const dirtyForm = $derived(!!ov && (useWt !== !!ov.worktree || (base || '') !== (ov.base_branch || '') || planMode !== modeChoice(ov.plan_mode) || plannerDirty || editorDirty));
  async function loadBranches() { if (directory === '') { brErr = NO_DIRECTORY; branches = []; return; } try { branches = await api('/git/branches' + gitQuery({project: card.project_id || ui.project})); brErr = ''; } catch (e) { brErr = e.message; branches = []; } }
  function setOverride(row) { ov = row; conflict = null; useWt = !!row.worktree; base = row.base_branch ?? ''; planMode = modeChoice(row.plan_mode); planner = row.planner_model ?? null; editor = row.editor_model ?? null; }
  const draft = {scope: 'card', label: 'run settings', dirty: () => dirtyForm && !role, discard: () => setOverride(ov)};
  onMount(() => registerDraft(draft));
  function useNewer() { if (allowDiscard(draft)) setOverride(ov); }
  async function loadOverride() { try { setOverride(await api(overridePath)); ovErr = ''; } catch (e) { ovErr = e.message; } }
  $effect(() => { cardId; wt = null; wtErr = ''; removeErr = ''; removed = false; untrack(loadOverride); });
  $effect(() => { cardId; status; directory; gonePath = ''; untrack(loadBranches); });
  async function show() {
    loading = true; wtErr = ''; removeErr = ''; removed = false;
    try { wt = await api(`/cards/${enc(card.id)}/worktree`, {timeout: 30000}); await loadBranches(); } catch (e) { wtErr = e.message; } finally { loading = false; }
  }
  async function remove() {
    removeErr = '';
    const ok = await submit(async () => { const p = known?.path ?? ''; await del(`/cards/${enc(card.id)}/worktree`); wt = null; removed = true; gonePath = p; await loadBranches(); }, `Worktree removed. Branch ${branchName} stays.`, card.title);
    if (ok) return;
    removeErr = ui.failure;
    // The removal can be complete although no answer arrived.
    if (outcomeUnknown(removeErr)) { await loadBranches(); if (!brErr && !mine?.worktree) wt = null; }
  }
  async function saveOverride() {
    if (role || !dirtyForm) return;
    ovSaved = ''; ovSaveErr = '';
    const ok = await submit(async () => {
      const path = overridePath, changes = {};
      if (useWt !== !!ov.worktree) changes.worktree = useWt;
      if ((base || '') !== (ov.base_branch || '')) changes.base_branch = base || null;
      if (planMode !== modeChoice(ov.plan_mode)) changes.plan_mode = modeValue(planMode);
      if (plannerDirty) changes.planner_model = $state.snapshot(planner);
      if (editorDirty) changes.editor_model = $state.snapshot(editor);
      let r;
      try { r = await saveExecution({row: $state.snapshot(ov), changes, read: () => api(path), write: payload => put(path, payload)}); }
      catch (e) { if (e.newer && path === overridePath) takeNewer(e.newer); throw e; }
      if (path === overridePath) { setOverride(r); ovSaved = 'Saved.'; }
      return r;
    }, 'Execution settings saved.', card.title);
    if (!ok) ovSaveErr = ui.failure;
  }
  // The run budget form, an agent or another user saved this record first. Nothing was written: the choices stay, and the next press saves them.
  function takeNewer({row, form, changes}) {
    setOverride({...row, ...form}); ov = row;
    conflict = {rows: executionRows(changes, ['worktree', 'base_branch', 'plan_mode', 'planner_model', 'editor_model'])};
  }
  const fallback = $derived(base && !bOpts.some(o => o.value === base) ? `${base} (not a local branch now)` : '');
</script>

<section class="stack tight" aria-labelledby="cw-h-{uid}" data-card-worktree>
  <div class="cluster"><h3 id="cw-h-{uid}">Worktree</h3><InfoNote topic="card worktrees" data-worktree-note>A separate checkout of this card on its own branch, <code>{worktreeBranch(card.id)}</code>, so its changes stay apart from the project checkout. The board does not show worktrees: the board data has no worktree field, so it is shown only here.</InfoNote></div>
  {#if brErr && isNoDirectory(brErr)}<p class="note warn" role="status" data-worktree-nodir>This project has no directory, so it cannot have worktrees. Import one in Control Center, Project location.</p>
  {:else if ui.settings?.git_base === false}<p class="note info" role="status" data-worktree-nogit>A worktree needs a Git repository with a commit. This card runs in the project folder. To use a worktree, {gitWayOut(ui.settings)}.</p>
  {:else}
    {#if brErr}<p class="note bad" role="alert">The branch list could not be read, so an existing worktree is not detected: {brErr} <button type="button" class="btn small" onclick={loadBranches}>Retry</button></p>{/if}
    {#if known}
      <div class="item-card" data-worktree>
        <dl class="kv small-kv"><dt>Path</dt><dd><code class="wrap-any" data-worktree-path>{known.path}</code></dd>
          <dt>Branch</dt><dd><code>{known.branch}</code></dd>
          <dt>Base</dt><dd>{#if known.base_branch}<code data-worktree-base>{known.base_branch}</code>{:else}<span class="muted">not read yet</span>{/if}</dd>
          <dt>State</dt><dd data-worktree-state>{known.fromList ? 'listed by git for this card\'s branch (Show details asks the controller)' : known.existing ? 'existed already' : 'just provisioned'}</dd></dl>
        <div class="cluster row-acts">{#if known.fromList}<button class="btn small" disabled={loading} onclick={show} data-worktree-show>Show details</button>{/if}
          <ConfirmButton small label="Remove worktree" confirmLabel="Confirm remove" disabled={ui.busy} onconfirm={remove} /></div>
        {#if !removeErr}<p class="hint xs wrap-any" data-worktree-remove-note>This deletes the directory. Branch <code>{known.branch}</code> and its commits stay. You can provision the worktree again from the same branch.</p>{/if}
        {#if removeErr}<p class="note {outcomeUnknown(removeErr) ? 'warn' : 'bad'}" role="alert" data-worktree-remove-error><b>{outcomeUnknown(removeErr) ? 'Result not known.' : 'Not removed.'}</b> {removeErr}{#if dirty} <span class="block xs">Commit or stash the {dirty} {dirty === 1 ? 'file' : 'files'} in the worktree first. This page does not force a removal, because that would discard them.</span>{/if}</p>{/if}
      </div>
    {:else if branches === null && !brErr}<p class="hint">Looking for a worktree...</p>
    {:else}
      <p class="hint wrap-any" data-no-worktree>{#if removed}Worktree removed. Branch <code>{branchName}</code> stays.{:else}This card has no worktree.{/if} {provision.text}</p>
      <div><button class="btn small primary" disabled={loading || ui.busy} onclick={show} data-worktree-provision>{loading ? 'Provisioning...' : provision.label}</button></div>
    {/if}
    {#if wtErr}<p class="note bad" role="alert" data-worktree-error>{wtErr}</p>{/if}

  {/if}
    <form class="form" aria-label="Worktree settings of this card" onsubmit={e => { e.preventDefault(); saveOverride(); }} data-override-form>
      <h4>Run settings</h4>
      {#if ovErr}<p class="note bad" role="alert" data-override-error>The execution settings could not be read: {ovErr} <button type="button" class="btn small" onclick={loadOverride}>Retry</button></p>
      {:else if !ov}<p class="hint">Reading the execution settings...</p>
      {:else}
        <label class="check"><input type="checkbox" bind:checked={useWt} data-override-worktree> Run this card in its worktree</label>
        <Combo label="Base branch" bind:value={base} options={bOpts} clearable {fallback} loading={branches === null && !brErr} error={brErr} empty="No local branches." placeholder="main, or the current HEAD" hint="Used when the branch of this card is created. Empty: main, else master, else the current HEAD." />
        {#if typeof ui.settings?.plan_mode === 'boolean' || ov.plan_mode != null}
          <label class="field"><span id="cw-plan-{uid}">Plan mode</span>
            <select aria-labelledby="cw-plan-{uid}" bind:value={planMode} disabled={ui.busy || !!role}>
              <option value="inherit">Use project setting</option>
              <option value="on">Require plan approval</option>
              <option value="off">Do not require a plan</option>
            </select>
          </label>
        {/if}
        {#key card.id}<PhaseModelFields bind:planner bind:editor project={card.project_id || ui.project} disabled={ui.busy || !!role} inherit />{/key}
        {#if conflict}{#key conflict}<EditConflict what="run configuration" save="Save run settings" rows={conflict.rows} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
        <div class="cluster"><button class="btn small" disabled={ui.busy || !!role || !dirtyForm} data-override-save>Save run settings</button><RoleNeed need={role} what="changing run settings" />{#if ovSaved && !dirtyForm}<span class="faint xs" role="status">{ovSaved}</span>{/if}</div>
        <p class="hint xs">Other execution settings do not change.<InfoNote topic="run settings">A base branch applies when the branch of this card is created, not to a branch or a worktree that exists. A plan that already started must still be approved, even if you change plan mode.</InfoNote></p>
        {#if ovSaveErr}<p class="note {outcomeUnknown(ovSaveErr) ? 'warn' : 'bad'}" role="alert" data-override-save-error>{#if outcomeUnknown(ovSaveErr)}<b>Result not known.</b>{' '}{/if}{ovSaveErr}</p>{/if}
      {/if}
    </form>
</section>
