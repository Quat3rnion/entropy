<script>
  import {onMount} from 'svelte';
  import Tabs from './Tabs.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import {ui, submit} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {relTime, clock, shortId, usageStats, pct, num} from '../lib/format.js';

  let top = $state('sessions'), scope = $state(ui.project ? 'project' : 'all');
  let list = $state(null), listErr = $state(''), agents = $state([]);
  let dtab = $state('transcript'), transcript = $state(null), trErr = $state(''), usage = $state(null), usageErr = $state('');
  let text = $state(''), inj = $state(null), injErr = $state(''), traces = $state(null), traceErr = $state('');
  let goal = $state(''), agent = $state('worker'), showNew = $state(false);
  let runId = $state(''), looked = $state(null), runs = $state(null), runsErr = $state(''), runSel = $state(''), runScope = $state('project'), runErr = $state(''), hbNote = $state('operator heartbeat'), reclaimSecs = $state(60), reclaimLimit = $state(2), reclaimed = $state(null);
  let b = $state({sender: 'operator', channel: 'broadcast', recipients: '', body: ''}), receipts = $state(null);
  const sel = $derived((list ?? []).find(s => s.id === ui.session));
  const live = s => s.status === 'running' || s.status === 'waiting';
  const myTraces = $derived((traces ?? []).filter(t => sel && (t.id === sel.id || t.events.some(e => e.session_id === sel.id))));
  const stats = $derived(usageStats(usage));
  const cardIds = $derived(new Set((ui.board?.cards ?? []).map(c => c.id)));
  const cardTitle = id => ui.board?.cards.find(c => c.id === id)?.title ?? shortId(id);
  const shownRuns = $derived((runs ?? []).filter(r => runScope === 'all' || !ui.project || cardIds.has(r.card_id)));
  const run = $derived((runs ?? []).find(r => r.id === runSel) ?? (looked?.id === runSel ? looked : null));

  async function loadList() {
    try { list = await api('/sessions' + (scope === 'project' && ui.project ? `?project=${enc(ui.project)}` : '')); listErr = ''; }
    catch (e) { listErr = e.message; }
  }
  async function loadTranscript() {
    const id = ui.session; if (!id) return;
    try { const t = await api(`/sessions/${enc(id)}/transcript`); if (id === ui.session) { transcript = t; trErr = ''; } }
    catch (e) { trErr = e.message; }
  }
  async function loadUsage() {
    const id = ui.session; usage = null; usageErr = ''; if (!id) return;
    try { const u = await api(`/usage?session=${enc(id)}`); if (id === ui.session) usage = u; } catch (e) { usageErr = e.message; }
  }
  async function loadInj() {
    const id = ui.session; if (!id) { inj = null; return; }
    try { const r = await api(`/sessions/${enc(id)}/injections`); if (id === ui.session) { inj = r; injErr = ''; } }
    catch (e) { if (id === ui.session) injErr = e.message; }
  }
  async function loadRuns() {
    try { runs = await api('/runs'); runsErr = ''; } catch (e) { runsErr = e.message; }
  }
  async function loadTraces() { try { traces = await api('/traces'); traceErr = ''; } catch (e) { traceErr = e.message; } }
  $effect(() => { scope; ui.project; loadList(); });
  $effect(() => { ui.session; transcript = null; trErr = ''; inj = null; injErr = ''; loadTranscript(); loadUsage(); loadInj(); });
  $effect(() => { if (top === 'runs') loadRuns(); });
  $effect(() => { if (top === 'traces' || dtab === 'usage') loadTraces(); });
  onMount(() => {
    api('/agents').then(r => { agents = r.agents ?? []; }).catch(() => {});
    const t = setInterval(() => { if (document.hidden) return; loadList(); if (sel) { loadInj(); if (live(sel)) loadTranscript(); } if (top === 'runs') loadRuns(); }, 3000);
    return () => clearInterval(t);
  });

  const inject = kind => submit(async () => {
    await post(`/sessions/${enc(ui.session)}/inject`, {kind, text: text.trim()});
    text = '';
    await Promise.all([loadList(), loadTranscript(), loadInj()]);
  }, kind === 'steer' ? 'Steer message sent.' : 'Message queued.');
  const stop = () => submit(async () => { await post(`/sessions/${enc(ui.session)}/stop`); await loadList(); }, 'Session stopped.');
  const create = () => submit(async () => {
    const s = await post('/sessions', {agent: agent.trim() || 'worker', project: ui.project, goal: goal.trim()});
    goal = ''; showNew = false; ui.session = s.id; await loadList();
  }, 'Session created.');
  async function lookup(e) {
    e?.preventDefault(); runErr = '';
    try { looked = await api(`/runs/${enc(runId.trim())}`); runSel = looked.id; await loadRuns(); } catch (err) { runErr = err.message; }
  }
  const heartbeat = () => submit(async () => { await post(`/runs/${enc(run.id)}/heartbeat`, {note: hbNote}); await loadRuns(); }, 'Heartbeat recorded.');
  const terminal = kind => submit(async () => { await post(`/runs/${enc(run.id)}/terminal`, {kind}); await loadRuns(); }, `Run marked ${kind}.`);
  const reclaim = () => submit(async () => { reclaimed = await post('/runs/reclaim', {timeout_secs: Number(reclaimSecs), failure_limit: Number(reclaimLimit)}); await Promise.all([loadRuns(), loadList()]); }, 'Reclaim finished.');
  const broadcast = () => submit(async () => {
    receipts = await post('/messages/broadcast', {sender: b.sender, channel: b.channel, project: ui.project, body: b.body,
      recipients: b.recipients.split(',').map(x => x.trim()).filter(Boolean)});
    b.body = '';
  }, 'Broadcast sent.');
  function entryJson(t) { const s = t.trim(); if (!/^[{[]/.test(s)) return null; try { return JSON.stringify(JSON.parse(s), null, 2); } catch { return null; } }
  const outcome = t => String(t.status).toLowerCase();
  const topTabs = [{id: 'sessions', label: 'Sessions'}, {id: 'traces', label: 'Traces'}, {id: 'runs', label: 'Runs'}, {id: 'broadcast', label: 'Broadcast'}];
  const dTabs = [{id: 'transcript', label: 'Transcript'}, {id: 'control', label: 'Steer and queue'}, {id: 'usage', label: 'Usage and trace'}];
  const canSend = $derived(sel && live(sel) && text.trim() && !ui.busy);
</script>

<section class="pad sessions">
  <Tabs tabs={topTabs} bind:value={top} label="Session tools" idPrefix="st" />
  <div id="st-panel" role="tabpanel" aria-labelledby="st-{top}" tabindex="-1">

  {#if top === 'sessions'}
    <div class="two-col sess">
      <div>
        <div class="between"><h3>Sessions</h3>
          <div class="actions">
            <label class="sel"><span class="sr">Scope</span><select bind:value={scope}><option value="all">All projects</option><option value="project" disabled={!ui.project}>This project</option></select></label>
            <button class="btn small" aria-expanded={showNew} onclick={() => (showNew = !showNew)}>New session</button></div></div>
        {#if showNew}
          <form class="form" onsubmit={e => { e.preventDefault(); create(); }}>
            <label class="field"><span>Agent</span><input list="agent-names" bind:value={agent}></label>
            <datalist id="agent-names">{#each agents as a (a.name)}<option value={a.name}></option>{/each}</datalist>
            <label class="field"><span>Goal</span><input required bind:value={goal}></label>
            <p class="hint">Project: {ui.project ? shortId(ui.project) : 'none (a project is recommended)'}. This records a session; it does not start a worker by itself.</p>
            <button class="btn primary" disabled={ui.busy || !goal.trim()}>Create session</button>
          </form>
        {/if}
        {#if listErr}<p class="alert" role="alert">{listErr}</p>{/if}
        {#if !list}<p class="hint">Loading sessions...</p>
        {:else if !list.length}<div class="empty small"><h3>No sessions</h3><p>Sessions appear here when an agent run is recorded.</p></div>{/if}
        {#each list ?? [] as s (s.id)}
          <button class="row" aria-pressed={ui.session === s.id} onclick={() => (ui.session = s.id)}>
            <span class="grow"><span class="title ellipsis block">{s.goal || '(no goal)'}</span><span class="sub faint">{s.agent} | project {shortId(s.project)} | {relTime(s.updated_at)}</span></span>
            <span class="mark" data-session={s.status}><span class="dot" data-session={s.status} aria-hidden="true"></span>{s.status}</span>
          </button>
        {/each}
      </div>

      <div>
        {#if !sel}<p class="hint">{ui.session ? 'That session is not in this list. Change scope or select another.' : 'Select a session to read its transcript and send messages.'}</p>
        {:else}
          <header class="between">
            <div><h3>{sel.goal || sel.agent}</h3><p class="sub faint">{sel.agent} | <code>{shortId(sel.id)}</code> | started {relTime(sel.created_at)} | updated {relTime(sel.updated_at)}</p></div>
            <span class="mark pill" data-session={sel.status}><span class="dot" data-session={sel.status} aria-hidden="true"></span>{sel.status}</span>
          </header>
          <Tabs tabs={dTabs} bind:value={dtab} label="Session detail" idPrefix="sd" />
          <div id="sd-panel" role="tabpanel" aria-labelledby="sd-{dtab}" tabindex="-1">
          {#if dtab === 'transcript'}
            {#if trErr}<p class="alert" role="alert">{trErr}</p>{/if}
            {#if !transcript}<p class="hint">Loading transcript...</p>
            {:else if !transcript.length}<p class="hint">The transcript is empty.</p>
            {:else}
              <ol class="transcript" aria-label="Transcript">
                {#each transcript as t, i (i)}
                  {@const j = entryJson(t.text)}
                  <li data-role={t.role}><div class="between"><b>{t.role}</b><time class="faint small-t" datetime={t.at} title={clock(t.at)}>{relTime(t.at)}</time></div>
                    {#if j}<details><summary>Structured payload ({t.text.length} chars)</summary><pre>{j}</pre></details>{:else}<p class="pre-wrap">{t.text}</p>{/if}</li>
                {/each}
              </ol>
              {#if live(sel)}<p class="hint">Live: refreshes every 3 seconds.</p>{/if}
            {/if}
          {:else if dtab === 'control'}
            <form class="form" onsubmit={e => e.preventDefault()}>
              <label class="field"><span>Message to the agent</span><textarea rows="3" bind:value={text} disabled={!live(sel)}></textarea></label>
              <div class="actions">
                <button class="btn primary" disabled={!canSend} onclick={() => inject('steer')} title="Deliver after the agent's next tool call">Steer</button>
                <button class="btn" disabled={!canSend} onclick={() => inject('queue')} title="Deliver as the next turn">Queue</button>
                <ConfirmButton label="Stop session" confirmLabel="Confirm stop" disabled={ui.busy || !live(sel)} onconfirm={stop} />
              </div>
              {#if !live(sel)}<p class="hint">This session is {sel.status}; it cannot take new messages.</p>{/if}
              <p class="hint">Steer injects after the next tool call. Queue waits for the next turn. Stop ends the session and is separate from both. Delivery is not guaranteed if the turn has already finished.</p>
            </form>
            <h4>Injections {#if inj}<span class="count">{inj.length}</span>{/if}</h4>
            {#if injErr}<p class="alert" role="alert">{injErr}</p>{/if}
            {#if !inj && !injErr}<p class="hint">Loading injections...</p>
            {:else if inj && !inj.length}<p class="hint">Nothing has been sent to this session.</p>
            {:else}
              <ul class="plain">
                {#each inj ?? [] as r (r.id)}
                  <li class="attempt"><code class="state {r.state}">{r.state}</code> <b>{r.kind}</b>: <span class="pre-wrap">{r.text}</span>
                    <span class="faint small-t"> sent {relTime(r.created_at)}{r.delivered_at ? `, delivered ${relTime(r.delivered_at)}` : ', not delivered'}</span></li>
                {/each}
              </ul>
            {/if}
            <p class="hint">Re-read from the controller every 3 seconds. Pending means the worker has not taken the message yet.</p>
          {:else}
            {#if usageErr}<p class="alert" role="alert">{usageErr}</p>{/if}
            {#if usage}
              <dl class="kv">
                <dt>Records</dt><dd>{num(usage.records)}</dd>
                <dt>Input tokens</dt><dd>{num(usage.input_tokens)}</dd><dt>Output tokens</dt><dd>{num(usage.output_tokens)}</dd>
                <dt>Cache read / write</dt><dd>{num(usage.cache_read_tokens)} / {num(usage.cache_write_tokens)}</dd>
                <dt>Cache read share</dt><dd>{pct(stats.cacheShare)} <span class="faint">cache read / (input + cache read + cache write)</span></dd>
                <dt>Cost</dt><dd>{stats.cost === null ? 'not reported' : stats.cost.toFixed(4)}</dd>
                <dt>Latency (sum)</dt><dd>{num(usage.latency_ms)} ms</dd>
              </dl>
              {#if !usage.records}<p class="hint">No usage has been recorded for this session. Zero here means nothing recorded, not zero use.</p>{/if}
            {:else if !usageErr}<p class="hint">Loading usage...</p>{/if}
            <h4>Persisted trace</h4>
            {#if traceErr}<p class="alert" role="alert">{traceErr}</p>
            {:else if !traces}<p class="hint">Loading traces...</p>
            {:else if !myTraces.length}<p class="hint">No persisted trace references this session.</p>
            {:else}{#each myTraces as t (t.id)}
              <p class="sub"><code class="state {outcome(t)}">{outcome(t)}</code> trace <code>{shortId(t.id)}</code> | {t.events.length} events
                | <a href="/api/traces/{enc(t.id)}/export/markdown" target="_blank" rel="noopener">Markdown</a> | <a href="/api/traces/{enc(t.id)}/export/jsonl" target="_blank" rel="noopener">JSONL</a></p>
            {/each}{/if}
          {/if}
          </div>
        {/if}
      </div>
    </div>

  {:else if top === 'traces'}
    <p class="muted">Persisted traces. An outcome of unknown means the controller could not confirm how the session ended; it is not a success.</p>
    {#if traceErr}<p class="alert" role="alert">{traceErr}</p>{/if}
    {#if !traces}<p class="hint">Loading traces...</p>
    {:else if !traces.length}<div class="empty small"><h3>No traces</h3><p>No session trace has been persisted yet.</p></div>
    {:else}{#each traces as t (t.id)}
      <details class="item-card trace">
        <summary><code class="state {outcome(t)}">{outcome(t)}</code> <b>{t.goal || t.agent}</b> <span class="faint">{t.agent} | {t.events.length} events | {relTime(t.started_at)}</span></summary>
        <p class="sub">Trace <code>{t.id}</code>{t.finished_at ? `, finished ${relTime(t.finished_at)}` : ', not finished'}
          | <a href="/api/traces/{enc(t.id)}/export/markdown" target="_blank" rel="noopener">Export Markdown</a> | <a href="/api/traces/{enc(t.id)}/export/jsonl" target="_blank" rel="noopener">Export JSONL</a></p>
        <ul class="plain">{#each t.events as e, i (i)}<li class="ev"><code>{e.kind}</code><span class="grow ellipsis" title={e.detail}>{e.detail}</span><time class="faint" datetime={e.at}>{relTime(e.at)}</time></li>{/each}</ul>
      </details>
    {/each}{/if}

  {:else if top === 'runs'}
    <p class="muted">Worker runs report liveness through heartbeats. The list is re-read from the controller every 3 seconds.</p>
    <div class="actions">
      <label class="sel"><span class="sr">Scope</span><select bind:value={runScope}><option value="project" disabled={!ui.project}>Cards in this project</option><option value="all">All runs</option></select></label>
      {#if runs}<span class="muted small-t">{shownRuns.length} of {runs.length} runs</span>{/if}
    </div>
    {#if runsErr}<p class="alert" role="alert">{runsErr}</p>{/if}
    {#if !runs && !runsErr}<p class="hint">Loading runs...</p>
    {:else if runs && !shownRuns.length}<div class="empty small"><h3>No runs</h3><p>{runs.length ? 'No run belongs to a card in this project. Choose All runs to see the rest.' : 'No worker run has been recorded.'}</p></div>
    {:else}
      <div class="list" role="list">
        {#each shownRuns as r (r.id)}
          <div role="listitem"><button class="row" aria-pressed={runSel === r.id} onclick={() => (runSel = r.id)}>
            <span class="grow"><span class="title ellipsis block">{cardTitle(r.card_id)}</span>
              <span class="sub faint">worker {r.worker} | attempt {shortId(r.attempt_id)} | heartbeat {relTime(r.last_heartbeat)} | failures {r.failures}</span></span>
            <code class="state {r.state}">{r.terminal ? `${r.state}, ${r.terminal}` : r.state}</code>
          </button></div>
        {/each}
      </div>
    {/if}
    <form class="inline" onsubmit={lookup}>
      <label class="field"><span>Or look up a run by ID</span><input bind:value={runId} required spellcheck="false"></label><button class="btn">Look up</button></form>
    {#if runErr}<p class="alert" role="alert">{runErr}</p>{/if}
    {#if run}
      <h4>Run <code>{shortId(run.id)}</code></h4>
      <dl class="kv">
        <dt>State</dt><dd><code class="state {run.state}">{run.state}</code></dd>
        <dt>Worker</dt><dd>{run.worker}</dd><dt>Card</dt><dd>{cardTitle(run.card_id)} <code>{shortId(run.card_id)}</code></dd><dt>Attempt</dt><dd><code>{shortId(run.attempt_id)}</code></dd>
        <dt>Last heartbeat</dt><dd><time datetime={run.last_heartbeat} title={clock(run.last_heartbeat)}>{relTime(run.last_heartbeat)}</time></dd>
        <dt>Terminal</dt><dd>{run.terminal ?? 'not terminal'}</dd><dt>Failures</dt><dd>{run.failures}</dd>
      </dl>
      <form class="inline" onsubmit={e => { e.preventDefault(); heartbeat(); }}>
        <label class="field"><span>Heartbeat note</span><input bind:value={hbNote}></label><button class="btn" disabled={ui.busy}>Record heartbeat</button></form>
      <div class="actions"><span class="muted">Mark terminal:</span>
        {#each ['completed', 'review', 'blocked'] as k (k)}<ConfirmButton label={k} confirmLabel="Confirm {k}" danger={false} disabled={ui.busy || run.state === 'terminated'} onconfirm={() => terminal(k)} />{/each}</div>
    {/if}
    <h4>Reclaim stale runs</h4>
    <form class="inline" onsubmit={e => { e.preventDefault(); reclaim(); }}>
      <label class="field"><span>Stale after (seconds)</span><input type="number" min="1" bind:value={reclaimSecs}></label>
      <label class="field"><span>Failure limit</span><input type="number" min="1" bind:value={reclaimLimit}></label>
      <ConfirmButton label="Reclaim" confirmLabel="Confirm reclaim" disabled={ui.busy} onconfirm={reclaim} /></form>
    {#if reclaimed}<p class="hint">Reclaimed {reclaimed.reclaimed?.length ?? 0} {(reclaimed.reclaimed?.length ?? 0) === 1 ? 'card' : 'cards'}.</p>{/if}

  {:else}
    <form class="form narrow" onsubmit={e => { e.preventDefault(); broadcast(); }}>
      <p class="muted">Send an attributed message through the controller's messaging layer. Leave recipients empty to address the channel.</p>
      <div class="split"><label class="field"><span>Sender</span><input required bind:value={b.sender}></label>
        <label class="field"><span>Channel</span><input required bind:value={b.channel}></label></div>
      <label class="field"><span>Recipients (comma-separated agent names)</span><input bind:value={b.recipients}></label>
      <label class="field"><span>Message</span><textarea rows="4" required bind:value={b.body}></textarea></label>
      <p class="hint">Project scope: {ui.project ? shortId(ui.project) : 'none'}.</p>
      <button class="btn primary" disabled={ui.busy || !b.body.trim() || !b.sender.trim()}>Send broadcast</button>
    </form>
    {#if receipts}
      <h4>Delivery receipts</h4>
      {#if !receipts.length}<p class="hint">The controller returned no receipts. Nobody was addressed.</p>
      {:else}<ul class="plain">{#each receipts as r, i (i)}<li class="sub"><code class="state {r.state}">{r.state}</code> to {r.recipient} <span class="faint">message {r.message_id}</span></li>{/each}</ul>{/if}
    {/if}
  {/if}
  </div>
</section>
