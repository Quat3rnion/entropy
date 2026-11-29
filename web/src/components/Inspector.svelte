<script>
  import Tabs from './Tabs.svelte';
  import StatusMark from './StatusMark.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import EventGroups from './EventGroups.svelte';
  import {ui, cards, selectCard, cardAction} from '../lib/store.svelte.js';
  import {api, enc} from '../lib/api.js';
  import {checkState} from '../lib/checks.js';
  import Receipts from './Receipts.svelte';
  import {shortId, relTime, clock, redactText} from '../lib/format.js';

  const ACTIONS = {draft: ['ready'], ready: ['pause'], running: ['review', 'pause'], paused: ['resume'], blocked: ['resume'], review: ['done']};
  const CANCELLABLE = new Set(['draft', 'ready', 'running', 'paused', 'blocked']);
  const label = a => a[0].toUpperCase() + a.slice(1);

  const d = $derived(ui.detail);
  const card = $derived(d?.card);
  const all = $derived(cards());
  const title = id => all.find(c => c.id === id)?.title ?? shortId(id);
  const dependents = $derived(card ? all.filter(c => c.dependencies.includes(card.id)) : []);
  const checks = $derived(d?.checks ? d.checks.map(c => ({...c, state: checkState(c)})) : null);
  const failed = $derived(checks?.filter(c => c.state === 'failed').length ?? 0);
  const tabs = $derived([
    {id: 'overview', label: 'Overview'}, {id: 'workspace', label: 'Workspace'},
    {id: 'patch', label: 'Patch', count: d?.patch?.length}, {id: 'checks', label: 'Checks', count: checks ? checks.length : undefined},
    {id: 'activity', label: 'Activity', count: d?.events?.length}, {id: 'delegation', label: 'Delegation'},
    {id: 'publish', label: 'Publish'}, {id: 'knowledge', label: 'Knowledge'}
  ]);

  // Lazy data for the Knowledge and Overview tabs.
  let artifacts = $state(null), artifactErr = $state(''), runs = $state({}), effectKey = $state(''), effect = $state(null), effectErr = $state('');
  $effect(() => {
    if (ui.tab !== 'knowledge' || !ui.selected || !ui.project) return;
    const id = ui.selected; artifacts = null; artifactErr = '';
    api(`/knowledge/artifacts?project=${enc(ui.project)}&kind=card&owner=${enc(id)}`)
      .then(r => { if (id === ui.selected) artifacts = r; }).catch(e => { artifactErr = e.message; });
  });
  async function checkRun(attemptId) {
    runs[attemptId] = {loading: true};
    try { runs[attemptId] = {run: await api(`/runs/${enc(attemptId)}`)}; }
    catch (e) { runs[attemptId] = {error: e.message}; }
  }
  async function lookupEffect(e) {
    e.preventDefault(); effect = null; effectErr = '';
    try { effect = await api(`/effects/${enc(effectKey.trim())}`); } catch (err) { effectErr = err.message; }
  }
  const lines = text => String(text ?? '').split('\n');
</script>

