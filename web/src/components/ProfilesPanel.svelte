<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {onMount, untrack} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, sameForm, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import PhaseModelFields from './PhaseModelFields.svelte';
  import RulePicker from './RulePicker.svelte';
  import {api, enc, post, put} from '../lib/api.js';
  import {opener, revealEditor, returnFocus} from '../lib/reveal.js';
  import {ui, need, submit} from '../lib/store.svelte.js';
  import {profileAssignment, profileNameProblem, profileNormal, profilesPath} from '../lib/profiles.js';
  import {targetLabel} from '../lib/phaseModels.js';
  import {eventPath} from '../lib/eventMemory.js';
  import {PERMISSIONS, PERMISSION_FIELDS, permissionOrder, RULE_ORDER_TEXT, rulesProblem} from '../lib/orchestrator.js';

  let {project} = $props();
  const path = $derived(profilesPath(project));
  const required = $derived(need('POST', path));
  let data = $state(null), choices = $state(null), loadError = $state(null), writeError = $state(''), conflict = $state.raw(null), generalConflict = $state.raw(null);
  let nameTouched = $state(false), draft = $state(null), editing = $state(''), cloning = $state(false), rules = $state(''), rows = $state([]), asJson = $state(false), jsonErr = $state(''), sums = $state([]);
  const agents = $derived([...new Set([choices?.orchestrator, ...(choices?.agents ?? []).map(row => row.name)].filter(Boolean))]
    .map(name => ({value: name, label: name})));
  const skillName = id => choices?.skills?.find(skill => skill.id === id)?.name ?? 'Unavailable skill';
  const nameProblem = $derived(draft ? profileNameProblem(draft.name) : '');
  let assignmentText = $state('');
  const assignment = $derived(draft && !cloning ? profileAssignment(
    draft.agent === choices?.orchestrator ? {...draft, agent: ''} : draft, assignmentText
  ) : {rules: [], problem: ''});
  const needsAgent = $derived(draft?.auto_assign && !draft.agent?.trim());
  // Rules are edited as rows (tool pattern and permission) or as JSON. A row keeps every other field of its rule unchanged, so resource
  // matchers and legacy patterns round-trip. JSON is the way to add resource matchers here.
  const jsonProblem = text => { try { const v = JSON.parse(text); return Array.isArray(v) && v.every(r => r && typeof r === 'object' && !Array.isArray(r)) ? '' : 'Enter tool rules as a JSON array of objects.'; } catch { return 'Enter valid JSON for the tool rules.'; } };
  const permissionProblem = $derived.by(() => {
    if (!draft || cloning) return '';
    const bad = asJson && jsonProblem(rules), list = bad ? [] : currentRules();
    if (bad) return bad;
    // A change of the order would change what the old rules decide. Add rule keeps their priority.
    if (draft.permissions.order === 'legacy' && list.some(r => typeof r.tool === 'string')) return 'These rules use the old rule order, which has no rules with "tool". Remove that rule, then use Add rule in Rows. It keeps what the old rules decide.';
    return asJson ? '' : rulesProblem(rows, draft.permissions.order);
  });
  const extras = r => PERMISSION_FIELDS.filter(f => typeof r[f] === 'string' && r[f]).map(f => `${f} ${r[f]}`).concat(r.project ? ['one project'] : [], r.literal ? ['exact approval'] : []);
  function showJson(on) {
    jsonErr = '';
    if (on) { rules = JSON.stringify($state.snapshot(rows), null, 2); asJson = true; return; }
    const bad = jsonProblem(rules); if (bad) { jsonErr = `${bad} The rows were not changed.`; return; }
    rows = JSON.parse(rules); asJson = false;
  }
  // Like the Tool permissions page: the first ordered rule turns a legacy set into last-match order without changing what wins.
  function addRule() {
    const legacy = draft.permissions.order === 'legacy';
    const priority = r => r.pattern?.endsWith('*') ? Array.from(r.pattern).length : Infinity;
    const prior = legacy ? [...rows].reverse().sort((x, y) => priority(x) - priority(y)) : rows;
    if (legacy) draft.permissions.order = 'last_match';
    rows = [...prior, {tool: '', permission: 'ask'}];
  }
  const currentRules = () => (asJson ? JSON.parse(rules) : $state.snapshot(rows));

  async function load() {
    loadError = null;
    try { [data, choices] = await Promise.all([api(path), api(`${path}/choices`)]); }
    catch (error) { loadError = error; }
  }
  onMount(load);
  // Rules count by value, so a change between Rows and JSON alone is not an edit.
  let original = '', originalForm = {};
  const ruleValue = () => { if (!asJson) return rows; try { return JSON.parse(rules); } catch { return rules; } };
  const editorState = () => JSON.stringify([draft, assignmentText, ruleValue()]);
  const profileDraft = {scope: 'view', label: 'profile', dirty: () => !!draft && editorState() !== original, discard: () => { draft = null; }};
  onMount(() => registerDraft(profileDraft));
  onMount(() => registerDraft({scope: 'view', label: 'general profile settings', dirty: () => !!general && !!generalRow && (general.memory_mode !== generalRow.memory_mode || general.context_mode !== generalRow.context_mode || general.turn_meter !== !!generalRow.turn_meter), discard: () => resetGeneral(generalRow)}));

  // 2.03: the editor opens below the list. Create, Edit and Clone move the focus to its name field; Cancel and Save give it back.
  let trigger = null, createBtn = $state();
  function close() { draft = null; returnFocus(trigger, createBtn); }
  function edit(row, clone = false, event) {
    if (!allowDiscard(profileDraft)) return;
    trigger = opener(event); revealEditor('profile-editor');
    writeError = ''; nameTouched = false; conflict = null;
    cloning = clone;
    editing = row?.id ?? '';
    originalForm = profileForm(row, clone);
    showForm(structuredClone(originalForm));
    asJson = false; jsonErr = ''; sums = [];
    original = editorState();
  }
  // The editor as one flat form, to compare it with the stored profile.
  function profileForm(row, clone = false) {
    return {
      name: clone ? '' : row?.name ?? '', description: row?.description ?? '', avatar: row?.avatar ?? '',
      auto_assign: row?.auto_assign ?? false, assignment_required: row?.assignment_required ?? false,
      agent: row?.agent ?? '', model: row?.model ?? null, planner_model: row?.planner_model ?? null, editor_model: row?.editor_model ?? null,
      memory_mode: row?.memory_mode ?? 'classic', summary_model: row?.summary_model ?? null,
      context_mode: row?.context_mode ?? 'compaction', turn_meter: row?.turn_meter ?? false,
      skill_ids: [...(row?.skill_ids ?? [])], secret_refs: [...(row?.secret_refs ?? [])],
      permission: row?.permissions?.default ?? 'deny', // Older records have no order. The rules then decide it, as in the controller.
      order: permissionOrder(row?.permissions?.rules ?? [], row?.permissions?.order),
      rules: structuredClone($state.snapshot(row?.permissions?.rules ?? [])), assignmentText: (row?.assignment_rules ?? []).join('\n')
    };
  }
  function showForm({permission, order, rules: list, assignmentText: text, ...fields}) {
    draft = {...fields, permissions: {default: permission, order}};
    assignmentText = text; rows = list; rules = JSON.stringify(list, null, 2);
  }
  const PROFILE_LABELS = {name: 'Name', description: 'Description', avatar: 'Avatar', auto_assign: 'Auto-assign', assignment_required: 'Specialist required', agent: 'Agent', model: 'Model', planner_model: 'Planner model',
    editor_model: 'Editor model', summary_model: 'Summary model', memory_mode: 'Memory mode', context_mode: 'Context mode', turn_meter: 'Turn meter', skill_ids: 'Trusted skills', secret_refs: 'Secret references',
    permission: 'Default tool permission', order: 'Rule order', rules: 'Tool rules', assignmentText: 'Assignment rules'};
  const profileText = ({field, value}) => field.endsWith('model') ? targetLabel(value) || 'Default' : field === 'order' ? RULE_ORDER_TEXT[value] : field === 'skill_ids' ? value.map(skillName).join(', ') || 'None' : undefined;
  // The save sends the whole profile without a version, so it is compared with the stored one first.
  async function putProfile(id, body) {
    const read = async () => { const row = (await api(path)).profiles.find(p => p.id === id); return row ? {form: profileForm(row), row} : null; };
    try { await saveOver({what: 'profile', form: profileForm(body), original: originalForm, joined: [['permission', 'order', 'rules'], ['auto_assign', 'assignment_required']], normal: profileNormal, read, write: () => put(`${path}/${enc(id)}`, body)}); }
    catch (e) {
      if (e.newer && editing === id && draft) {
        showForm(profileForm(e.newer.row)); original = editorState(); originalForm = e.newer.original;
        showForm(e.newer.form); conflict = conflictRows(e.newer.changes, PROFILE_LABELS, profileText);
      }
      throw e;
    }
  }
  function useNewer() { if (allowDiscard({...profileDraft, discard: () => {}})) { showForm(structuredClone(originalForm)); original = editorState(); conflict = null; } }
  async function write(action, message, target) {
    writeError = '';
    const good = await submit(action, message, target);
    if (!good) { writeError = ui.failure; return false; }
    await load();
    return true;
  }
  async function save() {
    if (required || nameProblem || permissionProblem || assignment.problem) return;
    const name = draft.name.trim();
    const body = {...$state.snapshot(draft), name, agent: draft.agent || null,
      assignment_rules: assignment.rules, assignment_required: draft.auto_assign && draft.assignment_required,
      permissions: {...draft.permissions, rules: cloning ? [] : currentRules()}};
    if (!data?.profiles[0]?.context_mode) {
      delete body.context_mode;
      delete body.turn_meter;
    }
    if (await write(() => cloning ? post(`${path}/${enc(editing)}/clone`, {name}) :
      editing ? putProfile(editing, body) : post(path, body), 'Profile saved.', name)) close();
  }
  // The General profile's memory and harness settings: a local draft, saved with one button (CC-10).
  let general = $state(null), generalBase = null, checking = false;
  const generalRow = $derived(data?.profiles?.find(row => row.id === 'general'));
  const generalForm = row => ({memory_mode: row.memory_mode, context_mode: row.context_mode, turn_meter: !!row.turn_meter});
  function resetGeneral(row) { generalBase = row ? generalForm(row) : null; general = row ? generalForm(row) : null; generalConflict = null; }
  // A new read keeps the choices that are not saved. The save compares the stored values first.
  $effect(() => { const row = generalRow; untrack(() => { if (!row || !general || sameForm(general, generalBase) || sameForm(general, generalForm(row))) resetGeneral(row); }); });
  async function saveGeneral(row, modePath, harnessPath) {
    if (checking || ui.busy) return;
    const next = $state.snapshot(general);
    let current;
    checking = true;
    writeError = '';
    const read = async () => { const now = (await api(path)).profiles.find(p => p.id === 'general'); return now ? {form: generalForm(now), row: now} : null; };
    // Two requests save this form. The first check covers both.
    try { ({result: current} = await saveOver({what: 'General profile', form: next, original: generalBase, read, write: () => true})); }
    catch (e) {
      if (e.newer) { data.profiles = data.profiles.map(p => (p.id === 'general' ? e.newer.row : p)); generalBase = e.newer.original; general = e.newer.form; generalConflict = conflictRows(e.newer.changes, PROFILE_LABELS); }
      else writeError = e.message;
      return;
    } finally { checking = false; }
    if (!current) { await load(); return; }
    if (row.memory_mode && next.memory_mode !== row.memory_mode && !await write(() => put(modePath, {memory_mode: next.memory_mode}), 'Memory mode saved.', row.name)) {
      // Without an answer, the first request can be complete. The stored mode is then the one of this save, not of another user.
      const now = await read().catch(() => null);
      if (now?.form.memory_mode === next.memory_mode) { generalBase = {...generalBase, memory_mode: next.memory_mode}; data.profiles = data.profiles.map(p => (p.id === 'general' ? now.row : p)); }
      return;
    }
    generalBase = {...generalBase, memory_mode: next.memory_mode};
    if (row.context_mode && (next.context_mode !== row.context_mode || next.turn_meter !== !!row.turn_meter))
      await write(() => put(harnessPath, {context_mode: next.context_mode, turn_meter: next.turn_meter}), 'Harness settings saved.', row.name);
  }
  const profileSchedules = id => (data?.schedules ?? []).filter(schedule => schedule.profile_id === id);
