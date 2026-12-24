<script>
  import {registerDraft} from '../lib/unsaved.js';
  // The controller evaluates and enforces the rules. The preview below only mirrors its rule so the operator can see which rule would win.
  import EditConflict from './EditConflict.svelte';
  import {conflictError, conflictRows, mergeEdit} from '../lib/editConflict.js';
  import InfoNote from './InfoNote.svelte';
  import {onMount, tick, untrack} from 'svelte';
  import RulePicker from './RulePicker.svelte';
  import {isAgentChange} from '../lib/agentChangeReview.js';
  import {ui, submit, need, projectLabel} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  import {api, put, enc} from '../lib/api.js';
  import {savedState} from '../lib/catalog.js';
  import {PERMISSIONS, PERMISSION_FIELDS, permissionOrder, permissionSet, patternProblem, rulesProblem, evaluatePermission, permissionPayload, sameSet} from '../lib/orchestrator.js';
  const fieldNames = {path: 'Path', command: 'Command', host: 'Host', server: 'MCP server', name: 'MCP tool name', skill: 'Skill', agent: 'Subagent'};
  const examples = {path: 'src/**', command: 'git push*', host: '*.github.com', server: 'docs-*', name: 'search', skill: 'deploy-*', agent: 'reviewer'};

  let {agent, embedded = false, project, ondirty} = $props();
  const scope = $derived(project || ui.project);
  const policyPath = $derived(`/permissions/${enc(agent)}`);
  const adminNeed = $derived(embedded && !['admin', 'owner'].includes(ui.auth.principal?.role)
    ? 'admin' : need('PUT', policyPath, {signedIn: embedded}));
  const readOnly = $derived(embedded && !!adminNeed);
  let saved = $state(null), setErr = $state(''), saveError = $state(''), saveNotice = $state(''), def = $state('deny'), rules = $state([]);
  let savedFlag = $state('unknown'), savedErr = $state(''), defSel = $state();
  let conflict = $state.raw(null), blockedSave = $state(''), reloadingDraft = $state(false);
  let probe = $state('');
  const order = $derived(permissionOrder(rules, saved?.order));
  const draft = $derived({default: def, rules, order});
  const firstSave = $derived(savedFlag === 'unsaved');
  const dirty = $derived(!!saved && !sameSet(saved, draft));
  const problem = $derived(rulesProblem(rules, order));
  let probeResource = $state({});
  const preview = $derived(probe.trim() ? evaluatePermission(draft, probe.trim(), {...probeResource, project: scope}) : null);

  let request = 0, basePolicy = '';
  // Ignore JSON member order, but keep every matcher exactly as the controller sent it and keep rule order.
  const policyKey = raw => JSON.stringify(raw, (_, v) => v && typeof v === 'object' && !Array.isArray(v)
    ? Object.fromEntries(Object.keys(v).sort().map(k => [k, v[k]])) : v);
  const readPolicy = path => api(path, {cache: 'no-store'});
  async function readFlag(path) {
    // A saved deny-all and the controller default have the same rules.
    const flag = savedState(await api(`${path}/saved`, {cache: 'no-store'}));
    if (flag === 'unknown') throw new Error('The controller did not report whether a policy was saved.');
    return flag;
  }
  function usePolicy(raw) {
    const s = permissionSet(raw);
    basePolicy = policyKey(raw); conflict = null;
    saved = s; def = s.default; rules = s.rules.map(r => ({...r}));
  }
  // Another user or an agent changed the policy first. Keep the edited part and show that policy; the next save replaces it.
  // The rules and their order are one part: rules from two policies are never mixed.
  function takeNewer(raw, flag) {
    const now = permissionSet(raw), mine = permissionPayload(def, $state.snapshot(rules), order);
    const merged = mergeEdit(mine, $state.snapshot(saved), now, [['rules', 'order']]);
    usePolicy(raw); savedFlag = flag;
    def = merged.form.default; rules = merged.form.rules.map(r => ({...r}));
    conflict = conflictRows(merged.changes, {default: 'Default', rules: 'Rules', order: 'Rule order'}, ({field, value}) => (field === 'rules' ? (value ?? []).map((r, i) => `${i + 1}. ${JSON.stringify(r)}`).join('\n') || 'No rules' : undefined));
  }
  export async function reload(keepUntilRead = false) {
    const seq = ++request, path = policyPath;
    reloadingDraft = keepUntilRead === true;
    if (!reloadingDraft) { saved = null; savedFlag = 'unknown'; blockedSave = ''; }
    setErr = ''; saveError = ''; saveNotice = ''; savedErr = '';
    if (!agent) return;
    try {
      const s = await readPolicy(path);
      if (seq !== request) return;
      if (!reloadingDraft) usePolicy(s);
      const flag = await readFlag(path);
      if (seq !== request) return;
      if (reloadingDraft) usePolicy(s);
      savedFlag = flag; blockedSave = '';
    } catch (e) {
      if (seq !== request) return;
      if (reloadingDraft) blockedSave = `Could not reload the current policy: ${e.message}`;
      else if (saved) savedErr = e.message;
      else setErr = e.message;
    } finally { if (seq === request) reloadingDraft = false; }
  }
  $effect(() => {
    // Editing a definition refreshes its props, not its policy identity.
    policyPath;
    untrack(reload);
    return () => { request++; };
  });
  $effect(() => { ondirty?.(dirty); });
  // In the agent dialog the dialog owns the question. Here, another agent or section asks before the edited rules are lost.
  onMount(() => embedded ? undefined : registerDraft({scope: 'policy', get label() { return `tool policy of ${agent}`; }, dirty: () => dirty && !readOnly, discard: () => { def = saved.default; rules = saved.rules.map(r => ({...r})); }}));

  async function save() {
    if (!agent || !saved || adminNeed || ui.busy || reloadingDraft || problem || !(dirty || firstSave)) return;
    const path = policyPath, id = agent, seq = request, base = basePolicy, flag = savedFlag;
    const message = `Permissions saved for ${id}.`, mine = permissionPayload(def, $state.snapshot(rules), order);
    saveError = ''; saveNotice = ''; blockedSave = '';
    const ok = await submit(async () => {
      let current, currentFlag;
      try { [current, currentFlag] = await Promise.all([readPolicy(path), readFlag(path)]); }
      catch (e) {
        if (seq === request) blockedSave = `Could not check the current policy: ${e.message}`;
        throw e;
      }
      if (seq !== request || agent !== id || adminNeed) throw new Error('The policy editor changed. Nothing was saved.');
      if (base !== policyKey(current) || flag !== currentFlag) {
        // An earlier save without an answer can be complete.
        if (currentFlag === 'saved' && policyKey(current) === policyKey(mine)) return current;
        takeNewer(current, currentFlag);
        throw conflictError('The current policy changed after this draft opened. Your changes are not saved.');
      }
      try { return await put(path, mine); }
      catch (e) {
        const now = e.unknown && await readPolicy(path).catch(() => null);
        if (now && policyKey(now) === policyKey(mine)) return now;
        throw e;
      }
    }, message, id);
    if (seq !== request) return;
    if (!ok) { saveError = ui.failure; return; }
    await reload();
    if (id === agent) saveNotice = message;
  }
  function addRule() {
    // Preserve the old exact/prefix priority when the first ordered rule is added.
    const priority = r => r.pattern?.endsWith('*') ? Array.from(r.pattern).length : Infinity;
    const prior = order === 'legacy' ? [...rules].reverse().sort((a, b) => priority(a) - priority(b)) : rules;
    rules = [...prior, {tool: '', permission: 'ask'}];
  }
  const dropRule = i => (rules = rules.filter((_, j) => j !== i));
  async function move(i, d, button) {
    const j = i + d;
    if (j < 0 || j >= rules.length) return;
    const row = button.closest('.rule-acts'), x = [...rules];
    [x[i], x[j]] = [x[j], x[i]]; rules = x;
    await tick();
    (button.disabled ? row.querySelector('button:not(:disabled)') : button)?.focus();
  }
  const tone = p => (p === 'allow' ? 'ok' : p === 'ask' ? 'warn' : 'bad');
