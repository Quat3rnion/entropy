<script>
  // One request for root rights, inside InteractionCard. The operator sees the machine, the user, the exact script and the files, and
  // approves or declines this one run. The password lives only in the field until the request is sent.
  import {untrack, tick} from 'svelte';
  import RoleNeed from './RoleNeed.svelte';
  import RootText from './RootText.svelte';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import {api, post} from '../lib/api.js';
  import {clock, relTime} from '../lib/format.js';
  import {interactionPath, normalizeRow} from '../lib/interactions.js';
  import {rootPath, heldTime, textSize, textWarnings, isShort} from '../lib/root.js';
  /** row: the interaction; onrow(row): the stored row changed. */
  let {row, onrow} = $props();
  const uid = 'root-' + Math.random().toString(36).slice(2, 8);
  let view = $state(null), viewErr = $state(''), password = $state(''), passwordEl = $state(), note = $state(''), sending = $state(false), err = $state('');
  let declining = $state(false), readEnd = $state(false), box = $state(), noteEl = $state();

  const p = $derived(row.payload ?? {});
  const spec = $derived(p.spec ?? {});
  // Every label comes from the signed target, never from a stored free text.
  const machine = $derived(spec.target?.host ?? '');
  const login = $derived(spec.target?.user ?? '');
  const name = $derived(`root on ${machine}`);
  const answer = $derived(row.answer ?? {});
  const pending = $derived(row.state === 'pending');
  const running = $derived(pending && answer.run === 'running');
  const needRole = $derived(need('POST', rootPath(row.id)));
  const can = $derived(pending && !running && !needRole && !sending && !!view);
  const held = $derived(view?.held_until ?? '');
  // Over plain HTTP from another device, no password leaves this page.
  const clear = $derived(view?.encrypted === false);
  const askPassword = $derived(!!view?.needs_password && !held && !clear);
  const content = path => view?.files?.find(f => f.path === path)?.content;
  const unshown = $derived(view ? (spec.files ?? []).filter(f => content(f.path) == null) : []);
  const where = $derived(row.card_id ? 'this card' : 'this chat');
  const warnings = $derived(textWarnings(spec.script));
  // Run as root waits until the end of the script was on the screen: by scroll, or by the control after its last line.
  function measure() { if (box && box.clientHeight > 0 && box.scrollTop + box.clientHeight >= box.scrollHeight - 2) readEnd = true; }
  function toEnd() { if (box) box.scrollTop = box.scrollHeight; readEnd = true; }
  $effect(() => {
    if (!box) return;
    const watch = new ResizeObserver(measure);
    watch.observe(box);
    return () => watch.disconnect();
  });

  async function loadView() {
    const id = row.id; viewErr = '';
    try { const v = await post(rootPath(id, 'view'), {}); if (id === row.id) view = v; }
    catch (e) { if (id === row.id) viewErr = e.message; }
  }
  async function reload() { const r = normalizeRow(await api(interactionPath(row.id))); if (r) onrow(r); }
  // The view changes with the state of the run: a held password, a notice.
  $effect(() => { row.id; row.state; answer.run; answer.notice; if (!untrack(() => needRole) && row.state === 'pending') untrack(loadView); });
  $effect(() => {
    if (!running) return;
    const timer = setInterval(() => reload().catch(() => {}), 1000);
    return () => clearInterval(timer);
  });

  async function act(fn, ok) {
    if (sending) return; sending = true; err = '';
    const done = await submit(fn, ok, name);
    if (!done) err = ui.failure || 'Another action is still running. Try again when it finishes.';
    try { await reload(); if (pending) await loadView(); } catch (e) { err ||= e.message; }
    sending = false;
  }
  function run(e) {
    e?.preventDefault();
    if (!can || !readEnd || (askPassword && !password)) return;
    // Take the value out of the field before the request.
    const body = {digest: p.digest, use_held: !!held && !clear, ...(askPassword ? {password} : {})};
    password = ''; if (passwordEl) passwordEl.value = '';
    act(() => post(rootPath(row.id), body), `Approved "${name}".`);
  }
  async function startDecline() { declining = true; password = ''; await tick(); noteEl?.focus(); }
  const decline = () => { password = ''; act(() => post(rootPath(row.id, 'decline'), note.trim() ? {note: note.trim()} : {}), `Declined "${name}".`); };
  const stop = () => act(() => post(rootPath(row.id, 'stop'), {}), 'Stop sent.');
  const forget = () => act(() => post(rootPath(row.id, 'forget'), {}), 'Forgot the password.');