<section class="stack" aria-labelledby="insp-title">
  {#if !ui.selected}
    <p class="hint">Select a card to inspect.</p>
  {:else}
    <section class="panel">
      <header>
        <span class="eyebrow">Card <code>{shortId(ui.selected)}</code></span>
        <button class="btn small ghost" onclick={() => selectCard('')} aria-label="Close inspector">Close</button>
      </header>
      <div class="body">
      {#if card}
        <h2 id="insp-title" style="font-size:var(--fs-lg)">{card.title}</h2>
        <div class="cluster">
          <StatusMark status={card.status} />
          {#each ACTIONS[card.status] ?? [] as a (a)}<button class="btn" class:primary={a === ACTIONS[card.status][0]} disabled={ui.busy} onclick={() => cardAction(a)}>{label(a)}</button>{/each}
          {#if CANCELLABLE.has(card.status)}<ConfirmButton label="Cancel card" confirmLabel="Confirm cancel" disabled={ui.busy} onconfirm={() => cardAction('cancel')} />{/if}
        </div>
      {:else}<h2 id="insp-title">{d ? 'Card unavailable' : 'Loading card...'}</h2>{/if}
      {#if d?.errors?.length}<p class="note bad" role="alert">{d.errors.join(' | ')}</p>{/if}
      </div>
    </section>

    {#if card}
      <Tabs {tabs} bind:value={ui.tab} label="Card detail" idPrefix="insp" />
      <section class="panel"><div class="body insp-body" id="insp-panel" role="tabpanel" aria-labelledby="insp-{ui.tab}" tabindex="-1">
        {#if ui.tab === 'overview'}
          <p class="desc">{card.body || 'No description.'}</p>
          <dl class="kv">
            <dt>ID</dt><dd><code>{card.id}</code></dd>
            <dt>Priority</dt><dd>{card.priority}</dd>
            <dt>Created</dt><dd><time datetime={card.created_at} title={clock(card.created_at)}>{relTime(card.created_at)}</time></dd>
          </dl>
          <h3>Attempts {d.attempts ? `(${d.attempts.length})` : ''}</h3>
          {#if !d.attempts}<p class="hint err">Attempts unavailable.</p>
          {:else if !d.attempts.length}<p class="hint">No attempts yet.</p>
          {:else}
            <ul class="plain stack tight">
              {#each d.attempts as a (a.id)}
                <li class="item-card">
                  <div class="between"><code>{shortId(a.id)}</code><span class="faint">reserved {relTime(a.reserved_at)}{a.finished_at ? `, finished ${relTime(a.finished_at)}` : ', not finished'}</span>
                    <button class="btn small" onclick={() => checkRun(a.id)} disabled={runs[a.id]?.loading}>Check run</button></div>
                  {#if runs[a.id]?.run}
                    {@const r = runs[a.id].run}
                    <p class="sub">Run <code>{shortId(r.id)}</code> worker {r.worker}: {r.state}{r.terminal ? `, terminal ${r.terminal}` : ''}, failures {r.failures}, last heartbeat {relTime(r.last_heartbeat)}</p>
                  {:else if runs[a.id]?.error}<p class="sub err">{runs[a.id].error}</p>{/if}
                </li>
              {/each}
            </ul>
          {/if}
          <h3>Action receipts</h3>
          <Receipts target={card.title} limit={5} />
        {:else if ui.tab === 'workspace'}
          <dl class="kv">
            <dt>File owner</dt><dd>{d.workspace ? d.workspace.file_owner ?? 'Unclaimed' : 'Unavailable'}</dd>
            <dt>Mode</dt><dd>{d.workspace?.mode ?? 'Unavailable'}</dd>
            <dt>Budget</dt><dd>{d.budget?.status ?? 'Unavailable'}</dd>
          </dl>
          <p class="hint">Values are what the controller reports. Claims and budgets are enforced by the controller, not by this page.</p>
        {:else if ui.tab === 'patch'}
          {#if !d.patch}<p class="hint err">Patch unavailable.</p>
          {:else if !d.patch.length}<p class="hint">No recorded changes.</p>
          {:else}
            <p class="hint">The controller records the full file content after each edit, not a line diff. Each file shows its base and result revisions.</p>
            {#each d.patch as p, i (i)}
              <figure class="diff">
                <figcaption>
                  <b class="truncate">{p.path}</b>
                  <span class="faint small">owner {p.owner} | claim gen {p.claim_generation}</span>
                  <code class="faint">{shortId(p.base_revision)} -> {shortId(p.result_revision)}</code>
                </figcaption>
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <pre tabindex="0" aria-label="Content of {p.path} after edit">{#each lines(p.after) as l, n (n)}<span class="ln">{n + 1}</span>{l}
{/each}</pre>
              </figure>
            {/each}
          {/if}
        {:else if ui.tab === 'checks'}
          {#if !checks}<p class="hint err">Checks unavailable. This is not the same as not run.</p>
          {:else if !checks.length}
            <p><code class="state not_run">not_run</code></p>
            <p class="hint">No check has been recorded for this card. A missing check is never treated as passed.</p>
          {:else}
            <p class="muted">{checks.length} recorded | {checks.length - failed} passed | {failed} failed</p>
            <ul class="plain">
              {#each checks as c, i (i)}
                <li class="ev"><span class="grow">{c.name}</span><code class="state {c.state}">{c.state}</code>
                  <span class="faint xs">rev {shortId(c.revision)} | {relTime(c.recorded_at)}</span></li>
              {/each}
            </ul>
          {/if}
        {:else if ui.tab === 'activity'}
          {#if !d.events}<p class="hint err">Events unavailable.</p>{:else}<EventGroups events={d.events} />{/if}
        {:else if ui.tab === 'delegation'}
          <h3>Depends on</h3>
          {#each card.dependencies as id (id)}<button class="link block" onclick={() => selectCard(id)}>{title(id)}</button>{:else}<p class="hint">No dependencies.</p>{/each}
          <h3>Dependent work</h3>
          {#each dependents as c (c.id)}<button class="link block" onclick={() => selectCard(c.id)}>{c.title}</button>{:else}<p class="hint">No cards depend on this card.</p>{/each}
          <p class="hint">Dependency links describe prerequisites. The controller exposes no delegation or accepted-contract endpoint yet, so child assignments and contract versions are not shown here.</p>
        {:else if ui.tab === 'publish'}
          <dl class="kv">
            <dt>Policy</dt><dd><code>{ui.settings?.policy ?? 'Unavailable'}</code></dd>
            <dt>Enforced by</dt><dd>{ui.settings?.enforced_by ?? 'Unavailable'}</dd>
            <dt>Evidence</dt>
            <dd>{#if !checks}unavailable{:else if !checks.length}<code class="state not_run">not_run</code>{:else if failed}<code class="state failed">failed</code> ({failed} of {checks.length}){:else}<code class="state passed">passed</code> ({checks.length} recorded){/if}</dd>
          </dl>
          <p class="hint">The policy is read-only here and enforced by the controller. The API does not expose the publication target, candidate revision or required-check list, so this tab cannot claim a card is ready to publish.</p>
          <form class="inline-form" onsubmit={lookupEffect}>
            <label class="field"><span>Look up an effect by key</span><input bind:value={effectKey} required spellcheck="false"></label>
            <button class="btn small" disabled={!effectKey.trim()}>Look up</button>
          </form>
          {#if effectErr}<p class="note bad" role="alert">{effectErr}</p>{/if}
          {#if effect}<dl class="kv"><dt>Status</dt><dd>{effect.status}</dd><dt>Intent</dt><dd><code>{shortId(effect.intent_id)}</code></dd><dt>Result</dt><dd>{effect.result_ref ?? 'none'}</dd></dl>{/if}
        {:else if ui.tab === 'knowledge'}
          {#if artifactErr}<p class="note bad" role="alert">{artifactErr}</p>
          {:else if !artifacts}<p class="hint">Loading artifacts...</p>
          {:else if !artifacts.length}<p class="hint">No artifacts are linked to this card (owner kind "card").</p>
          {:else}
            <ul class="plain">{#each artifacts as a (a.id)}<li class="art"><b>{a.kind}</b> <code class="faint">{a.reference}</code><br><span class="muted">{a.summary}</span></li>{/each}</ul>
          {/if}
          <button class="btn small" onclick={() => (ui.view = 'knowledge')}>Open project knowledge</button>
        {/if}
      </div></section>
    {/if}
  {/if}
</section>