</script>

{#if embedded && agent}
  <p class="hint">This policy applies to every definition named <b class="wrap-any">{agent}</b>, across all projects. Save the policy separately from the agent definition.</p>
  {#if readOnly}<p class="note info">Read-only. Changing tool permissions requires a signed-in administrator or owner.{#if adminNeed === 'unknown'} The controller did not report access for this action.{/if}</p>{/if}
{/if}
{#if !agent}<p class="hint">Choose an agent to read and edit its tool policy.</p>
{:else if setErr}<p class="note bad" role="alert">Could not read the policy for {agent}: {setErr} <button type="button" class="link" onclick={reload}>Retry</button></p>
{:else if !saved}<p class="hint" role="status">Loading the policy...</p>
{:else}
  {#if savedFlag === 'unsaved'}
    <div class="note warn" role="status" data-saved-state="unsaved"><b>No saved policy for {agent}: deny-all default.</b> Nothing was ever saved for this agent, so the controller denies every tool. That is the default, not a choice someone made.
      {#if !readOnly}<p class="xs" style="margin-top:var(--s-2)">To save one, choose a default and add rules below, then press Create policy. <button type="button" class="link" onclick={() => defSel?.focus()} data-create-policy>Go to the policy form</button></p>{/if}</div>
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
  <fieldset class="form policy-fields" disabled={readOnly || ui.busy || reloadingDraft} aria-label="Policy for {agent}">
    <label class="field narrow"><span>Default when no rule matches</span>
      <select bind:value={def} bind:this={defSel}>{#each PERMISSIONS as p (p)}<option value={p}>{p}</option>{/each}</select></label>
    <h3 class="eyebrow">Rules {rules.length ? `(${rules.length})` : ''}</h3>
    {#if !rules.length}<p class="hint">No rules. Every tool gets the default.</p>{/if}
    <ol class="plain rules" aria-label="Rules for {agent}">
      {#each rules as r, i (r)}
        {@const legacy = typeof r.pattern === 'string'}
        {@const bad = legacy ? patternProblem(r.pattern) : ''}
        <li class="rule" data-rule={i}>
          {#if legacy}
            <RulePicker project={scope} class="grow" label="Tool pattern" note="(legacy)" bind:value={r.pattern} mode="legacy" placeholder="read* or read_file" invalid={r.pattern !== '' && !!bad} summaryId="rm-{i}" bind:summary={r.summary} />
          {:else}
            <RulePicker project={scope} class="grow" label="Tool pattern" bind:value={r.tool} mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder="read, read* or mcp" summaryId="rm-{i}" bind:summary={r.summary} />
          {/if}
          <label class="field"><span>Permission</span>
            <select bind:value={r.permission}>{#each PERMISSIONS as p (p)}<option value={p}>{p}</option>{/each}</select></label>
          <span class="cluster rule-acts">
            <button type="button" class="btn small ghost" disabled={i === 0} onclick={e => move(i, -1, e.currentTarget)} aria-label="Move rule {i + 1} up">Up</button>
            <button type="button" class="btn small ghost" disabled={i === rules.length - 1} onclick={e => move(i, 1, e.currentTarget)} aria-label="Move rule {i + 1} down">Down</button>
            <button type="button" class="btn small" onclick={() => dropRule(i)} aria-label="Remove rule {i + 1}">Remove</button></span>
          {#if r.pattern !== '' && bad}<p class="hint bad-t">{bad}</p>{/if}
          <p class="hint" id="rm-{i}" class:bad-t={r.summary?.tone === 'bad'} data-matches>{r.summary?.text ?? ''}{#if r.summary?.retry}{' '}<button type="button" class="link" onclick={r.summary.retry}>Retry</button>{/if}</p>
          {#if !legacy}
            <details class="rule-resource" open={PERMISSION_FIELDS.some(field => !!r[field])}>
              <summary class="small">Resource matchers{r.literal ? ' (exact approval)' : ''}{r.project ? ` · ${projectLabel(r.project)}` : ''}</summary>
              <div class="stack tight">
                {#if isAgentChange(r.tool)}
                  <p class="hint">To let an agent propose changes, limit the rule to the current project. Each change still needs approval.</p>
                  {#if scope && !r.literal && !r.project}
                    <div><button type="button" class="btn small" onclick={() => { r.project = scope; }}>Limit to {projectLabel(scope)}</button></div>
                  {/if}
                {/if}
                {#each PERMISSION_FIELDS.filter(field => !r.literal || r[field]) as field (field)}
                  {#if field === 'server'}<RulePicker project={scope} label={fieldNames[field]} bind:value={r[field]} source="mcp-servers" mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder={examples[field]} />
                  {:else if field === 'name'}<RulePicker project={scope} label={fieldNames[field]} bind:value={r[field]} source="mcp-tools" serverPattern={r.server ?? ''} mode={r.literal ? 'literal' : 'glob'} readonly={r.literal} placeholder={examples[field]} />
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
    <div class="cluster"><button type="button" class="btn primary" onclick={save} disabled={ui.busy || !!problem || !(dirty || firstSave) || !!adminNeed} data-save>{firstSave ? 'Create policy' : 'Save policy'}</button>{#if !readOnly}<RoleNeed need={adminNeed} what="Save policy" />{/if}
      {#if !blockedSave && !conflict}<button type="button" class="btn" disabled={!dirty} onclick={reload}>Discard changes</button>{/if}
      {#if dirty}<span class="faint small">Unsaved changes</span>{/if}</div>
  </fieldset>
  {#if blockedSave}
    <div class="note warn">
      <div role="alert"><p>{blockedSave}</p><p>No policy changes were sent. Reloading replaces only the policy draft.</p></div>
      <button type="button" class="btn small" disabled={ui.busy || reloadingDraft} onclick={() => reload(true)}>Reload current policy</button>
    </div>
  {:else if conflict}{#key conflict}<EditConflict what="policy" save="Save policy" use="Reload current policy" rows={conflict} disabled={ui.busy || reloadingDraft} onuse={() => reload(true)} />{/key}
  {:else if embedded && saveError}<p class="note bad" role="alert">Policy save was not confirmed: {saveError}</p>
  {:else if embedded && saveNotice && !dirty}<p class="note ok" role="status">{saveNotice}</p>{/if}

  <div class="item-card" data-preview>
    <h3 class="eyebrow">Check a tool and resource</h3>
    <RulePicker project={scope} class="narrow" label="Tool name" bind:value={probe} mode="exact" quiet placeholder="read" />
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

<style>
  .policy-fields { min-width: 0; border: 0; padding: 0; margin: 0; }
  .rule-resource { grid-column: 1 / -1; min-width: 0; }
  .rule-resource .stack { margin-block-start: var(--s-2); }
</style>
