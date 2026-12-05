<script>
  // Per-agent tool permissions (GET and PUT /api/permissions/:agent) and the approvals waiting for an operator decision.
  // The controller evaluates and enforces the rules. The preview below only mirrors its rule so the operator can see which rule would win.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import Combo from './Combo.svelte';
  import RulePicker from './RulePicker.svelte';
  import ApprovalChoices from './ApprovalChoices.svelte';
  import AgentChangeReview from './AgentChangeReview.svelte';
  import {approvalBody, isAgentChange} from '../lib/agentChangeReview.js';
  import {ui, submit, need, refreshAgents, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('PUT', '/permissions/agent'));
  import {api, put, post, enc} from '../lib/api.js';
  import {relTime, clock, shortId} from '../lib/format.js';
  import {savedState} from '../lib/catalog.js';
  import {PERMISSIONS, PERMISSION_FIELDS, permissionOrder, permissionSet, patternProblem, rulesProblem, evaluatePermission, permissionPayload, sameSet, permissionAgents} from '../lib/orchestrator.js';
  const fieldNames = {path: 'Path', command: 'Command', host: 'Host', server: 'MCP server', name: 'MCP tool name', skill: 'Skill', agent: 'Subagent'};
  const examples = {path: 'src/**', command: 'git push*', host: '*.github.com', server: 'docs-*', name: 'search', skill: 'deploy-*', agent: 'reviewer'};

  let agent = $state(''), saved = $state(null), setErr = $state(''), def = $state('deny'), rules = $state([]), loading = $state(false);
  let savedFlag = $state('unknown'), savedErr = $state(''), defSel = $state();
  let pending = $state(null), pendErr = $state(''), decideErr = $state(''), filter = $state('all'), probe = $state(''), sums = $state([]);
  const choices = $derived(permissionAgents({orchestrator: ui.agentsGlobal?.name ?? 'orchestrator', agents: ui.agents ?? []}));
  const order = $derived(permissionOrder(rules, saved?.order));
  const draft = $derived({default: def, rules, order});
  const firstSave = $derived(savedFlag === 'unsaved');
  const dirty = $derived(!!saved && !sameSet(saved, draft));
  const problem = $derived(rulesProblem(rules, order));
  let probeResource = $state({});
  const preview = $derived(probe.trim() ? evaluatePermission(draft, probe.trim(), {...probeResource, project: ui.project}) : null);
  const shown = $derived((pending ?? []).filter(r => filter === 'all' || r.agent === filter));
  const agentsInPending = $derived([...new Set((pending ?? []).map(r => r.agent))].sort());

  async function loadSet() {
    saved = null; setErr = ''; if (!agent) return;
    const id = agent; loading = true;
    savedFlag = 'unknown'; savedErr = '';
    try { const s = permissionSet(await api(`/permissions/${enc(id)}`)); if (id !== agent) return; saved = s; def = s.default; rules = s.rules.map(r => ({...r})); }
    catch (e) { if (id === agent) setErr = e.message; } finally { loading = false; }
    // The policy answer is the same for "never saved" and "saved on purpose as deny-all". This asks which one it is.
    try { const r = await api(`/permissions/${enc(id)}/saved`); if (id === agent) savedFlag = savedState(r); } catch (e) { if (id === agent) { savedFlag = 'unknown'; savedErr = e.message; } }
  }
  async function loadPending() {
    try { pending = await api('/permissions/pending'); pendErr = ''; } catch (e) { pendErr = e.message; }
  }
  onMount(() => { refreshAgents(); loadPending(); const t = setInterval(() => !document.hidden && !ui.busy && loadPending(), 5000); return () => clearInterval(t); });
  $effect(() => { agent; loadSet(); });

  const save = () => submit(async () => { const r = await put(`/permissions/${enc(agent)}`, permissionPayload(def, rules, order)); await loadSet(); return r; }, `Permissions saved for ${agent}.`, agent);
  const decide = (r, verb, remember, reviewedHash) => submit(async () => {
    const body = approvalBody(r.tool, verb, r.remember_options?.length && remember, reviewedHash);
    await post(`/permissions/approvals/${enc(r.id)}/${verb}`, body);
  }, `${verb === 'approve' ? 'Approved' : 'Denied'} ${r.tool} for ${r.agent}.`, r.agent).then(async ok => {
    decideErr = ok ? '' : ui.failure;
    if (ok && remember === 'project' && agent === r.agent && !dirty) await loadSet();
    await loadPending(); return ok;
  });
  function addRule() {
    // Preserve the old exact/prefix priority when the first ordered rule is added.
    const priority = r => r.pattern?.endsWith('*') ? Array.from(r.pattern).length : Infinity;
    const prior = order === 'legacy' ? [...rules].reverse().sort((a, b) => priority(a) - priority(b)) : rules;
    rules = [...prior, {tool: '', permission: 'ask'}];
  }
  const dropRule = i => (rules = rules.filter((_, j) => j !== i));
  const move = (i, d) => { const j = i + d; if (j < 0 || j >= rules.length) return; const x = [...rules]; [x[i], x[j]] = [x[j], x[i]]; rules = x; };
  const tone = p => (p === 'allow' ? 'ok' : p === 'ask' ? 'warn' : 'bad');
