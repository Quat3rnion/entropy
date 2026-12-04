<script>
  // Language servers on the controller host (GET /api/lsp, PUT /api/lsp/:language). The controller resolves each server on its own PATH and never
  // installs one: an install command is shown for the operator to run on the host. Languages come from the loaded list; the PUT path is the row's.
  import InfoNote from './InfoNote.svelte';
  import {onMount} from 'svelte';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import RoleNeed from './RoleNeed.svelte';
  const adminNeed = $derived(need('PUT', '/lsp/language'));
  import {api, put, enc} from '../lib/api.js';
  import {lspRows, lspCounts, lspPayload, lspCommandProblem, LSP_STATES} from '../lib/settings.js';
  let data = $state(null), err = $state(''), drafts = $state({}), rowErr = $state({}), saved = $state({});
  const rows = $derived(lspRows(data));
  const counts = $derived(lspCounts(rows));
  const missing = $derived(err && /\(404\)/.test(err));
  async function load() {
    try { data = await api('/lsp'); err = ''; for (const r of lspRows(data)) drafts[r.language] ??= r.override; } catch (e) { err = e.message; }
  }
  onMount(load);
  async function save(r, change, msg) {
    rowErr[r.language] = ''; saved[r.language] = '';
    const ok = await submit(async () => { const x = await put(`/lsp/${enc(r.language)}`, lspPayload(r, change)); await load(); drafts[r.language] = x.command ?? ''; return x; }, msg, r.language);
    if (ok) saved[r.language] = msg; else rowErr[r.language] = ui.failure;
  }
  const toggle = r => save(r, {enabled: !r.enabled}, `${r.language}: ${r.enabled ? 'disabled' : 'enabled'}.`);
  const saveCommand = r => { const c = String(drafts[r.language] ?? '').trim(); return save(r, {command: c}, c ? `${r.language}: the controller now uses ${c}.` : `${r.language}: override cleared; the default ${r.command} is used.`); };
  const changed = r => String(drafts[r.language] ?? '').trim() !== r.override;
</script>

<div class="stack" data-lsp>
  <p class="hint">Agents get real diagnostics from these servers.<InfoNote topic="language servers" data-lsp-what><b>What this enables.</b> When an agent's <code>diagnostics</code> tool is given a file path, the controller asks the language server for that file and returns its real diagnostics, with an honest status (ok, or pending when the server has not answered yet). A server that is not installed only means LSP diagnostics are unavailable for that language. For Rust, the whole-workspace <code>cargo check</code> still runs when no path is given.</InfoNote></p>

  <section class="panel" aria-labelledby="lsp-h">
    <header><h2 id="lsp-h">Language servers {#if data}<span class="count" data-lsp-count>{rows.length}</span>{/if}</h2>
      <span class="cluster">{#if data}<span class="faint xs" data-lsp-summary>{counts.installed} installed, {counts.missing} not installed, {counts.disabled} disabled</span>{/if}<button class="btn small" onclick={load}>Refresh</button><RoleNeed need={adminNeed} what="the language server switches" /></span></header>
    <div class="body">
      <p class="hint xs">Install servers on the controller host yourself.<InfoNote topic="server lookup" data-lsp-host>The controller looks each server up on its own host (its PATH, or the path you set). It never runs an install command: install a server on the controller host yourself, then press Refresh.</InfoNote></p>
      {#if err}<p class="note {missing ? 'warn' : 'bad'}" role={missing ? 'status' : 'alert'} data-lsp-error>{missing ? 'This controller has no language server endpoint (HTTP 404). ' : 'The language servers could not be read. '}{err}</p>
      {:else if !data}<p class="hint">Reading language servers...</p>
      {:else if !rows.length}<div class="empty left" data-lsp-empty><h3>No language servers are configured for this controller</h3><p>The controller declares no language. Install a server on the controller host, for example <code>rustup component add rust-analyzer</code>, update the controller if it is older than language server support, then press Refresh.</p></div>
      {:else}
        <div class="table-wrap free">
          <table class="data lsp-table">
            <thead><tr><th>Language</th><th>Server</th><th>State</th><th>Details</th><th><span class="sr">Actions</span></th></tr></thead>
            <tbody>
              {#each rows as r (r.language)}
                {@const st = LSP_STATES[r.state]}{@const problem = lspCommandProblem(drafts[r.language])}
                <tr data-lsp-row={r.language} data-state={r.state}>
                  <th scope="row" data-label="Language"><b>{r.language}</b></th>
                  <td data-label="Server" class="wrap"><code class="wrap-any" data-lsp-command>{r.override || r.command}</code>{#if r.override}<span class="cell-sub">override; default {r.command}</span>{/if}</td>
                  <td data-label="State"><span class="badge" data-tone={st.tone} data-lsp-state><span class="shape" aria-hidden="true"></span>{st.label}</span></td>
                  <td data-label="Details" class="wrap lsp-detail">
                    {#if r.state === 'installed'}<span class="cell-sub">Resolved to</span><code class="wrap-any" data-lsp-path>{r.path}</code>
                    {:else if r.state === 'missing'}<span class="cell-sub">Install on the controller host:</span><code class="wrap-any lsp-install" data-lsp-hint tabindex="0" title="Select to copy; run it on the controller host">{r.hint || 'no install command is known'}</code>
                    {:else}<span class="cell-sub" data-lsp-disabled-note>Turned off here: agents get no LSP diagnostics for {r.language}.</span>{/if}
                    {#if r.prerequisite}<p class="note warn slim" role="note" data-lsp-prereq><b>Needs</b> {r.prerequisite}.</p>{/if}
                  </td>
                  <td data-label="Actions" class="wrap">
                    <div class="lsp-acts">
                      <button class="btn small" class:primary={!r.enabled} disabled={ui.busy || !!adminNeed} onclick={() => toggle(r)} aria-pressed={r.enabled} aria-label="{r.enabled ? 'Disable' : 'Enable'} the {r.language} language server" data-lsp-toggle>{r.enabled ? 'Disable' : 'Enable'}</button>
                      <form class="lsp-cmd" aria-label="Command for {r.language}" onsubmit={e => { e.preventDefault(); if (!problem && changed(r)) saveCommand(r); }}>
                        <label class="field"><span class="sr">Command for {r.language}</span><input bind:value={drafts[r.language]} placeholder={r.command} autocomplete="off" spellcheck="false" data-lsp-input></label>
                        <button class="btn small" disabled={ui.busy || !!problem || !changed(r)} data-lsp-save>{String(drafts[r.language] ?? '').trim() || !r.override ? 'Save' : 'Clear'}</button>
                      </form>
                    </div>
                    {#if problem}<p class="hint xs bad-t" data-problem>{problem}</p>{/if}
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
