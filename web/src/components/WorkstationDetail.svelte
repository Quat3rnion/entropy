<script>
  import {onDestroy} from 'svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import Dialog from './Dialog.svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import Tabs from './Tabs.svelte';
  import ViewIcon from './ViewIcon.svelte';
  import {api, post, outcomeUnknown} from '../lib/api.js';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import {shortId, redactText} from '../lib/format.js';
  import {mapWorkstationSnapshots, restoreRequestId, restoreAnswered, restoreUnconfirmed, workstationPath, fmtBytes, pctText,
    resetPartsFor, defaultPart, resetPart, exitText, exitTone} from '../lib/workstations.js';

  // The parent keys this inspector by project and agent, not by the response object.
  let {w, project, revision, load} = $props();
  let section = $state('overview'), choice = $state(''), message = $state(''), failure = $state('');
  let snapshots = $state(null), snapshotError = $state(''), snapshotRevision = $state(0);
  let confirm = $state(null), running = $state(''), unknown = $state('');
  // The controller stops each archive program after 30 seconds. Wait longer than the controller does.
  const WRITE_TIMEOUT = 120000;
  let active = true;
  onDestroy(() => { active = false; });
  const tabs = $derived([
    {id:'overview', label:'Overview'}, {id:'terminals', label:'Terminals', count:w.terminalCount},
    {id:'snapshots', label:'Snapshots'}, {id:'maintenance', label:'Maintenance'}
  ]);
  const path = op => workstationPath(project, w.agent, op);
  const resetNeed = $derived(need('POST', path('reset')));
  const snapNeed = $derived(need('POST', path('snapshot')));
  const pruneNeed = $derived(need('POST', path('prune')));
  const listNeed = $derived(need('GET', path('snapshots')));
  const restoreNeed = $derived(need('POST', path('snapshots/restore')));
  const part = $derived(resetPart(w.overlay_available === false ? 'home' : choice || defaultPart(w)));
  const canConfirm = $derived(!ui.busy && (confirm?.op === 'reset'
    ? !resetNeed && confirm.part.value === part.value
    : !restoreNeed && snapshots?.some(s => s.scope && s.id === confirm?.id)));

  function confirmAction() {
    if (!confirm || !canConfirm) return;
    const action = confirm;
    confirm = null;
    if (action.op === 'reset') perform('reset', 'Reset', {part:action.part.value}, `${action.part.label} of ${w.agent} reset.`, `${action.part.label} of the workstation of ${w.agent} reset.`);
    else perform('snapshots/restore', 'Restore', {id:action.id, request_id:restoreRequestId(project, w.agent, action.id)}, `Snapshot restored: ${action.id}`, `Snapshot of the workstation of ${w.agent} restored.`);
  }

  $effect(() => {
    revision; snapshotRevision;
    if (section !== 'snapshots' || listNeed) return;
    let cancelled = false;
    snapshots = null; snapshotError = '';
    api(path('snapshots')).then(data => {
      if (!cancelled) snapshots = mapWorkstationSnapshots(data);
    }).catch(e => {
      if (!cancelled) snapshotError = e.status === 404 ? 'Snapshot list is not available for this workstation.' : `Could not read snapshots: ${e.message}`;
    });
    return () => { cancelled = true; };
  });

  function perform(op, label, body, success, receipt) {
    const url = path(op);
    const agent = w.agent, restore = op === 'snapshots/restore';
    message = failure = unknown = '';
    return submit(async () => {
      let response;
      running = label;
      try {
        response = await post(url, body, WRITE_TIMEOUT);
        if (restore) restoreAnswered(project, agent, body.id);
      } catch (e) {
        if (outcomeUnknown(e)) {
          if (restore) restoreUnconfirmed(project, agent, body.id, body.request_id);
          unknown = `The result of ${label} is not known. ${e.message}${restore ? ' If you restore this snapshot again, the panel sends the same request, and the controller does not run it twice.' : ''}`;
          // Show what the controller has now. This sends no write.
          if (active && project === ui.project) { snapshotRevision++; await load(); }
          throw e;
        }
        // "In use" can be this same restore, so an unconfirmed request keeps its ID.
        const recorded = restore && e.status === 409 && /already recorded/.test(e.message);
        if (restore && (recorded || e.status !== 409)) restoreAnswered(project, agent, body.id);
        if (recorded) {
          message = RECORDED; snapshotRevision++; await load();
          return {recorded: true};
        }
        failure = `${label} failed: ${e.message}`; throw e;
      } finally { running = ''; }
      if (project !== ui.project) return;
      if (!active) {
        if (op !== 'snapshot') await load();
        return;
      }
      if (op === 'snapshot') {
        message = typeof response?.id === 'string' && response.id ? `Snapshot taken: ${response.id}` : 'The controller took a snapshot but returned no ID.';
        snapshotRevision++;
      } else {
        message = success;
        await load();
      }
    }, r => (r?.recorded ? RECORDED : receipt), w.agent);
  }
  const RECORDED = 'The controller already has a record of this restore request. It did not run it again. Check the files of the workstation.';