</script>

<div class="rr" data-root-request>
  <p class="rr-big" data-root-target><span class="faint">On</span> <b class="wrap-any">{machine}</b> <b data-root-user>as root</b></p>
  <dl class="kv small-kv">
    {#if spec.target?.ssh}<dt>Login</dt><dd class="wrap-any">{login}@{machine}, port {spec.target.port}</dd>
      {#each spec.target.fingerprints ?? [] as f (f)}<dt>Host key</dt><dd class="wrap-any"><code>{f}</code></dd>{/each}
      {#if spec.target.identity}<dt>Identity file</dt><dd><RootText value={spec.target.identity} /></dd>{/if}
    {:else}<dt>Machine</dt><dd>The controller computer</dd>{/if}
    <dt>Agent</dt><dd class="wrap-any">{row.agent || 'unknown'}{#if view?.card_title} on card <b>{view.card_title}</b>{:else if row.session_id} in chat{/if}</dd>
    {#if row.created_at}<dt>Asked</dt><dd><time datetime={row.created_at} title={clock(row.created_at)}>{relTime(row.created_at, ui.now)}</time></dd>{/if}
    <dt>Time limit</dt><dd>{spec.timeout_secs} s</dd>
    <dt>Reason</dt><dd><RootText value={p.reason} data-root-reason /></dd>
    <dt>Undo</dt><dd><RootText value={p.undo} data-root-undo /></dd>
  </dl>
  {#if p.outside_sandbox}<p class="note warn slim" data-root-unsandboxed>This project requires a sandbox. This script runs outside the sandbox.</p>{/if}

  <h4 id="{uid}-s">Script <span class="faint xs" data-root-size>{textSize(spec.script)}</span></h4>
  {#each warnings as w (w.line)}<p class="note warn slim" data-root-warning>{w.text}</p>{/each}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
  <div class="rr-box" bind:this={box} onscroll={measure} tabindex="0" role="region" aria-labelledby="{uid}-s" data-root-box>
    <RootText block value={spec.script} marks={warnings} data-root-script />
    <button type="button" class="btn small" onfocus={toEnd} onclick={toEnd} data-root-end>End of the script</button>
  </div>

  {#each spec.files ?? [] as f (f.path)}
    <div class="rr-file" data-root-file>
      <p class="wrap-any"><b><RootText value={f.path} /></b> <span class="faint xs">{content(f.path) != null ? textSize(content(f.path)) : `${f.size} bytes`}, SHA-256 <code class="wrap-any">{f.sha256}</code></span></p>
      {#if content(f.path) != null}{#each textWarnings(content(f.path)) as w (w.line)}<p class="note warn slim" data-root-warning>{w.text}</p>{/each}
        <details class="disclosure flat" open={isShort(content(f.path))}><summary>Content</summary><div class="dbody"><RootText block value={content(f.path)} marks={textWarnings(content(f.path))} data-root-content /></div></details>
      {:else if view}<p class="hint xs">The content is not shown: the file is not text, or it is too large.</p>{/if}
    </div>
  {/each}

  {#if answer.notice && pending && !running}<p class="note warn slim" role="status" data-root-notice>{answer.notice}</p>{/if}
  {#if viewErr}<div class="note bad" role="alert" data-root-view-error><p>The request could not be read: {viewErr}</p><button type="button" class="btn small" onclick={loadView}>Retry</button></div>{/if}

  {#if running}
    <div class="cluster" role="status" data-root-running><span>The script runs. Approved by {answer.approved_by}.</span>
      <button type="button" class="btn danger" disabled={sending || !!needRole} onclick={stop} data-root-stop>Stop</button></div>
  {:else if pending && declining}
    <div class="ia-form" data-root-declining>
      <label class="field"><span>Note to the agent (optional)</span><textarea rows="2" bind:this={noteEl} bind:value={note} disabled={!can} data-root-note></textarea></label>
      <div class="cluster rr-acts">
        <button type="button" class="btn primary" disabled={!can} onclick={decline} data-root-send-decline>Send decline</button>
        <button type="button" class="btn" disabled={sending} onclick={() => (declining = false)} data-root-back>Back</button>
      </div>
    </div>
  {:else if pending}
    <form class="ia-form" onsubmit={run} autocomplete="off">
      {#if clear && view.needs_password}
        <p class="note warn slim" role="status" data-root-clear>This connection is not encrypted, so Entropy does not take a root password here. Open Entropy over HTTPS, or on the computer that runs it.</p>
      {:else if askPassword}
        <label class="field"><span>sudo password of <code>{login}</code></span>
          <input bind:this={passwordEl} type="password" bind:value={password} autocomplete="off" spellcheck="false" autocapitalize="off" disabled={!can} data-root-password></label>
        <p class="hint xs">The password stays in memory for at most 30 minutes, for {where} and machine. It is not stored.</p>
        <p class="hint xs" data-root-trust>Type it only if you trust the login account <code>{login}</code>: software that runs as this account on the target can catch the password.</p>
      {:else if held}
        <p class="cluster" data-root-held><span>Password held until <b>{heldTime(held)}</b></span>
          <button type="button" class="btn small" disabled={!can} onclick={forget} data-root-forget>Forget</button></p>
      {/if}
      <p class="hint xs" data-root-limit>With the sandbox off, agents run as the same user as Entropy. This protects against mistakes, not against software that attacks your account.</p>
      {#if unshown.length}<p class="note warn slim" data-root-unshown>{unshown.length === 1 ? '1 file is' : `${unshown.length} files are`} not shown in full: {#each unshown as f (f.path)}<RootText value={f.path} />{' '}{/each}. Check {unshown.length === 1 ? 'it' : 'them'} on the machine before you approve.</p>{/if}
      {#if !readEnd}<p class="hint xs" id="{uid}-end" data-root-read-first>Scroll the script to its end to enable Run as root.</p>{/if}
      <div class="cluster rr-acts">
        <button type="submit" class="btn primary" disabled={!can || !readEnd || (askPassword && !password)} aria-describedby={readEnd ? undefined : `${uid}-end`} data-root-run>{sending ? 'Sending...' : 'Run as root'}</button>
        <button type="button" class="btn" disabled={!can} onclick={startDecline} data-root-decline>Decline</button>
        <RoleNeed need={needRole} what="approving" />
      </div>
    </form>
  {:else if row.state === 'answered'}
    <div class="stack tight" data-root-result={answer.run}>
      <p class="note slim" class:ok={answer.run === 'done' && answer.exit_code === 0} class:warn={!(answer.run === 'done' && answer.exit_code === 0)} role="status">
        {answer.run === 'done' ? `The script ran. Exit code ${answer.exit_code}.` : answer.run === 'failed' ? 'The script did not run.' : 'Unknown state. Check the machine before you repeat.'}
        {answer.message ?? ''}{#if answer.approved_by}{' '}Approved by {answer.approved_by}.{/if}</p>
      {#each ['stdout', 'stderr'] as stream (stream)}{#if answer[stream]}<div><p class="faint xs">{stream}{answer.truncated ? ' (cut)' : ''}</p><RootText block value={answer[stream]} data-root-output={stream} tabindex="0" /></div>{/if}{/each}
    </div>
  {:else if row.state === 'declined' && answer.note}<p class="hint"><RootText value={answer.note} /></p>{/if}
  <p class="faint xs wrap-any">Digest <code class="wrap-any">{p.digest}</code></p>
  {#if err}<p class="note bad slim" role="alert" data-root-error>{err}</p>{/if}
</div>

<style>
  .rr { display: grid; grid-template-columns: minmax(0, 1fr); gap: var(--s-2); }
  .rr p, .rr h4 { margin: 0; }
  .rr-big { font-size: var(--fs-lg); line-height: 1.4; }
  /* Not a grid: a grid would shrink the script to fit, and the box would not scroll. */
  .rr-box { max-height: 20rem; overflow: auto; }
  .rr-box :global(pre.root-text) { max-height: none; overflow: visible; margin-bottom: var(--s-2); }
  @media (max-width: 760px) { .rr-acts :global(.btn) { flex: 1 1 100%; min-height: var(--ctl); } }
</style>
