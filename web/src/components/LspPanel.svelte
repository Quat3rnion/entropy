<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  // Language servers on the controller host (GET /api/lsp, PUT /api/lsp/:language). The controller resolves each server on its own PATH and never
  // installs one: an install command is shown for the operator to run on the host. Languages come from the loaded list; the PUT path is the row's.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('PUT', '/lsp/language'));
  import {api, put, enc} from '../lib/api.js';
  import {redactText} from '../lib/format.js';
  import {lspRows, lspCounts, lspPayload, lspCommandProblem, LSP_STATES} from '../lib/settings.js';
  let data = $state(null), err = $state(''), drafts = $state({}), rowErr = $state({}), saved = $state({}), conflicts = $state({}), bases = $state({});
  let checking = $state(false);
  let copyResult = $state({});
  async function copyHint(row) {
    try {
      await navigator.clipboard.writeText(row.hint);
      copyResult[row.language] = 'Copied install hint.';
    } catch {
      copyResult[row.language] = 'Copy unavailable. Select the hint and copy it manually.';
    }
  }
  const rows = $derived(lspRows(data));
  const counts = $derived(lspCounts(rows));
  const missing = $derived(err && /\(404\)/.test(err));
  async function load() {
    checking = true; err = '';
    try { data = await api('/lsp', {cache: 'no-store'}); for (const r of lspRows(data)) { if ((drafts[r.language] ?? '') === (bases[r.language] ?? '')) drafts[r.language] = bases[r.language] = r.override; } }
    catch (e) { data = null; err = e.message; }
    finally { checking = false; }
  }
  onMount(load);
  async function save(r, change, msg) {
    if (checking || ui.busy || adminNeed) return;
    rowErr[r.language] = ''; saved[r.language] = '';
    const ok = await submit(async () => {
      // The save sends the command and the switch. The one that does not change here comes from the stored row.
      const id = r.language, typed = 'command' in change, form = {...change}, original = typed ? {command: bases[id] ?? ''} : {enabled: r.enabled};
      let row, x;
      try {
        const done = await saveOver({what: 'language server', form, original, write: () => put(`/lsp/${enc(id)}`, lspPayload(row, change)), read: async () => {
          row = lspRows(await api('/lsp', {cache: 'no-store'})).find(s => s.language === id);
          return row ? {form: typed ? {command: row.override} : {enabled: row.enabled}} : null;
        }});
        x = done.result ?? {command: row.override};
      } catch (e) {
        if (e.newer && typed) { bases[id] = row.override; conflicts[id] = conflictRows(e.newer.changes, {command: 'Command'}); }
        throw e;
      }
      if (typed) { drafts[id] = bases[id] = x.command ?? ''; conflicts[id] = null; }
      await load(); return x;
    }, msg, r.language);
    if (ok) saved[r.language] = msg; else rowErr[r.language] = ui.failure;
  }
  const toggle = r => save(r, {enabled: !r.enabled}, `${r.language}: ${r.enabled ? 'disabled' : 'enabled'}.`);
  const saveCommand = r => { const c = String(drafts[r.language] ?? '').trim(); return save(r, {command: c}, c ? `${r.language}: the controller now uses ${c}.` : `${r.language}: override cleared; the default ${r.command} is used.`); };
  const changed = r => String(drafts[r.language] ?? '').trim() !== (bases[r.language] ?? r.override);
  function useNewer(r) { const id = r.language; if (allowDiscard({label: `command for ${id}`, dirty: () => changed(r), discard: () => {}})) { drafts[id] = bases[id]; conflicts[id] = null; } }
  onMount(() => registerDraft({scope: 'view', label: 'language server commands', dirty: () => rows.some(changed), discard: () => { for (const r of rows) { drafts[r.language] = bases[r.language] = r.override; conflicts[r.language] = null; } }}));
</script>