</script>

<div class="stack">
  <p class="hint"><b>The controller enforces tool permissions.</b><InfoNote topic="tool permissions"><b>The controller enforces tool permissions.</b> This page edits the policy and records your decisions. An agent that has no saved policy is denied everything, and a saved policy that denies everything denies the same way, so this page asks the controller which one it is.</InfoNote></p>

  <section class="panel" aria-labelledby="tp-h">
    <header><h2 id="tp-h">Tool permissions</h2></header>
    <div class="body">
      <Combo label="Agent" bind:value={agent} options={choices} loading={ui.agents === null && !ui.agentsError} error={ui.agentsError}
        empty="No agent is defined. Define one in Agents first." placeholder="Search agents by name" hint="Permissions are kept per agent name. The list shows the orchestrator and every defined agent." />
      {#if !agent}<p class="hint">Choose an agent to read and edit its tool policy.</p>
      {:else if setErr}<p class="note bad" role="alert">Could not read the policy for {agent}: {setErr}</p>
      {:else if loading || !saved}<p class="hint">Loading the policy...</p>
      {:else}
        {#if savedFlag === 'unsaved'}
          <div class="note warn" role="status" data-saved-state="unsaved"><b>No saved policy for {agent}: deny-all default.</b> Nothing was ever saved for this agent, so the controller denies every tool. That is the default, not a choice someone made.
            <div class="cluster" style="margin-top:var(--s-2)"><button type="button" class="btn small primary" onclick={() => defSel?.focus()} data-create-policy>Create a policy</button><span class="faint xs">Choose a default and add rules below, then press Create policy.</span></div></div>
        {:else if savedFlag === 'saved'}
          <p class="note info" role="status" data-saved-state="saved"><b>Saved policy.</b> A policy was saved for {agent}{saved?.default === 'deny' && !saved?.rules.length ? ', and it deliberately denies everything' : ''}.</p>
        {:else if savedErr}<p class="note warn" role="status" data-saved-state="unknown">Whether a policy was saved for {agent} could not be read ({savedErr}), so the page does not say which it is.</p>{/if}
        <div class="rule-explain item-card" data-explain>
          <h3 class="eyebrow">How a rule is chosen <InfoNote topic="rule order">Last match wins for ordered policies. Put broad rules first and exceptions below them. Adding an ordered rule converts a legacy policy without changing the priority of its existing rules.</InfoNote></h3>
          {#if order === 'last_match'}
            <p><b>Last match wins.</b> The controller checks rules from top to bottom. If no rule matches, the default applies. Use <code>*</code> for zero or more characters and <code>?</code> for one character. Empty resource fields match any value.</p>
          {:else}
          <p><b>Legacy policy.</b> This policy uses exact names and prefixes.</p>
          <ol class="plain steps-list">
            <li><b>An exact name wins.</b> The rule <code>read_file</code> beats <code>read*</code> for the tool <code>read_file</code>.</li>
            <li><b>Otherwise the longest prefix wins.</b> A pattern ending in <code>*</code> is a prefix. <code>read_f*</code> beats <code>read*</code>. Only a trailing <code>*</code> is a wildcard.</li>
            <li><b>Equal prefixes: the first rule wins.</b> Order matters only here, so a repeated pattern does nothing.</li>
            <li><b>No rule matches: the default applies.</b></li>
          </ol>
          {/if}
        </div>
        <form class="form" onsubmit={e => { e.preventDefault(); if (!problem && (dirty || firstSave)) save(); }} aria-label="Policy for {agent}">
          <label class="field narrow"><span>Default when no rule matches</span>
            <select bind:value={def} bind:this={defSel}>{#each PERMISSIONS as p (p)}<option value={p}>{p}</option>{/each}</select></label>
          <h3 class="eyebrow">Rules {rules.length ? `(${rules.length})` : ''}</h3>
          {#if !rules.length}<p class="hint">No rules. Every tool gets the default.</p>{/if}
          <ol class="plain rules" aria-label="Rules for {agent}">
            {#each rules as r, i (i)}
              {@const legacy = typeof r.pattern === 'string'}
              {@const bad = legacy ? patternProblem(r.pattern) : ''}
              <li class="rule" data-rule={i}>
                {#if legacy}
                  <RulePicker class="grow" label="Tool pattern" note="(legacy)" bind:value={r.pattern} mode="legacy" placeholder="read* or read_file" invalid={r.pattern !== '' && !!bad} summaryId="rm-{i}" bind:summary={sums[i]} />
                {:else}
                  <RulePicker class="grow" label="Tool pattern" bind:value={r.tool} mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder="read, read* or mcp" summaryId="rm-{i}" bind:summary={sums[i]} />
                {/if}
                <label class="field"><span>Permission</span>
                  <select bind:value={r.permission}>{#each PERMISSIONS as p (p)}<option value={p}>{p}</option>{/each}</select></label>
                <span class="cluster rule-acts">
                  <button type="button" class="btn small ghost" disabled={i === 0} onclick={() => move(i, -1)} aria-label="Move rule {i + 1} up">Up</button>
                  <button type="button" class="btn small ghost" disabled={i === rules.length - 1} onclick={() => move(i, 1)} aria-label="Move rule {i + 1} down">Down</button>
                  <button type="button" class="btn small" onclick={() => dropRule(i)} aria-label="Remove rule {i + 1}">Remove</button></span>
                {#if r.pattern !== '' && bad}<p class="hint bad-t">{bad}</p>{/if}
                <p class="hint" id="rm-{i}" class:bad-t={sums[i]?.tone === 'bad'} data-matches>{sums[i]?.text ?? ''}{#if sums[i]?.retry}{' '}<button type="button" class="link" onclick={sums[i].retry}>Retry</button>{/if}</p>
                {#if !legacy}
                  <details class="rule-resource" open={PERMISSION_FIELDS.some(field => !!r[field])}>
                    <summary class="small">Resource matchers{r.literal ? ' (exact approval)' : ''}{r.project ? ` · ${projectLabel(r.project)}` : ''}</summary>
                    <div class="stack tight">
                      {#if isAgentChange(r.tool)}
                        <p class="hint">To let an agent propose changes, limit the rule to the current project. Each change still needs approval.</p>
                        {#if ui.project && !r.literal && !r.project}
                          <div><button type="button" class="btn small" onclick={() => { r.project = ui.project; }}>Limit to {projectLabel(ui.project)}</button></div>
                        {/if}
                      {/if}
                      {#each PERMISSION_FIELDS.filter(field => !r.literal || r[field]) as field (field)}
                        {#if field === 'server'}<RulePicker label={fieldNames[field]} bind:value={r[field]} source="mcp-servers" mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder={examples[field]} />
                        {:else if field === 'name'}<RulePicker label={fieldNames[field]} bind:value={r[field]} source="mcp-tools" serverPattern={r.server ?? ''} mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder={examples[field]} />
                        {:else}<label class="field"><span>{fieldNames[field]}</span><input bind:value={r[field]} readonly={r.literal} autocomplete="off" spellcheck="false" placeholder={examples[field]}></label>{/if}
                      {/each}
                      {#if r.tool === 'browser' || r.host}
                        <p class="hint">For Browser, a host rule applies to the URL passed to Open. It does not check redirect targets or later navigation. Those follow the project's browser allowlist.</p>
                      {/if}
                    </div>
                  </details>
                {/if}
              </li>
            {/each}
          </ol>
          <div class="cluster"><button type="button" class="btn small" onclick={addRule}>Add rule</button></div>
          {#if problem}<p class="hint bad-t" role="status">{problem}</p>{/if}
          <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !(dirty || firstSave) || !!adminNeed} data-save>{firstSave ? 'Create policy' : 'Save policy'}</button><RoleNeed need={adminNeed} what="Save policy" />
            <button type="button" class="btn" disabled={!dirty} onclick={loadSet}>Discard changes</button>
            {#if dirty}<span class="faint small">Unsaved changes</span>{/if}</div>
        </form>

        <div class="item-card" data-preview>
          <h3 class="eyebrow">Check a tool and resource</h3>
          <RulePicker class="narrow" label="Tool name" bind:value={probe} mode="exact" quiet placeholder="read" />
          {#if probe.trim() && rules.some(r => r.tool)}
            <details><summary class="small">Normalized resource (optional)</summary>
              <p class="hint">Enter one path, command part, host, or other resource as the controller sees it.</p>
              {#each PERMISSION_FIELDS.filter(field => rules.some(r => r[field])) as field (field)}
                <label class="field narrow"><span>Preview {fieldNames[field].toLowerCase()}</span><input bind:value={probeResource[field]} autocomplete="off" spellcheck="false"></label>
              {/each}
            </details>
          {/if}
          {#if preview}<p class="note {tone(preview.permission) === 'ok' ? 'ok' : tone(preview.permission) === 'bad' ? 'bad' : 'warn'}" role="status" data-verdict><b>{preview.permission}</b>: {preview.why}. This uses the draft policy and the current project.</p>{/if}
          {#if ['board_ready_card', 'board_archive_card', 'board_move_card'].includes(probe.trim())}
            <p class="hint">The controller also checks card state. Ready, archive and cancel require approval unless a matching rule explicitly allows them.</p>
          {/if}
        </div>
      {/if}
    </div>
  </section>

  <section class="panel" aria-labelledby="pa-h">
    <header><h2 id="pa-h">Pending approvals {#if pending}<span class="count">{pending.length}</span>{/if}</h2>
      <div class="cluster">
        {#if agentsInPending.length > 1}<label class="sel"><span class="sr">Show agent</span><select bind:value={filter}><option value="all">All agents</option>{#each agentsInPending as a (a)}<option value={a}>{a}</option>{/each}</select></label>{/if}
        <button class="btn small" onclick={loadPending}>Refresh</button></div></header>
    <div class="body">
      <p class="hint">To decide an agent creation request, open its approval card in Chat and review the proposed definition.</p>
      {#if pendErr}<p class="note bad" role="alert">{pendErr.includes('(404)') ? 'This controller has no approvals endpoint (HTTP 404). ' : 'Approvals could not be read. '}{pendErr}</p>
      {:else if !pending}<p class="hint">Loading approvals...</p>
      {:else if !pending.length}<div class="empty left"><h3>Nothing is waiting</h3><p>An agent asks here when its policy says <code>ask</code> for a tool. Approved and denied requests leave this list.</p></div>
      {:else if !shown.length}<p class="hint">No pending approval for this agent.</p>
      {:else}
        <ul class="plain stack tight" aria-label="Pending approvals, oldest first">
          {#each shown as r (r.id)}
            <li class="item-card" data-approval={r.id}>
              <div class="between"><span class="cluster"><span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>pending</span><b>{r.agent}</b> asks to run <code>{r.tool}</code></span>
                <time class="faint xs" datetime={r.created_at} title={clock(r.created_at)}>{relTime(r.created_at, ui.now)}</time></div>
              <dl class="kv small-kv">
                {#if r.project}<dt>Project</dt><dd>{projectLabel(r.project)}</dd>{/if}
                <dt>Arguments hash</dt><dd><code class="wrap-any">{r.arguments_hash || 'none'}</code></dd><dt>Request</dt><dd><code class="faint">{shortId(r.id)}</code></dd>
              </dl>
              {#snippet actions(reviewedHash)}
                <div class="cluster">
                  <ApprovalChoices resources={r.resources} options={r.remember_options} disabled={ui.busy || (isAgentChange(r.tool) && !reviewedHash)} confirm onapprove={remember => decide(r, 'approve', remember, reviewedHash)} />
                  <button class="btn small danger" disabled={ui.busy} onclick={() => decide(r, 'deny')} aria-label="Deny {r.tool} for {r.agent}">Deny</button></div>
              {/snippet}
              {#if isAgentChange(r.tool)}<AgentChangeReview row={r} requestId={r.id} tool={r.tool} {actions} />
              {:else}{@render actions()}{/if}
            </li>
          {/each}
        </ul>
      {/if}
      {#if decideErr}<p class="note bad" role="alert" data-decide-error>The decision was not recorded: {decideErr}</p>{/if}
    </div>
  </section>
</div>

<style>
  .rule-resource { grid-column: 1 / -1; min-width: 0; }
  .rule-resource .stack { margin-block-start: var(--s-2); }
</style>