</script>

<section class="stack" data-inspector={w.agent} aria-labelledby="ws-agent">
  <div class="between">
    <div class="cluster identity">
      <span class="monitor"><ViewIcon name="workstations" /></span>
      <div>
        <h3 id="ws-agent">{w.agent}</h3>
        {#if w.overlay_available === false}
          <span class="badge wrap" data-tone="warn" data-ws-fallback>Overlay unavailable: sandbox fallback</span>
          <InfoNote topic="the sandbox fallback">Only the home persists. The plain sandbox does not keep installs under <code>/usr/local</code> or <code>/opt</code>. Reset overlay has nothing to remove.</InfoNote>
        {:else}<span class="hint">{w.overlay_available ? 'Overlay available' : 'Overlay status unknown'}</span>{/if}
      </div>
    </div>
    <div class="cluster">
      <button class="btn primary" disabled={!!snapNeed || ui.busy}
        onclick={() => perform('snapshot', 'Snapshot', {}, '', `Snapshot of the workstation of ${w.agent} taken.`)}>Take snapshot</button>
      <RoleNeed need={snapNeed} what="snapshot" />
    </div>
  </div>
  {#if w.q.tone === 'warn' || w.q.tone === 'bad'}
    <p class="note slim {w.q.tone}" data-quota-warning>{w.q.tone === 'bad' ? 'The workstation is almost full: commands that write files may fail.' : 'The workstation uses 80% or more of its quota.'} Use Prune caches in Maintenance to free space.</p>
  {/if}
  <div class="sections">
    <Tabs {tabs} bind:value={section} label="Workstation sections" idPrefix="ws" />
  </div>
  {#if running}<p class="note info slim" role="status" data-ws-running>{running} is in progress. A large home can take a minute. The controller continues if you leave this page.</p>{/if}
  {#if unknown}<p class="note warn slim" role="status" data-ws-unknown>{unknown}</p>{/if}
  {#if failure}<p class="note bad slim" role="alert" data-row-error>{failure}</p>{/if}
  {#if message}<p class="note ok slim" role="status" data-ws-snapshot={message.startsWith('Snapshot taken:') || undefined} data-ws-done>{message}</p>{/if}
  <div class="stack" role="tabpanel" id="ws-panel" aria-labelledby="ws-{section}" tabindex="0">
    {#if section === 'overview'}
      <div class="storage stack tight" data-quota-state={w.q.state}>
        <div class="between">
          <h4>Disk use</h4>
          <span class="num">{#if w.q.state === 'known'}<b>{fmtBytes(w.q.used)}</b> of {fmtBytes(w.q.quota)} · {pctText(w.q.pct)}{:else if w.q.state === 'no_quota'}<b>{fmtBytes(w.q.used)}</b> · no quota reported{:else}unknown{/if}</span>
        </div>
        {#if w.q.state === 'known'}
          <div class="usage bar" role="meter" aria-label="Disk use of {w.agent}" aria-valuemin="0" aria-valuemax={w.q.quota}
            aria-valuenow={Math.min(w.q.used, w.q.quota)} aria-valuetext="{fmtBytes(w.q.used)} of {fmtBytes(w.q.quota)}, {pctText(w.q.pct)}">
            <span class="home" style:width="{100 * w.home / Math.max(w.q.used, w.q.quota)}%"></span>
            <span class="overlay" style:width="{100 * w.overlay / Math.max(w.q.used, w.q.quota)}%"></span>
          </div>
        {/if}
        <dl class="breakdown">
          <div><dt><i class="home"></i>Home</dt><dd data-ws-home>{fmtBytes(w.home)}</dd></div>
          <div><dt><i class="overlay"></i>Overlay</dt><dd data-ws-overlay>{fmtBytes(w.overlay)}</dd></div>
          {#if w.q.state === 'known'}<div><dt>Available</dt><dd>{fmtBytes(Math.max(0, w.q.quota - w.q.used))}</dd></div>{/if}
        </dl>
      </div>
      <div class="stack tight">
        <div class="between">
          <h4>Recorded terminals</h4>
          {#if w.terminals.length}<button class="link" onclick={() => section = 'terminals'}>Inspect terminals</button>{/if}
        </div>
        {#each w.terminals as t}
          <div class="summary-row">
            <code>{t.name}</code><code class="hint">{t.lastCommand ? redactText(t.lastCommand) : 'No command recorded'}</code>
            {@render status(t)}
          </div>
        {:else}{@render noTerminals()}{/each}
      </div>
    {:else if section === 'terminals'}
      <ul class="plain ws-terms">
        {#each w.terminals as t, i (JSON.stringify([t.session, t.name, i]))}
          <li class="ws-term" data-terminal={t.name}>
            <div class="ws-term-head">
              <ViewIcon name="sessions" /><code class="ws-tname">{t.name}</code>
              {#if t.session}<button class="link" data-ws-session={t.session} title={t.session} aria-label="Open session {t.session}" onclick={() => { ui.session = t.session; ui.view = 'sessions'; }}>session {shortId(t.session)}</button>{:else}<span class="hint">no session</span>{/if}
              <span class="grow"></span>{@render status(t)}
            </div>
            <dl class="kv small-kv">
              <dt>Folder</dt><dd><code>{t.cwd ? redactText(t.cwd) : 'unknown'}</code></dd>
              <dt>Environment</dt><dd data-ws-env>{t.envCount === null ? 'unknown' : t.envCount === 0 ? 'no changes' : `${t.envCount} ${t.envCount === 1 ? 'change' : 'changes'}`}</dd>
              <dt>Python venv</dt><dd><code>{t.venv ? redactText(t.venv) : 'none'}</code></dd>
              <dt>Last command</dt><dd><code data-ws-last>{t.lastCommand ? redactText(t.lastCommand) : 'none'}</code></dd>
            </dl>
            {#if t.recent.length}
              <details class="disclosure flat ws-recent"><summary>Recent commands <span class="count">{t.recent.length}</span></summary>
                <div class="dbody"><ol class="ws-cmds" aria-label="Recent commands in terminal {t.name}">{#each t.recent as command}<li><code>{redactText(command)}</code></li>{/each}</ol></div>
              </details>
            {/if}
          </li>
        {:else}<li>{@render noTerminals()}</li>{/each}
      </ul>
    {:else if section === 'snapshots'}
      <p class="hint">Snapshots keep the home and overlay on the controller host. Restoring a snapshot replaces both and discards later changes.</p>
      {#if listNeed}
        <div class="cluster"><span class="hint">You cannot view snapshots with your current role.</span><RoleNeed need={listNeed} what="view snapshots" /></div>
      {:else if snapshotError}
        <div class="note warn" role="status">{snapshotError} <button class="btn small" onclick={() => snapshotRevision++}>Retry</button></div>
      {:else if !snapshots}<p class="hint" role="status">Loading snapshots…</p>
      {:else if !snapshots.length}<p class="hint">No snapshots for this workstation.</p>
      {:else}
        <ul class="plain" aria-label="Snapshots of {w.agent}">
          {#each snapshots as s (s.id)}
            <li class="between snapshot" data-ws-snapshot-row>
              <div class="stack tight">
                <strong>{#if s.created}<time datetime={s.created}>{new Date(s.created).toLocaleString()}</time>{:else}Unknown time{/if}</strong>
                <span class="hint">{fmtBytes(s.size)} · {s.scope || 'Unknown scope'}</span>
                <code>{s.id}</code>
              </div>
              <div class="cluster">
                <button class="btn small danger" disabled={!!restoreNeed || ui.busy || !s.scope} onclick={() => confirm = {op:'restore', id:s.id}}>Restore snapshot</button>
                <RoleNeed need={restoreNeed} what="restore snapshot" />
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    {:else}
      <div class="stack tight">
        <h4>Package caches</h4>
        <p class="hint" data-ws-prune-hint>Prune caches removes the Cargo, npm and pip caches from the home. Tools download them again when they need them.</p>
        <div class="cluster">
          <ConfirmButton label="Prune caches" confirmLabel="Confirm prune caches" disabled={!!pruneNeed || ui.busy}
            onconfirm={() => perform('prune', 'Prune', {}, `Caches of ${w.agent} removed.`, `Caches of the workstation of ${w.agent} removed.`)} />
          <RoleNeed need={pruneNeed} what="prune" />
        </div>
      </div>
      <div class="stack tight reset">
        <h4>Reset workstation</h4>
        <p class="hint" id="ws-lost" data-ws-lost>{part.lost} This cannot be undone.{#if !snapNeed} Take a snapshot first to keep a copy of the home and overlay.{/if}</p>
        <div class="cluster">
          <label class="field"><span>Part to reset</span>
            <select value={part.value} disabled={!!resetNeed || ui.busy} onchange={e => choice = e.currentTarget.value} aria-describedby="ws-lost">
              {#each resetPartsFor(w) as p (p.value)}<option value={p.value} disabled={p.disabled}>{p.label}{p.disabled ? ' (no overlay)' : ''}</option>{/each}
            </select>
          </label>
          <button class="btn danger" disabled={!!resetNeed || ui.busy} onclick={() => confirm = {op:'reset', part}}>Reset {part.label.toLowerCase()}</button>
          <RoleNeed need={resetNeed} what="reset" />
        </div>
      </div>
    {/if}
  </div>
</section>

{#if confirm}
  <Dialog title="{confirm.op === 'reset' ? 'Reset' : 'Restore'} workstation: {w.agent}?" onclose={() => confirm = null}>
    {#if confirm.op === 'reset'}<p class="note warn">{confirm.part.lost} This cannot be undone.</p>
    {:else}<p class="note warn wrap-any">Snapshot <code>{confirm.id}</code> replaces the home and overlay. All later changes are lost.</p>{/if}
    {#snippet foot()}
      <button class="btn" data-autofocus onclick={() => confirm = null}>Cancel</button>
      <button class="btn danger" disabled={!canConfirm} onclick={confirmAction}>{confirm.op === 'reset' ? `Confirm reset ${confirm.part.label.toLowerCase()}` : 'Confirm restore'}</button>
    {/snippet}
  </Dialog>
{/if}

{#snippet status(t)}
  <span class="badge" data-tone={exitTone(t.exit)} data-exit={t.exit}><span class="shape" aria-hidden="true"></span>{exitText(t.exit) || 'no exit status'}</span>
{/snippet}
{#snippet noTerminals()}
  <p class="hint">{w.terminalCount === null ? 'Terminal records are unavailable.' : 'No terminal is recorded for this agent.'}</p>
{/snippet}

<style>
  section { container-type: inline-size; overflow-wrap: anywhere; }
  .identity { flex: 1 1 12rem; flex-wrap: nowrap; gap: var(--gap-block); }
  .identity div { min-width: 0; }
  .monitor { display: grid; place-items: center; background: var(--accent-soft); color: var(--accent); width: var(--ctl); height: var(--ctl); border-radius: var(--r-md); flex: none; }
  h3 { font-size: var(--fs-lg); }
  .sections { border-bottom: 1px solid var(--line); padding-bottom: var(--gap-block); }
  .sections :global(.seg) { display: flex; }
  .sections :global(button) { flex: 1; justify-content: center; }
  .storage { padding-block: var(--s-1) var(--s-4); border-bottom: 1px solid var(--line); }
  .usage { display: flex; height: var(--s-4); border-radius: var(--r-sm); background: var(--surface-2); }
  .home { background: var(--accent); }
  .overlay { background: var(--info); }
  .breakdown { display: flex; flex-wrap: wrap; gap: var(--gap-block); margin: 0; }
  .breakdown div { flex: 1 1 auto; }
  .breakdown dt { display: flex; gap: var(--s-1); align-items: center; font-size: var(--fs-sm); color: var(--text-2); }
  .breakdown i { width: var(--s-2); height: var(--s-2); border-radius: var(--r-pill); }
  .breakdown dd { margin: var(--s-1) 0 0; font-size: var(--fs-title); font-weight: 600; font-variant-numeric: tabular-nums; }
  .summary-row { display: grid; grid-template-columns: 25% minmax(0,1fr) auto; align-items: center; gap: var(--gap-in); padding-block: var(--s-2); }
  .summary-row + .summary-row, .snapshot { border-top: 1px solid var(--line-soft); }
  .ws-term, .snapshot { padding-block: var(--gap-block); gap: var(--gap-block); }
  code { white-space: pre-wrap; overflow-wrap: anywhere; }
  .snapshot :global(.btn) { white-space: normal; }
  .reset { border-top: 1px solid var(--crit-line); padding-top: var(--gap-section); }
  .reset .cluster { align-items: end; }
  @container (max-width: 27rem) {
    .sections :global(.seg) { display: grid; grid-template-columns: repeat(2, minmax(0,1fr)); }
    .sections :global(button) { padding-inline: var(--s-1); }
    .summary-row { grid-template-columns: minmax(0,1fr) auto; }
    .summary-row .hint { grid-area: 2 / 1 / 3 / -1; }
  }
</style>
