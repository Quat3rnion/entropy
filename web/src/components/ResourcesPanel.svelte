<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  // Resource guard (t_07e2ebac): FIFO slots for builds, the GPU and custom resources. GET /api/resources is the source of truth; every write returns
  // the same snapshot, which replaces the shown one. Admin and Owner change capacities, settings and custom resources and cancel tickets; other roles
  // read. Names and tickets come from the snapshot, never from typed IDs.
  import InfoNote from './InfoNote.svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import RoleNeed from './RoleNeed.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import {onMount} from 'svelte';
  import {ui, submit, cards, cardChoices, selectCard, refreshSessions, refreshRuns} from '../lib/store.svelte.js';
  import {blockOf} from '../lib/auth.js';
  import {api, put, del, post, enc} from '../lib/api.js';
  import {relTime, shortId} from '../lib/format.js';
  import {snapshotOf, sourceText, slotNoun, capacityProblem, nameProblem, settingsProblems, settingsPayload, settingsDraft, settingsChanged, decreaseText, queueText,
    usage, duration, secondsBetween, TIME_BOUNDS, SETTING_LABEL, parseCommands, CAPACITY} from '../lib/resources.js';

  let snap = $state(null), err = $state(''), status = $state(0), loading = $state(false), loadedAt = $state(0);
  let caps = $state({}), capErr = $state({}), capSaved = $state({}), pendingDecrease = $state(null);
  // base holds the saved settings that the draft started from. A poll does not move it while the draft has edits.
  let draft = $state(null), base = $state.raw(null), conflict = $state.raw(null), setErr = $state(''), setSaved = $state('');
  let newName = $state(''), newCap = $state('1'), addErr = $state(''), addSaved = $state(''), rowMsg = $state({});

  // Writes need a signed-in Admin or Owner also while optional sign-in is off (the routes are marked signed_in); reads follow Viewer rules.
  const writeNeed = (m, p) => blockOf(ui.auth, m, p, {signedIn: true});
  const capNeed = $derived(writeNeed('PUT', '/resources/name'));
  const setNeed = $derived(writeNeed('PUT', '/resources/settings'));
  const delNeed = $derived(writeNeed('DELETE', '/resources/name'));
  const cancelNeed = $derived(writeNeed('POST', '/resources/tickets/ticket/cancel'));
  // A missing session is said once, in the banner with its Open Access button; a missing role is said next to each control.
  const inline = n => (n && n !== 'sign-in' ? n : '');
  const missing = $derived(status === 404);
  const problems = $derived(draft ? settingsProblems(draft) : {});
  const dirty = $derived(draft && base ? settingsChanged(draft, base) : false);
  const names = $derived((snap?.resources ?? []).map(r => r.name));
  const addProblem = $derived(newName.trim() ? nameProblem(newName, names) || capacityProblem(newCap) : '');
  onMount(() => registerDraft({scope: 'view', label: 'resource settings', dirty: () => !!snap && (dirty || !!newName.trim() || snap.resources.some(r => r.name in caps && caps[r.name] !== String(r.capacity))),
    discard: () => { restart(); newName = ''; for (const r of snap.resources) caps[r.name] = String(r.capacity); }}));

  function restart() { base = snap.settings; draft = settingsDraft(snap.settings); conflict = null; }
  const useNewer = () => { if (allowDiscard({label: 'resource settings', dirty: () => dirty, discard: () => {}})) { draft = settingsDraft(base); conflict = null; } };
  function take(data, {keepDraft = false} = {}) {
    const s = snapshotOf(data);
    if (!s) { err = 'The controller answered with a body that is not a resource snapshot.'; return; }
    // A field the operator has not edited follows the controller; an edited one keeps its text.
    const before = Object.fromEntries((snap?.resources ?? []).map(r => [r.name, String(r.capacity)]));
    const untouchedSettings = !draft || !base || !settingsChanged(draft, base);
    snap = s; err = ''; status = 200; loadedAt = Date.now();
    for (const r of s.resources) if (!keepDraft || !(r.name in caps) || caps[r.name] === before[r.name]) caps[r.name] = String(r.capacity);
    if (!keepDraft || untouchedSettings) restart();
  }
  async function load(quiet = false) {
    if (!quiet) { loading = true; capErr = {}; pendingDecrease = null; }
    try { take(await api('/resources', {cache: 'no-store'}), {keepDraft: quiet}); }
    catch (e) { err = e.message; status = e.status ?? 0; if (!quiet) snap = null; }
    finally { loading = false; }
  }
  onMount(() => {
    load(); refreshSessions(); refreshRuns();
    const t = setInterval(() => { if (document.visibilityState === 'visible' && !ui.busy && !pendingDecrease) load(true); }, 5000);
    return () => clearInterval(t);
  });

  // Names for the owner of a ticket: the card title, the session goal or agent, else a short ID that says what it is.
  const cardTitle = id => cards().find(c => c.id === id)?.title ?? cardChoices().find(c => c.id === id)?.title ?? '';
  const sessionLabel = id => { const s = (ui.sessions ?? []).find(x => x.id === id); return s ? (s.title || s.goal || s.agent || '') : ''; };
  // The run list holds only the newest closed runs. The run of an older ticket is read by its ID, one time for each ID. Only a card has a worker run.
  let olderRuns = $state({});
  const askedRuns = new Set();
  const runOf = id => (ui.runs ?? []).find(r => r.id === id) ?? olderRuns[id] ?? null;
  $effect(() => {
    if (!snap || !ui.runs) return;
    for (const t of snap.resources.flatMap(r => [...r.holders, ...r.queue, ...r.history])) {
      if (!t.runId || !t.cardId || askedRuns.has(t.runId) || ui.runs.some(r => r.id === t.runId)) continue;
      askedRuns.add(t.runId);
      api(`/runs/${enc(t.runId)}`).then(run => { olderRuns[t.runId] = run; }, () => { /* the short ID stays */ });
    }
  });
  function openSession(id) { ui.session = id; ui.view = 'sessions'; }
  function openCard(id) { ui.view = 'board'; selectCard(id); }

  async function write(fn, ok, target) { let out = null; const done = await submit(async () => { out = await fn(); take(out, {keepDraft: true}); return out; }, ok, target); return done ? out : null; }

  function askCapacity(r) {
    const raw = caps[r.name], p = capacityProblem(raw); capErr[r.name] = p; capSaved[r.name] = '';
    if (p || capNeed) return;
    const next = Number(raw);
    if (next === r.capacity) return;
    if (next < r.capacity) { pendingDecrease = {name: r.name, next, text: decreaseText(r, next)}; return; }
    saveCapacity(r.name, next);
  }
  async function saveCapacity(name, next) {
    pendingDecrease = null;
    const ok = await write(() => put(`/resources/${enc(name)}`, {capacity: next}), `${name}: capacity is now ${next}.`, name);
    if (ok) { capSaved[name] = `Capacity is now ${next}.`; caps[name] = String(next); } else capErr[name] = ui.failure;
  }
  async function addResource() {
    addErr = ''; addSaved = '';
    const name = newName.trim(), p = nameProblem(name, names) || capacityProblem(newCap); if (p) { addErr = p; return; }
    const ok = await write(() => put(`/resources/${enc(name)}`, {capacity: Number(newCap)}), `Resource ${name} added with capacity ${Number(newCap)}.`, name);
    if (ok) { addSaved = `Resource ${name} added.`; newName = ''; newCap = '1'; } else addErr = ui.failure;
  }
  async function removeResource(r) {
    const ok = await write(() => del(`/resources/${enc(r.name)}`), `Resource ${r.name} removed.`, r.name);
    if (!ok) rowMsg[r.name] = ui.failure;
  }
  async function cancelTicket(r, t) {
    const ok = await write(() => post(`/resources/tickets/${enc(t.id)}/cancel`, {}), `Ticket on ${r.name} canceled.`, r.name);
    rowMsg[r.name] = ok ? '' : ui.failure;
  }
  async function saveSettings() {
    setErr = ''; setSaved = '';
    if (Object.keys(problems).length || setNeed || !dirty) return;
    const body = settingsPayload(draft);
    const fromBody = b => settingsDraft({...b});
    const ok = await write(async () => {
      try {
        const done = await saveOver({what: 'resource guard', form: fromBody(body), original: settingsDraft(base), write: () => put('/resources/settings', body),
          read: async () => { const row = await api('/resources', {cache: 'no-store'}); return {form: settingsDraft(snapshotOf(row).settings), row}; }});
        return done.result ?? done.stored.row;
      } catch (e) {
        if (e.newer) { take(e.newer.row, {keepDraft: true}); base = snap.settings; draft = e.newer.form; conflict = conflictRows(e.newer.changes, SETTING_LABEL); }
        throw e;
      }
    }, 'Resource guard settings saved.', 'resource guard');
    if (ok) { restart(); setSaved = 'Saved. New tickets use these values.'; } else setErr = ui.failure;
  }
  const ends = iso => { const s = (Date.parse(iso) - ui.now) / 1000; return Number.isFinite(s) ? (s > 0 ? `in ${duration(s)}` : 'now') : 'not reported'; };
  const when = iso => (iso ? relTime(iso, ui.now) : 'not reported');