</script>

<section class="panel" aria-labelledby="profiles-heading" data-profiles>
  <header><h2 id="profiles-heading">Profiles</h2>
    <div class="cluster"><button class="btn small" onclick={load}>Refresh</button>
      <button bind:this={createBtn} class="btn small primary" disabled={ui.busy || !!required || !choices} onclick={e => edit(null, false, e)}>Create profile</button>
      <RoleNeed need={required} what="change profiles" />
    </div>
  </header>
  <div class="body">
    {#if writeError}<p class="note bad slim" role="alert" data-row-error>{writeError}</p>{/if}
    {#if loadError}
      <p class="note {loadError.status === 404 ? 'warn' : 'bad'}" role={loadError.status === 404 ? 'status' : 'alert'}>
        {loadError.status === 404 ? 'This controller does not have a profiles endpoint.' : loadError.message}
      </p>
    {:else if !data}<p class="hint" role="status">Loading profiles…</p>
    {:else if !data.profiles.length}<p class="hint">No profiles loaded.</p>
    {:else}
      <ul class="plain stack tight">
        {#each data.profiles as row (row.id)}
          <li class="item-card" data-profile={row.id}>
            <div class="between"><b class="wrap-any">{row.avatar ? `${row.avatar} ` : ''}{row.name}</b>{#if row.archived}<span class="badge plain">Archived</span>{/if}</div>
            {#if row.description}<p class="wrap-any">{row.description}</p>{/if}
            <dl class="kv small-kv">
              <dt>Memory</dt><dd>{row.memory_mode === 'event_log' ? 'Event log' : 'Classic'}</dd>
              {#if row.context_mode}
                <dt>Context</dt><dd>{row.context_mode === 'self_managed' ? 'Self-managed' : 'Compaction'}</dd>
                <dt>Turn meter</dt><dd>{row.turn_meter ? 'On' : 'Off'}</dd>
              {/if}
              <dt>Agent</dt><dd>{row.agent || choices?.orchestrator || 'Project default'}</dd>
              {#if row.id !== 'general'}
                <dt>Auto-assign</dt><dd>{row.auto_assign ? (row.assignment_required ? 'On · Specialist required for rule matches' : 'On') : 'Off'}</dd>
              {/if}
              <dt>Models</dt><dd>{targetLabel(row.model) || 'Default'}{row.planner_model ? ` · Planner: ${targetLabel(row.planner_model)}` : ''}{row.editor_model ? ` · Editor: ${targetLabel(row.editor_model)}` : ''}</dd>
              <dt>Tools</dt><dd>{row.id === 'general' ? 'Existing tool policy' : `${row.permissions.default} by default · ${row.permissions.rules.length} rules`}</dd>
              <dt>Skills</dt><dd>{row.id === 'general' ? 'Existing catalog access' : row.skill_ids.map(skillName).join(', ') || 'None'}</dd>
              <dt>Secret references</dt><dd>{row.id === 'general' ? 'Existing project references' : row.secret_refs.join(', ') || 'None'}</dd>
              <dt>Schedules</dt><dd>{profileSchedules(row.id).length} {profileSchedules(row.id).length === 1 ? 'schedule' : 'schedules'}</dd>
            </dl>
            {#if row.permissions.rules.length}
              <details class="disclosure"><summary>Tool rules</summary>
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <pre class="dbody" tabindex="0" aria-label="Profile tool rules">{JSON.stringify(row.permissions.rules, null, 2)}</pre>
              </details>
            {/if}
            {#if row.id === 'general' && (row.memory_mode || row.context_mode) && general}
              {@const modePath = `${eventPath(project, row.id)}/mode`}
              {@const modeRole = row.memory_mode ? need('PUT', modePath) : ''}
              {@const harnessPath = `${path}/general/harness`}
              {@const harnessRole = row.context_mode ? need('PUT', harnessPath) : ''}
              {@const memoryChanged = !!row.memory_mode && general.memory_mode !== row.memory_mode}
              {@const harnessChanged = !!row.context_mode && (general.context_mode !== row.context_mode || general.turn_meter !== !!row.turn_meter)}
              <!-- CC-10: the General settings save with one button. A memory mode change asks for confirmation first. -->
              <form class="form general-settings" aria-label="General profile settings" data-general-settings onsubmit={event => { event.preventDefault(); if (!memoryChanged) saveGeneral(row, modePath, harnessPath); }}>
                {#if row.memory_mode}
                  <label class="field"><span>Memory mode</span>
                    <select bind:value={general.memory_mode} disabled={ui.busy || !!modeRole}>
                      <option value="classic">Classic</option><option value="event_log">Event log</option>
                    </select>
                  </label>
                  {#if memoryChanged}<p class="note warn slim" role="status" data-memory-warn>A new memory mode changes how this project's agents keep and read memory from the next run.</p>{/if}
                {/if}
                {#if row.context_mode}
                  <label class="field"><span>Context mode</span>
                    <select bind:value={general.context_mode} disabled={ui.busy || !!harnessRole}>
                      <option value="compaction">Compaction</option><option value="self_managed">Self-managed</option>
                    </select>
                  </label>
                  <label class="check"><input type="checkbox" bind:checked={general.turn_meter} disabled={ui.busy || !!harnessRole} /> Show turn meter to the model</label>
                {/if}
                {#if generalConflict}{#key generalConflict}<EditConflict what="General profile" save="Save general settings" rows={generalConflict} disabled={ui.busy} onuse={() => resetGeneral(row)} />{/key}{/if}
                <div class="cluster">
                  {#if memoryChanged}
                    <ConfirmButton small danger={false} label="Save general settings" confirmLabel="Confirm: change the memory mode" disabled={ui.busy || !!modeRole || !!harnessRole && harnessChanged} onconfirm={() => saveGeneral(row, modePath, harnessPath)} />
                  {:else}
                    <button class="btn small" disabled={ui.busy || !harnessChanged || !!harnessRole} data-general-save>Save general settings</button>
                  {/if}
                  {#if memoryChanged || harnessChanged}<button type="button" class="btn small ghost" disabled={ui.busy} onclick={() => resetGeneral(row)}>Discard changes</button><span class="faint xs">Unsaved changes</span>{/if}
                  <RoleNeed need={modeRole || harnessRole} what="change the general settings" />
                </div>
              </form>
            {/if}
            {#if row.id !== 'general'}
              <div class="cluster row-acts">
                {#if !row.archived}<button class="btn small" disabled={ui.busy || !!required} onclick={e => edit(row, false, e)}>Edit</button>{/if}
                <button class="btn small" disabled={ui.busy || !!required} onclick={e => edit(row, true, e)}>Clone</button>
                {#if !row.archived}<ConfirmButton small label="Archive" confirmLabel="Confirm archive" disabled={ui.busy || !!required}
                  onconfirm={() => write(() => post(`${path}/${enc(row.id)}/archive`, {}), 'Profile archived.', row.name)} />{/if}
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </div>
</section>

{#if draft}
  <section class="panel" id="profile-editor" aria-labelledby="profile-edit">
    <header><h2 id="profile-edit">{cloning ? 'Clone profile' : editing ? 'Edit profile' : 'Create profile'}</h2></header>
    <form class="body form" onsubmit={event => { event.preventDefault(); save(); }}>
      <label class="field"><span>Profile name</span><input bind:value={draft.name} required maxlength="48" aria-describedby={nameProblem ? 'profile-name-hint' : undefined} aria-invalid={nameProblem && nameTouched ? 'true' : undefined} onblur={() => (nameTouched = true)} oninput={() => (nameTouched = true)} /></label>
      {#if nameProblem}<p class="hint" class:bad-t={nameTouched} id="profile-name-hint" data-problem>{nameProblem}</p>{/if}
      {#if cloning}<p class="hint">The clone copies settings. It starts with empty memory and no schedules.</p>
      {:else}
        <label class="field"><span>Description</span><textarea bind:value={draft.description} rows="2" maxlength="2000"></textarea></label>
        <label class="field"><span>Avatar (short text or emoji)</span><input bind:value={draft.avatar} maxlength="16" /></label>
        <Combo label="Default agent" bind:value={draft.agent} options={agents} clearable placeholder="Use the orchestrator" empty="No agents loaded." />
        <fieldset class="field" disabled={ui.busy || !!required}>
          <legend>Specialist assignment</legend>
          <label class="check"><input type="checkbox" bind:checked={draft.auto_assign} aria-describedby={needsAgent ? 'assignment-help assignment-problem' : 'assignment-help'} /> Assign cards automatically</label>
          <p class="hint" id="assignment-help">Select a named agent other than the orchestrator. If no rule clearly matches, the controller uses the profile description to choose a specialist.</p>
          {#if draft.auto_assign || assignment.problem}
            <label class="field"><span>Assignment rules</span>
              <textarea bind:value={assignmentText} rows="4" spellcheck="false" aria-describedby={needsAgent ? 'assignment-syntax' : 'assignment-syntax assignment-problem'}
                aria-invalid={assignment.problem && !needsAgent ? 'true' : undefined}></textarea>
            </label>
            <p class="hint wrap-any" id="assignment-syntax">Enter one rule per line, up to 32 rules of 120 bytes each. Whole phrases match the card title, body or spec, ignoring case. Use <code>label:foo</code> for an exact label, <code>path:web/src/</code> for a path prefix in card text or <code>project:Loom</code> for an exact project name.</p>
            <label class="check"><input type="checkbox" bind:checked={draft.assignment_required} disabled={!draft.auto_assign} aria-describedby="assignment-hold" /> Require a specialist for matching cards</label>
            <p class="hint" id="assignment-hold">If a rule matches and the controller cannot assign a specialist, it holds the card.</p>
          {/if}
          <div id="assignment-problem" role="alert">
            {#if assignment.problem}<p class="hint bad-t" data-problem>{assignment.problem}</p>{/if}
          </div>
        </fieldset>
        <label class="field"><span>Memory mode</span>
          <select bind:value={draft.memory_mode}><option value="classic">Classic</option><option value="event_log">Event log</option></select>
        </label>
        {#if data?.profiles[0]?.context_mode}
          <label class="field"><span>Context mode</span>
            <select bind:value={draft.context_mode}><option value="compaction">Compaction</option><option value="self_managed">Self-managed</option></select>
          </label>
          <label class="check"><input type="checkbox" bind:checked={draft.turn_meter} /> Show turn meter to the model</label>
        {/if}
        <PhaseModelFields {project} bind:model={draft.model} bind:planner={draft.planner_model} bind:editor={draft.editor_model} bind:summary={draft.summary_model} summaryField={draft.memory_mode === 'event_log'} defaultField disabled={!!required} />
        <label class="field"><span>Default tool permission <InfoNote topic="profile tool permissions">These rules can only restrict the existing project and agent policy. Commands require isolation and cannot use host networking.</InfoNote></span>
          <select bind:value={draft.permissions.default}><option value="deny">Deny</option><option value="ask">Ask</option><option value="allow">Allow</option></select>
        </label>
        <fieldset class="field" data-profile-rules><legend>Tool rules <InfoNote topic="profile tool rules">The last rule that matches wins. A pattern can use * for any characters and ? for one character. Rows edit the tool pattern and the permission; other matchers of a rule are kept. Use JSON to add path, command or host matchers.</InfoNote></legend>
          <div class="seg" role="group" aria-label="Edit tool rules as">
            <button type="button" aria-pressed={!asJson} onclick={() => asJson && showJson(false)}>Rows</button>
            <button type="button" aria-pressed={asJson} onclick={() => !asJson && showJson(true)}>JSON</button></div>
          {#if jsonErr}<p class="hint bad-t" role="alert">{jsonErr}</p>{/if}
          <p class="hint xs" data-rule-order={draft.permissions.order}>{RULE_ORDER_TEXT[draft.permissions.order]}.</p>
          {#if asJson}
            <label class="field"><span>Tool rules (JSON array)</span><textarea bind:value={rules} rows="5" spellcheck="false"></textarea></label>
          {:else}
            {#if !rows.length}<p class="hint">No rules. Every tool gets the default.</p>{/if}
            <ol class="plain rules" aria-label="Profile tool rules">
              {#each rows as r, i (i)}
                {@const legacy = typeof r.tool !== 'string'}
                <li class="rule" data-profile-rule={i}>
                  {#if legacy}<RulePicker {project} profile={editing} class="grow" label="Tool pattern" note="(legacy)" bind:value={r.pattern} mode="legacy" summaryId="pm-{i}" bind:summary={sums[i]} />
                  {:else}<RulePicker {project} profile={editing} class="grow" label="Tool pattern" bind:value={r.tool} mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder="read, read* or mcp" summaryId="pm-{i}" bind:summary={sums[i]} />{/if}
                  <label class="field"><span>Permission</span><select bind:value={r.permission}>{#each PERMISSIONS as p (p)}<option value={p}>{p}</option>{/each}</select></label>
                  <span class="cluster rule-acts"><button type="button" class="btn small" onclick={() => (rows = rows.filter((_, j) => j !== i))} aria-label="Remove rule {i + 1}">Remove</button></span>
                  <p class="hint" id="pm-{i}" class:bad-t={sums[i]?.tone === 'bad'} data-matches>{sums[i]?.text ?? ''}{#if sums[i]?.retry}{' '}<button type="button" class="link" onclick={sums[i].retry}>Retry</button>{/if}{#if extras(r).length}{' '}Also matches on: {extras(r).join(', ')}.{/if}</p>
                </li>
              {/each}
            </ol>
            <div class="cluster"><button type="button" class="btn small" onclick={addRule}>Add rule</button></div>
          {/if}
        </fieldset>
        {#if permissionProblem}<p class="hint bad-t" data-problem>{permissionProblem}</p>{/if}
        <fieldset class="field"><legend>Trusted skills</legend>
          {#each choices?.skills ?? [] as skill (skill.id)}
            <label class="check"><input type="checkbox" value={skill.id} bind:group={draft.skill_ids} /> {skill.name}</label>
          {:else}<p class="hint">No enabled trusted skills in this project.</p>{/each}
        </fieldset>
        <fieldset class="field"><legend>Stored secret references</legend>
          <p class="note warn slim">Granting a reference lets this profile use its stored credential in commands. This page does not show secret values.</p>
          {#each choices?.secret_refs ?? [] as name (name)}
            <label class="check"><input type="checkbox" value={name} bind:group={draft.secret_refs} /> {name}</label>
          {:else}<p class="hint">No stored secret references in this project.</p>{/each}
        </fieldset>
      {/if}
      {#if conflict}{#key conflict}<EditConflict what="profile" save="Save profile" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
      <div class="cluster"><button class="btn primary" disabled={ui.busy || !!required || !!nameProblem || !!permissionProblem || !!assignment.problem}>Save profile</button>
        <button type="button" class="btn" onclick={close}>Cancel</button></div>
    </form>
  </section>
{/if}
