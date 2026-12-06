<script>
  // Workstations (M770): the persistent computer each agent sees in the open project, with its home, its root filesystem layer (the overlay)
  // and its terminals. Reset, snapshot, restore and prune are Admin actions. Sizes the controller did not send stay "unknown", never 0.
  // See GLOSSARY.md for Workstation, Home, Terminal and Terminal state.
  import {untrack} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {api, post} from '../lib/api.js';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import {shortId, redactText} from '../lib/format.js';
  import {mapWorkstations, mapWorkstationSnapshots, newRestoreRequestId, workstationsPath, workstationPath, fmtBytes, pctText, resetPartsFor, defaultPart, resetPart, exitText, exitTone} from '../lib/workstations.js';

  let list = $state(null), err = $state(''), absent = $state(false), loading = $state(false), token = 0;
  let parts = $state({}), rowErr = $state({}), snaps = $state({}), done = $state({});
  let snapshotLists = $state({}), showSnapshots = $state({});
  const snapshotLoads = new Map();

  async function load() {
    const project = ui.project; if (!project) return;
    const t = ++token; loading = true;
    try {
      const d = await api(workstationsPath(project));
      if (t !== token) return;
      list = mapWorkstations(d); err = ''; absent = false;
    } catch (e) {
      if (t !== token) return;
      if (e.status === 404) { absent = true; err = ''; list = null; } else { absent = false; err = e.message; }
    } finally { if (t === token) loading = false; }
  }
  $effect(() => { ui.project; untrack(() => { list = null; err = ''; absent = false; rowErr = {}; snaps = {}; done = {}; snapshotLists = {}; showSnapshots = {}; snapshotLoads.clear(); load(); }); });

  const key = w => `${w.project}\u0000${w.agent}`;
  const partOf = w => { const p = parts[key(w)] ?? defaultPart(w); return resetPartsFor(w).find(x => x.value === p && !x.disabled) ? p : defaultPart(w); };
  const snapshotPath = (w, op = 'snapshots') => workstationPath(w.project || ui.project, w.agent, op);

  async function loadSnapshots(w) {
    const k = key(w), request = Symbol();
    snapshotLoads.set(k, request);
    snapshotLists[k] = {loading: true};
    try {
      const data = await api(snapshotPath(w));
      if (snapshotLoads.get(k) === request) snapshotLists[k] = {rows: mapWorkstationSnapshots(data)};
    } catch (e) {
      if (snapshotLoads.get(k) === request) snapshotLists[k] = {
        error: e.status === 404 ? 'Snapshot list is not available for this workstation.' : `Could not read snapshots: ${e.message}`
      };
    }
  }
  function toggleSnapshots(w) {
    const k = key(w);
    showSnapshots[k] = !showSnapshots[k];
    if (showSnapshots[k]) loadSnapshots(w);
  }
  function restore(w, snapshot) {
    const project = ui.project, k = key(w);
    rowErr[k] = ''; done[k] = ''; snaps[k] = '';
    return submit(async () => {
      try {
        await post(snapshotPath(w, 'snapshots/restore'), {id: snapshot.id, request_id: newRestoreRequestId()});
      } catch (e) {
        if (project === ui.project) rowErr[k] = `Restore failed: ${e.message}`;
        throw e;
      }
      if (project !== ui.project) return;
      done[k] = `Snapshot restored: ${snapshot.id}`;
      await load();
    }, `Snapshot of the workstation of ${w.agent} restored.`, w.agent);
  }

  function reset(w) {
    const k = key(w), part = partOf(w), label = resetPart(part).label;
    rowErr[k] = ''; done[k] = '';
    return submit(async () => {
      try { await post(workstationPath(w.project || ui.project, w.agent, 'reset'), {part}); }
      catch (e) { rowErr[k] = `Reset failed: ${e.message}`; throw e; }
      done[k] = `${label} of ${w.agent} reset.`;
      await load();
    }, `${label} of the workstation of ${w.agent} reset.`, w.agent);
  }
  function snapshot(w) {
    const project = ui.project, k = key(w); rowErr[k] = ''; done[k] = '';
    return submit(async () => {
      let r;
      try { r = await post(workstationPath(w.project || ui.project, w.agent, 'snapshot'), {}); }
      catch (e) { rowErr[k] = `Snapshot failed: ${e.message}`; throw e; }
      if (project !== ui.project) return;
      snaps[k] = typeof r?.id === 'string' && r.id ? r.id : '';
      done[k] = snaps[k] ? '' : 'The controller took a snapshot but returned no ID.';
      if (showSnapshots[k]) await loadSnapshots(w);
    }, `Snapshot of the workstation of ${w.agent} taken.`, w.agent);
  }
  // Prune removes the Cargo, npm and pip caches from the home (POST .../prune). The controller answers with the new summary.
  function prune(w) {
    const k = key(w); rowErr[k] = ''; done[k] = '';
    return submit(async () => {
      try { await post(workstationPath(w.project || ui.project, w.agent, 'prune'), {}); }
      catch (e) { rowErr[k] = `Prune failed: ${e.message}`; throw e; }
      done[k] = `Caches of ${w.agent} removed.`;
      await load();
    }, `Caches of the workstation of ${w.agent} removed.`, w.agent);
  }
  function openSession(id) { ui.session = id; ui.view = 'sessions'; }

  const total = $derived(list?.length ?? 0);