</script>

{#snippet source(src, env = '')}
  <span class="badge plain src" data-source={src || 'unknown'} title={env ? `Seeded from ${env}` : undefined}>{sourceText(src)}{#if src === 'env' && env}: <code>{env}</code>{/if}</span>
{/snippet}

{#snippet owner(t)}
  {@const title = t.cardId ? cardTitle(t.cardId) : ''}{@const sl = t.sessionId ? sessionLabel(t.sessionId) : ''}{@const run = t.runId ? runOf(t.runId) : null}
  <span class="owner" data-owner>
    {#if t.cardId}<button type="button" class="link" data-owner-card onclick={() => openCard(t.cardId)}>{title || `card ${shortId(t.cardId)}`}</button>
    {:else if t.sessionId}<button type="button" class="link" data-owner-session onclick={() => openSession(t.sessionId)}>{sl || `session ${shortId(t.sessionId)}`}</button>
    {:else if t.runId}<span>run {shortId(t.runId)}</span>
    {:else}<span class="faint">owner not reported</span>{/if}
    {#if t.cardId && t.sessionId}<span class="cell-sub">session: <button type="button" class="link" onclick={() => openSession(t.sessionId)}>{sl || shortId(t.sessionId)}</button></span>{/if}
    {#if t.runId && (t.cardId || t.sessionId)}<span class="cell-sub">run {shortId(t.runId)}{run?.worker ? `, ${run.worker}` : ''}</span>{/if}
  </span>
{/snippet}

<div class="stack" data-resources>
  <p class="hint">Agents take a slot before a build, a GPU job or a custom resource job, and wait in line when all slots are in use.<InfoNote topic="the resource guard"><b>How it works.</b> Each resource has a number of slots. A run gets a ticket; tickets are served first in, first out. A shell command that matches a build command takes a build slot automatically. Agents can also ask for a slot with the <code>resource_*</code> tools. The quiet host is an exclusive build ticket: it waits until current holders finish and then keeps all build slots. Slots are released when the run ends, also after a crash or a controller restart.</InfoNote></p>

  {#if capNeed || setNeed}<p class="note info slim" role="status" data-resources-readonly>{#if ui.auth.principal}Signed in as <b>{ui.auth.principal.name}</b> ({ui.auth.principal.role}). {/if}You can read the resource guard. Changes need a signed-in Admin or Owner, also when sign-in is off.<RoleNeed role="admin" need={capNeed || setNeed} what="resource guard changes" /></p>{/if}

  <section class="panel" aria-labelledby="rg-h">
    <header><h2 id="rg-h">Resources {#if snap}<span class="count" data-resources-count>{snap.resources.length}</span>{/if}</h2>
      <span class="cluster">{#if loadedAt}<span class="faint xs" data-resources-age>Updated {relTime(new Date(loadedAt).toISOString(), ui.now)}</span>{/if}<button class="btn small" disabled={loading} onclick={() => load()}>Refresh</button></span></header>
    <div class="body">
      {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-resources-error>{missing ? 'This controller has no resource guard (HTTP 404). Update the controller to use it. ' : 'The resources could not be read. '}{err}</p>
      {:else if !snap}<p class="hint" role="status">Loading resources...</p>
      {:else if !snap.resources.length}<div class="empty left" data-resources-empty><h3>No resources reported</h3><p>The controller returned no resources. The builtin build and gpu resources should always be present; check the controller version.</p></div>
      {:else}
        <ul class="plain stack" aria-label="Resources">
          {#each snap.resources as r (r.name)}
            {@const u = usage(r)}{@const cp = capErr[r.name] || (caps[r.name] !== String(r.capacity) ? capacityProblem(caps[r.name]) : '')}
            <li class="res" data-resource={r.name}>
              <div class="res-head">
                <h3 class="res-name"><code>{r.name}</code>{#if r.builtin}<span class="badge plain">builtin</span>{:else}<span class="badge plain">custom</span>{/if}</h3>
                <span class="badge" data-tone={u.waiting ? 'warn' : u.held ? 'info' : 'ok'} data-resource-usage><span class="shape" aria-hidden="true"></span>{u.held} of {r.capacity} in use{u.exclusive ? ', quiet host' : ''}, {u.waiting} waiting</span>
              </div>
              <form class="res-cap" aria-label="Capacity of {r.name}" onsubmit={e => { e.preventDefault(); askCapacity(r); }}>
                <label class="field"><span>Capacity <span class="faint">({slotNoun(r.name)}s at the same time)</span></span>
                  <input type="text" inputmode="numeric" pattern="[0-9]*" bind:value={caps[r.name]} oninput={() => { capErr[r.name] = ''; capSaved[r.name] = ''; pendingDecrease = null; }} disabled={!!capNeed || ui.busy} aria-invalid={cp ? 'true' : undefined} aria-describedby={`cap-src-${r.name}${cp ? ` cap-problem-${r.name}` : ''}`} data-capacity-input></label>
                <button class="btn small" disabled={!!capNeed || ui.busy || !!cp || caps[r.name] === String(r.capacity)} data-capacity-save>Save capacity</button>
                {#if !r.builtin}<ConfirmButton small label="Remove {r.name}" confirmLabel="Confirm remove" disabled={!!delNeed || ui.busy || u.held + u.waiting > 0} onconfirm={() => removeResource(r)} />{/if}
                <RoleNeed role="admin" need={inline(capNeed)} what="capacity changes" />
              </form>
              <p class="hint xs" id="cap-src-{r.name}" data-capacity-source>Current {r.capacity}, from {@render source(r.capacitySource, r.capacitySource === 'env' ? snap.settingsEnv?.[r.name] ?? '' : '')}{#if r.builtin} Builtin resources cannot be removed.{:else if u.held + u.waiting > 0} You can remove it when no ticket holds or waits for it.{/if}</p>
              {#if cp}<p class="hint xs bad-t" id="cap-problem-{r.name}" role="status" data-problem>{cp}</p>{/if}
              {#if pendingDecrease?.name === r.name}
                <Dialog title="Lower capacity: {r.name}?" onclose={() => pendingDecrease = null}>
                  <div class="stack" data-capacity-confirm>
                    <p class="note warn">{pendingDecrease.text}</p>
                    <div class="cluster"><button class="btn small danger" disabled={!!capNeed || ui.busy} onclick={() => saveCapacity(r.name, pendingDecrease.next)} data-capacity-confirm-yes>Lower to {pendingDecrease.next}</button><button class="btn small" data-autofocus onclick={() => pendingDecrease = null} data-capacity-confirm-no>Keep {r.capacity}</button></div>
                  </div>
                </Dialog>
              {/if}
              {#if capSaved[r.name]}<p class="faint xs" role="status" data-capacity-saved>{capSaved[r.name]}</p>{/if}
              {#if rowMsg[r.name]}<p class="note bad" role="alert" data-resource-row-error>{rowMsg[r.name]}</p>{/if}

              <div class="tickets">
                <h4 class="eyebrow">Holders</h4>
                {#if !r.holders.length}<p class="hint xs" data-holders-empty>No work holds a {slotNoun(r.name)}.</p>
                {:else}<ul class="plain stack tight" aria-label="Holders of {r.name}">{#each r.holders as t (t.id)}
                  <li class="ticket" data-ticket={t.id} data-ticket-state="held">{@render owner(t)}
                    <span class="cell-sub">{t.state === 'stopping' ? 'stopping: cancel requested, the command is cleaning up and still holds the slot, ' : ''}{t.exclusive ? 'exclusive (quiet host), ' : ''}held since {when(t.grantedAt)}{t.deadline ? `, hold ends ${ends(t.deadline)}` : ''}</span>
                    <span class="t-act"><ConfirmButton small label="Cancel ticket" confirmLabel="Confirm cancel" disabled={!!cancelNeed || ui.busy || t.state === 'stopping'} onconfirm={() => cancelTicket(r, t)} /></span></li>{/each}</ul>{/if}
                <h4 class="eyebrow">Queue</h4>
                {#if !r.queue.length}<p class="hint xs" data-queue-empty>Nothing waits.</p>
                {:else}<ol class="plain stack tight" aria-label="Queue of {r.name}">{#each r.queue as t (t.id)}
                  <li class="ticket" data-ticket={t.id} data-ticket-state="queued">{@render owner(t)}
                    <span class="cell-sub" data-queue-text>{queueText(t) || 'position not reported'}{t.exclusive ? ', exclusive (quiet host)' : ''}, waiting since {when(t.createdAt)}</span>
                    <span class="t-act"><ConfirmButton small label="Cancel ticket" confirmLabel="Confirm cancel" disabled={!!cancelNeed || ui.busy} onconfirm={() => cancelTicket(r, t)} /></span></li>{/each}</ol>{/if}
                {#if inline(cancelNeed) && (r.holders.length || r.queue.length)}<RoleNeed role="admin" need={inline(cancelNeed)} what="canceling a ticket" />{/if}
                <details class="hist"><summary class="xs">Recent history ({r.history.length})</summary>
                  {#if !r.history.length}<p class="hint xs" data-history-empty>No ended tickets are recorded.</p>
                  {:else}<ul class="plain stack tight" aria-label="History of {r.name}">{#each r.history as t (t.id)}
                    {@const waited = secondsBetween(t.createdAt, t.grantedAt)}{@const held = secondsBetween(t.grantedAt, t.endedAt)}
                    <li class="ticket" data-ticket={t.id} data-ticket-state={t.state}>{@render owner(t)}
                      <span class="cell-sub"><span class="badge plain">{t.state || 'state not reported'}</span> ended {when(t.endedAt)}{waited !== null ? `, waited ${duration(waited)}` : ''}{held !== null ? `, held ${duration(held)}` : ''}{t.reason ? `. ${t.reason}` : ''}</span></li>{/each}</ul>{/if}
                </details>
              </div>
            </li>
          {/each}
        </ul>

        <form class="add" aria-labelledby="add-h" onsubmit={e => { e.preventDefault(); addResource(); }}>
          <h3 id="add-h" class="eyebrow">Add a custom resource</h3>
          <div class="add-row">
            <label class="field"><span>Name</span><input bind:value={newName} autocomplete="off" spellcheck="false" maxlength="40" placeholder="e.g. license-server" disabled={!!capNeed || ui.busy} aria-invalid={addProblem ? 'true' : undefined} data-add-name></label>
            <label class="field"><span>Capacity</span><input type="text" inputmode="numeric" pattern="[0-9]*" bind:value={newCap} disabled={!!capNeed || ui.busy} data-add-capacity></label>
            <button class="btn small primary" disabled={!!capNeed || ui.busy || !newName.trim() || !!addProblem} data-add-save>Add resource</button>
            <RoleNeed role="admin" need={inline(capNeed)} what="adding a resource" />
          </div>
          <p class="hint xs">Lowercase letters, digits and hyphens, 1 to 40 characters, starting with a letter. Agents name it in <code>resource_acquire</code> and <code>resource_run</code>.</p>
          {#if addProblem}<p class="hint xs bad-t" data-problem>{addProblem}</p>{/if}
          {#if addErr}<p class="note bad" role="alert" data-add-error>{addErr}</p>{:else if addSaved}<p class="faint xs" role="status" data-add-saved>{addSaved}</p>{/if}
        </form>
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="rgs-h">
    <header><h2 id="rgs-h">Guard settings</h2></header>
    <div class="body">
      {#if err}<p class="hint">The settings are not available: {missing ? 'this controller has no resource guard.' : 'the read failed.'}</p>
      {:else if !snap}<p class="hint" role="status">Loading settings...</p>
      {:else if !snap.settings || !draft}<p class="note warn" role="status" data-settings-missing>This controller does not report resource guard settings. Update the controller to change them here.</p>
      {:else}
        <form class="form settings" onsubmit={e => { e.preventDefault(); saveSettings(); }} data-resource-settings>
          <fieldset disabled={!!setNeed || ui.busy}>
            <legend class="sr">Resource guard settings</legend>
            <label class="check" data-setting="quiet_enabled"><input type="checkbox" bind:checked={draft.quiet_enabled}> <span>Allow the quiet host <span class="faint">(an exclusive build ticket that keeps all build slots)</span></span></label>
            <p class="hint xs">{@render source(snap.settingsSource.quiet_enabled)} Current: {snap.settings.quiet_enabled ? 'on' : 'off'}.</p>

            <label class="field" data-setting="build_commands"><span>{SETTING_LABEL.build_commands} <span class="faint">(one command prefix per line)</span></span>
              <textarea rows="5" bind:value={draft.build_commands} spellcheck="false" aria-invalid={problems.build_commands ? 'true' : undefined} aria-describedby="bc-help"></textarea></label>
            <p class="hint xs" id="bc-help">A shell command that starts with one of these takes a build slot before it runs. {@render source(snap.settingsSource.build_commands, snap.settingsEnv?.build_commands ?? '')} {parseCommands(draft.build_commands).length ? '' : 'An empty list turns off automatic build detection.'}</p>
            {#if problems.build_commands}<p class="hint xs bad-t" data-problem>{problems.build_commands}</p>{/if}

            <div class="times">
              {#each Object.keys(TIME_BOUNDS) as k (k)}
                {@const [lo, hi] = TIME_BOUNDS[k]}{@const n = Number(draft[k])}
                <div data-setting={k}>
                  <label class="field"><span>{SETTING_LABEL[k]} <span class="faint">(seconds, {lo} to {hi})</span></span>
                    <input type="text" inputmode="numeric" pattern="[0-9]*" bind:value={draft[k]} aria-invalid={problems[k] ? 'true' : undefined} aria-describedby="hs-{k}"></label>
                  <p class="hint xs" id="hs-{k}">{#if !problems[k] && Number.isFinite(n)}{duration(n)}. {/if}{@render source(snap.settingsSource[k])} Current: {duration(snap.settings[k]) || 'not reported'}.</p>
                  {#if problems[k]}<p class="hint xs bad-t" data-problem>{problems[k]}</p>{/if}
                </div>
              {/each}
            </div>
            <p class="hint xs"><InfoNote topic="the time settings"><b>Default hold time</b>: how long a slot is held when the agent does not ask for a time. <b>Maximum hold time</b>: the longest hold; after it the controller stops the command (TERM, then KILL) and frees the slot. <b>Maximum wait</b>: a ticket that waits longer expires and the call fails with a clear error. <b>Backfill limit</b>: a short job may use a free slot ahead of a waiting exclusive ticket only when it fits in this time; 0 turns backfill off.</InfoNote> Changes apply to new tickets. Current holders keep their hold time.</p>
          </fieldset>
          {#if conflict}{#key conflict}<EditConflict what="resource guard" save="Save settings" rows={conflict} disabled={ui.busy} onuse={useNewer} />{/key}{/if}
          <div class="cluster">
            <button class="btn primary small" disabled={!!setNeed || ui.busy || !dirty || Object.keys(problems).length > 0} data-settings-save>Save settings</button>
            <button type="button" class="btn small ghost" disabled={!!setNeed || ui.busy || !dirty} onclick={() => { restart(); setErr = ''; }} data-settings-reset>Discard changes</button>
            <RoleNeed role="admin" need={inline(setNeed)} what="the resource guard settings" />
          </div>
          {#if setErr}<p class="note bad" role="alert" data-settings-error>{setErr}</p>{:else if setSaved}<p class="faint xs" role="status" data-settings-saved>{setSaved}</p>{/if}
        </form>
      {/if}
    </div>
  </section>
</div>

<style>
  .res { border: 1px solid var(--line); border-radius: var(--radius, 6px); padding: var(--s-3); display: grid; gap: var(--s-2); min-width: 0; }
  .res-head { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: var(--s-2); }
  .res-name { display: flex; align-items: center; gap: var(--s-2); margin: 0; font-size: var(--fs-md, 1rem); }
  .res-cap, .add-row { display: flex; flex-wrap: wrap; align-items: flex-end; gap: var(--s-2); }
  .res-cap .field input, .add-row .field input[inputmode="numeric"] { width: 7rem; }
  .add-row .field:first-child { flex: 1 1 14rem; }
  .tickets { display: grid; gap: var(--s-1); min-width: 0; }
  .tickets h4 { margin: var(--s-2) 0 0; }
  .ticket { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 2px var(--s-2); align-items: center; padding: var(--s-1) 0; border-top: 1px solid var(--line); }
  .ticket .cell-sub { grid-column: 1; }
  .t-act { grid-column: 2; grid-row: 1 / span 2; }
  .owner { display: flex; flex-wrap: wrap; gap: 2px var(--s-2); min-width: 0; overflow-wrap: anywhere; }
  .hist summary { cursor: pointer; margin-top: var(--s-2); }
  .add { border-top: 1px solid var(--line); margin-top: var(--s-3); padding-top: var(--s-3); display: grid; gap: var(--s-2); }
  .settings fieldset { border: 0; padding: 0; margin: 0; display: grid; gap: var(--s-2); min-width: 0; }
  .times { display: grid; grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr)); gap: var(--s-3); }
  .times input { width: 100%; max-width: 12rem; }
  .src { white-space: normal; }
  @media (max-width: 480px) { .ticket { grid-template-columns: minmax(0, 1fr); } .t-act { grid-column: 1; grid-row: auto; } }
</style>