<div class="stack" data-lsp>
  <p class="hint">Agents get real diagnostics from these servers.<InfoNote topic="language servers" data-lsp-what><b>What this enables.</b> When an agent's <code>diagnostics</code> tool is given a file path, the controller asks the language server for that file and returns its real diagnostics, with an honest status (ok, or pending when the server has not answered yet). A server that is not installed only means LSP diagnostics are unavailable for that language. For Rust, the whole-workspace <code>cargo check</code> still runs when no path is given.</InfoNote></p>

  <section class="panel" aria-labelledby="lsp-h">
    <header><h2 id="lsp-h">Language servers {#if data}<span class="count" data-lsp-count>{rows.length}</span>{/if}</h2>
      <span class="cluster"><button class="btn small" disabled={checking || ui.busy} onclick={load}>Check installed servers</button><RoleNeed need={adminNeed} what="the language server switches" /></span></header>
    <div class="body">
      <p class="hint" data-lsp-host>The controller account checks its own PATH or the command path you set. It does not install or start servers.</p>
      <p class="hint xs" role="status" data-lsp-summary>{#if checking}Checking installed servers…{:else if data}Check complete: {counts.installed} installed, {counts.missing} unavailable, {counts.disabled} disabled.{/if}</p>
      {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-lsp-error>{missing ? 'This controller has no language server endpoint (HTTP 404). ' : 'The language servers could not be read. '}{err}</p>
      {:else if data && !rows.length}<div class="empty left" data-lsp-empty><h3>No language servers are configured for this controller</h3><p>The controller returned no languages to check. Verify that your controller version supports language servers, then select Check installed servers.</p></div>
      {:else if data}
        <div class="table-wrap free">
          <table class="data lsp-table">
            <thead><tr><th>Language</th><th>Server</th><th>State</th><th>Details</th><th><span class="sr">Actions</span></th></tr></thead>
            <tbody>
              {#each rows as r (r.language)}
                {@const st = LSP_STATES[r.state]}{@const problem = lspCommandProblem(drafts[r.language])}
                {@const inaccessible = r.state === 'missing' && (r.lookupIssue === 'permission_denied' || r.lookupIssue === 'not_executable')}
                <tr data-lsp-row={r.language} data-state={r.state}>
                  <th scope="row" data-label="Language"><b>{r.language}</b></th>
                  <td data-label="Server" class="wrap"><code class="wrap-any" data-lsp-command>{r.override || r.command}</code>{#if r.override}<span class="cell-sub">override; default {r.command}</span>{/if}</td>
                  <td data-label="State"><span class="badge" data-tone={inaccessible ? 'warn' : st.tone} data-lsp-state><span class="shape" aria-hidden="true"></span>{inaccessible ? 'Not accessible' : st.label}</span></td>
                  <td data-label="Details" class="wrap lsp-detail">
                    {#if r.state === 'installed'}<span class="cell-sub">Resolved to</span><code class="wrap-any" data-lsp-path>{r.path}</code>
                    {:else if inaccessible}<span class="cell-sub">{r.lookupIssue === 'permission_denied' ? 'Permission denied during lookup. Check that the controller account can access the command and its parent directories.' : 'The command is not executable. Check its path and execute permissions on the controller host.'}</span>
                    {:else if r.state === 'missing'}<span class="cell-sub">Command not found or not accessible to the controller account.</span>{#if r.hint}{@const hint = redactText(r.hint)}<span class="cell-sub">Install hint for the controller host:</span><code class="wrap-any lsp-install" data-lsp-hint>{hint}</code>
                      {#if hint === r.hint}<button class="btn small" aria-label="Copy {r.language} install hint" onclick={() => copyHint(r)}>Copy hint</button>{/if}
                      <span class="cell-sub" role="status">{copyResult[r.language] ?? ''}</span>{/if}
                    {:else}<span class="cell-sub" data-lsp-disabled-note>Turned off here: agents get no LSP diagnostics for {r.language}.</span>{/if}
                    {#if r.prerequisite}{#if r.state === 'installed'}<p class="hint xs prereq" data-lsp-prereq>Also needs {r.prerequisite}.</p>{:else}<p class="note warn slim" role="note" data-lsp-prereq><b>Needs</b> {r.prerequisite}.</p>{/if}{/if}
                  </td>
                  <td data-label="Actions" class="wrap">
                    <div class="lsp-acts">
                      <button class="btn small" class:primary={!r.enabled} disabled={checking || ui.busy || !!adminNeed} onclick={() => toggle(r)} aria-pressed={r.enabled} aria-label="{r.enabled ? 'Disable' : 'Enable'} the {r.language} language server" data-lsp-toggle>{r.enabled ? 'Disable' : 'Enable'}</button>
                      <form class="lsp-cmd" aria-label="Command for {r.language}" onsubmit={e => { e.preventDefault(); if (!problem && changed(r)) saveCommand(r); }}>
                        <label class="field"><span class="sr">Command for {r.language}</span><input bind:value={drafts[r.language]} placeholder={r.command} autocomplete="off" spellcheck="false" data-lsp-input></label>
                        <button class="btn small" disabled={checking || ui.busy || !!adminNeed || !!problem || !changed(r)} data-lsp-save>{String(drafts[r.language] ?? '').trim() || !r.override ? 'Save' : 'Clear'}</button>
                      </form>
                    </div>
                    {#if problem}<p class="hint xs bad-t" data-problem>{problem}</p>{/if}
                    {#if conflicts[r.language]}{#key conflicts[r.language]}<div class="newer"><EditConflict what="language server" save="Save" rows={conflicts[r.language]} disabled={ui.busy} onuse={() => useNewer(r)} /></div>{/key}{/if}
                    {#if rowErr[r.language]}<p class="note bad" role="alert" data-lsp-row-error>{rowErr[r.language]}</p>{:else if saved[r.language]}<p class="faint xs" role="status" data-lsp-saved>{saved[r.language]}</p>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        <p class="hint xs"><InfoNote topic="the command field">The command field overrides the default server for one language: a program name looked up on the host's PATH, or an absolute path. Empty it and save to go back to the default. The language list is fixed by the controller.</InfoNote></p>
      {/if}
    </div>
  </section>
</div>

<style>
  .newer { margin-top: var(--s-2); }
  .prereq { margin: var(--s-1) 0 0; }
</style>