</script>

<div class="stack" data-workstations>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Workstations</h2><InfoNote topic="workstations">Each agent has one <b>workstation</b> per project: its home, an overlay and its named terminals. It lasts across sessions and card runs. Installs persist under <code>/usr/local</code>, <code>/opt</code> and the agent's home. The controller sets the quota.</InfoNote></div>
  {#if !ui.project}<NoProject text="Workstations belong to a project." />
  {:else}
    <section class="panel" aria-labelledby="ws-h" aria-busy={loading}>
      <header><h2 id="ws-h">Agent workstations {#if list}<span class="count">{total}</span>{/if}</h2>
        <button class="btn small" onclick={load} disabled={loading}>{loading ? 'Loading…' : 'Refresh'}</button></header>
      <div class="body">
        {#if absent}<p class="note warn" role="status" data-ws-absent>This controller has no workstations endpoint (404).</p>
        {:else if err}<div class="note bad" role="alert" data-ws-error><p>Could not read workstations: {err}</p><button class="btn small" onclick={load}>Retry</button></div>
        {:else if list === null}<p class="hint" role="status">Loading workstations…</p>
        {:else if !list.length}<div class="empty left" data-ws-empty><h3>No workstations</h3><p>No agent has used a workstation in this project yet.</p></div>
        {:else}
          <ul class="plain stack tight ws-list">
            {#each list as w, wi (key(w))}
              {@const k = key(w)}
              {@const part = resetPart(partOf(w))}
              {@const resetNeed = need('POST', workstationPath(w.project || ui.project, w.agent, 'reset'))}
              {@const snapNeed = need('POST', workstationPath(w.project || ui.project, w.agent, 'snapshot'))}
              {@const pruneNeed = need('POST', workstationPath(w.project || ui.project, w.agent, 'prune'))}
              {@const snapshotsNeed = need('GET', snapshotPath(w))}
              {@const restoreNeed = need('POST', snapshotPath(w, 'snapshots/restore'))}
              {@const snapshotList = snapshotLists[k]}
              <li class="item-card ws-card" data-workstation={w.agent} aria-labelledby="ws-a-{wi}">
                <div class="between">
                  <h3 class="ws-agent wrap-any" id="ws-a-{wi}">{w.agent}</h3>
                  <span class="badges">
                    {#if w.overlay_available === false}<span class="badge wrap" data-tone="warn" data-ws-fallback><span class="shape" aria-hidden="true"></span>Overlay unavailable: sandbox fallback</span><InfoNote topic="the sandbox fallback">This host cannot mount the overlay, so the agent's commands run in the plain sandbox. Only the home persists: installs under <code>/usr/local</code> and <code>/opt</code> are not kept, and Reset overlay has nothing to remove.</InfoNote>{/if}
                  </span>
                </div>
                <div class="ws-quota" data-quota-tone={w.q.tone} data-quota-state={w.q.state}>
                  <div class="between small">
                    <span>Disk use</span>
                    <span class="num">{#if w.q.state === 'known'}<b>{fmtBytes(w.q.used)}</b> of {fmtBytes(w.q.quota)} · <span data-quota-pct>{pctText(w.q.pct)}</span>{:else if w.q.state === 'no_quota'}<b>{fmtBytes(w.q.used)}</b> · no quota reported{:else}unknown{/if}</span>
                  </div>
                  {#if w.q.state === 'known'}
                    <div class="bar ws-bar" data-tone={w.q.tone} role="meter" aria-label="Disk use of {w.agent}" aria-valuemin="0" aria-valuemax={w.q.quota} aria-valuenow={Math.min(w.q.used, w.q.quota)}
                      aria-valuetext="{fmtBytes(w.q.used)} of {fmtBytes(w.q.quota)}, {pctText(w.q.pct)}"><i style="width:{Math.min(100, w.q.pct)}%"></i></div>
                    {#if w.q.tone !== 'ok'}<p class="hint xs {w.q.tone === 'bad' ? 'bad-t' : 'warn-t'}" data-quota-warning>{w.q.tone === 'bad' ? 'The workstation is almost full: commands that write files may fail.' : 'The workstation uses 80% or more of its quota.'} Prune caches below removes the Cargo, npm and pip caches from the home.</p>{/if}
                  {/if}
                  <dl class="kv small-kv"><dt>Home</dt><dd class="num" data-ws-home>{fmtBytes(w.home)}</dd><dt>Overlay</dt><dd class="num" data-ws-overlay>{fmtBytes(w.overlay)}</dd></dl>
                </div>

                <div class="ws-terms-wrap">
                  <p class="eyebrow">Terminals <span class="count">{w.terminals.length}</span></p>
                  {#if !w.terminals.length}<p class="hint xs">No terminal is recorded for this agent.</p>
                  {:else}
                    <ul class="plain ws-terms">
                      {#each w.terminals as t, i (t.session + '\u0000' + t.name + i)}
                        <li class="ws-term" data-terminal={t.name}>
                          <div class="ws-term-head">
                            <code class="ws-tname">{t.name}</code>
                            {#if t.session}<button type="button" class="link xs" data-ws-session={t.session} title={t.session} aria-label="Open session {t.session}" onclick={() => openSession(t.session)}>session {shortId(t.session)}</button>{:else}<span class="faint xs">no session</span>{/if}
                            <span class="grow"></span>
                            {#if t.exit !== null}<span class="badge" data-tone={exitTone(t.exit)} data-exit={t.exit}><span class="shape" aria-hidden="true"></span>{exitText(t.exit)}</span>{:else}<span class="badge" data-tone="unknown"><span class="shape" aria-hidden="true"></span>no exit status</span>{/if}
                          </div>
                          <dl class="kv small-kv">
                            <dt>Folder</dt><dd>{#if t.cwd}<code class="wrap-any">{redactText(t.cwd)}</code>{:else}<span class="faint">unknown</span>{/if}</dd>
                            <dt>Env</dt><dd class="num" data-ws-env>{t.envCount === null ? 'unknown' : t.envCount === 0 ? 'no changes' : `${t.envCount} ${t.envCount === 1 ? 'change' : 'changes'}`}</dd>
                            <dt>venv</dt><dd>{#if t.venv}<code class="wrap-any">{redactText(t.venv)}</code>{:else}<span class="faint">none</span>{/if}</dd>
                            <dt>Last command</dt><dd>{#if t.lastCommand}<code class="wrap-any" data-ws-last>{redactText(t.lastCommand)}</code>{:else}<span class="faint">none</span>{/if}</dd>
                          </dl>
                          {#if t.recent.length}
                            <details class="disclosure flat ws-recent"><summary>Recent commands <span class="count">{t.recent.length}</span></summary>
                              <div class="dbody"><ol class="ws-cmds" aria-label="Recent commands in terminal {t.name}">{#each t.recent as c, ci (ci)}<li><code class="wrap-any">{redactText(c)}</code></li>{/each}</ol></div></details>
                          {/if}
                        </li>
                      {/each}
                    </ul>
                  {/if}
                </div>

                <div class="ws-acts">
                  <label class="field ws-part"><span>Part to reset</span>
                    <select value={part.value} disabled={!!resetNeed || ui.busy} onchange={e => (parts[k] = e.currentTarget.value)} aria-describedby="ws-lost-{wi}">
                      {#each resetPartsFor(w) as p (p.value)}<option value={p.value} disabled={p.disabled}>{p.label}{p.disabled ? ' (no overlay)' : ''}</option>{/each}
                    </select></label>
                  <span class="cluster ws-btns">
                    <ConfirmButton label="Reset {part.label.toLowerCase()}" confirmLabel="Confirm reset {part.label.toLowerCase()}" disabled={!!resetNeed || ui.busy} onconfirm={() => reset(w)} />
                    <RoleNeed need={resetNeed} what="reset" />
                    <button type="button" class="btn" disabled={!!snapNeed || ui.busy} onclick={() => snapshot(w)}>Take snapshot</button>
                    <RoleNeed need={snapNeed} what="snapshot" />
                    <ConfirmButton label="Prune caches" confirmLabel="Confirm prune caches" disabled={!!pruneNeed || ui.busy} onconfirm={() => prune(w)} />
                    <RoleNeed need={pruneNeed} what="prune" />
                  </span>
                  <p class="hint xs ws-lost" id="ws-lost-{wi}" data-ws-lost>{part.lost} This cannot be undone. A snapshot keeps a copy of the home and overlay on the controller host.</p>
                  <p class="hint xs" data-ws-prune-hint>Prune caches removes the Cargo, npm and pip caches from the home. Tools download them again when they need them.</p>
                </div>
                <div class="stack tight">
                  <div class="cluster">
                    <button type="button" class="btn small" aria-expanded={!!showSnapshots[k]} disabled={!!snapshotsNeed} onclick={() => toggleSnapshots(w)}>{showSnapshots[k] ? 'Hide snapshots' : 'View snapshots'}</button>
                    <RoleNeed need={snapshotsNeed} what="view snapshots" />
                  </div>
                  {#if showSnapshots[k] && !snapshotsNeed}
                    {#if snapshotList?.loading}<p class="hint" role="status">Loading snapshots…</p>
                    {:else if snapshotList?.error}<div class="note warn" role="status">{snapshotList.error} <button type="button" class="btn small" onclick={() => loadSnapshots(w)}>Retry</button></div>
                    {:else if !snapshotList?.rows?.length}<p class="hint">No snapshots for this workstation.</p>
                    {:else}
                      <ul class="plain stack tight" aria-label="Snapshots of {w.agent}">
                        {#each snapshotList.rows as s (s.id)}
                          <li class="item-card stack tight" data-ws-snapshot-row>
                            <code class="wrap-any">{s.id}</code>
                            <p class="hint xs">{#if s.created}<time datetime={s.created}>{new Date(s.created).toLocaleString()}</time>{:else}Unknown time{/if} · {fmtBytes(s.size)} · {s.scope || 'Unknown scope'}</p>
                            <div class="cluster">
                              <ConfirmButton label="Restore snapshot" confirmLabel="Confirm: replace home and overlay" small disabled={!!restoreNeed || ui.busy || !s.scope} onconfirm={() => restore(w, s)} />
                              <RoleNeed need={restoreNeed} what="restore snapshot" />
                            </div>
                          </li>
                        {/each}
                      </ul>
                    {/if}
                  {/if}
                </div>
                {#if rowErr[k]}<p class="note bad slim" role="alert" data-row-error>{rowErr[k]}</p>{/if}
                {#if snaps[k]}<p class="note ok slim" role="status" data-ws-snapshot>Snapshot taken: <code class="wrap-any">{snaps[k]}</code></p>{/if}
                {#if done[k]}<p class="note ok slim wrap-any" role="status" data-ws-done>{done[k]}</p>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </section>
  {/if}
</div>
