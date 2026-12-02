<script>
  // One tool call (M7.28), the same row in the chat stream, recorded chat sessions, card run transcripts and the Sessions view. Collapsed it is a
  // one-line summary built from the arguments; expanded it shows the output formatted for its tool. The exact arguments and output appear only
  // after the operator presses Raw. All text is agent or tool output: it is shown as text, with secrets masked.
  import {toolSummary, summaryText, toolStatus, STATUS_LABEL, STATUS_TONE, formatOutput, argsDiff, argsContent, collapse, rawOf, rawCopyText} from '../lib/toolfmt.js';
  import {redactText, shortId} from '../lib/format.js';
  // M7.32: generated images and screenshots show as images (ChatImage: skeleton, unavailable state, lightbox).
  import ChatImage from './ChatImage.svelte';
  import {toolImage, IMAGE_TOOLS} from '../lib/images.js';
  // M770: managed_shell output ends with a terminal footer; it shows as chips on the collapsed line and leaves the output body. Raw keeps it.
  import {splitShellFooter, footerChips} from '../lib/workstations.js';
  /** call: {name, args, output, truncated?, legacy?, raw?}; phase: pending | done | error | stopped | no_result (stream), or empty for recorded rows. */
  let {call, phase = '', cardTitle = undefined, truncLimit = ''} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  const LIMIT = 20;
  let raw = $state(false), all = $state({}), copyState = $state(''), prevErr = $state(false);
  const name = $derived(call?.name ?? '');
  const status = $derived(toolStatus(phase || 'done', call?.output));
  const sum = $derived(toolSummary(name, call?.args, {cardTitle}));
  const label = $derived(`${call?.legacy ? 'Tool call (name not recorded)' : `Tool ${name || 'call'}`}, ${STATUS_LABEL[status]}: ${summaryText(sum)}`);
  const shellFoot = $derived(name === 'managed_shell' && status !== 'running' ? splitShellFooter(call?.output) : null);
  const chips = $derived(footerChips(shellFoot?.footer));
  const fullLabel = $derived(chips.length ? `${label}; ${chips.map(c => c.title).join(', ')}` : label);
  const view = $derived(formatOutput(name, call?.args, shellFoot?.footer ? shellFoot.body : call?.output, {status}));
  const change = $derived(argsDiff(name, call?.args));
  const content = $derived(argsContent(name, call?.args));
  const command = $derived(['managed_shell', 'shell', 'bash', 'tests', 'run_tests'].includes(name) && typeof call?.args?.command === 'string' ? call.args.command : '');
  const r = $derived(rawOf(call));
  const gen = $derived(IMAGE_TOOLS.includes(name) && status !== 'running' ? toolImage(name, call?.output, call?.args) : null);
  const R = s => redactText(s);
  const cut = (key, lines) => (all[key] ? {shown: lines, total: lines.length, cut: 0} : collapse(lines, LIMIT));
  async function copy() {
    try { await navigator.clipboard.writeText(R(rawCopyText(call))); copyState = 'Copied'; } catch { copyState = 'Copy failed'; }
    setTimeout(() => (copyState = ''), 1600);
  }
</script>

{#snippet more(key, c)}
  {#if c.cut}<button type="button" class="link xs tc-more" data-show-all={key} onclick={() => (all[key] = true)}>Show all {c.total} lines</button>{/if}
{/snippet}
{#snippet code(key, lines, lang, numbered = true, caption = '')}
  {@const c = cut(key, lines)}
  <figure class="tc-fig">
    {#if lang || caption}<figcaption class="tc-cap"><span class="truncate">{caption}</span>{#if lang}<span class="badge plain" data-lang>{lang}</span>{/if}</figcaption>{/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="tc-code" tabindex="0" aria-label="{caption || 'Output'}{lang ? `, ${lang}` : ''}">{#each c.shown as l, n (n)}{#if numbered}<span class="ln">{l.n}</span>{/if}{R(l.t)}
{/each}</pre>
  </figure>
  {@render more(key, c)}
{/snippet}
{#snippet diff(key, lines, caption)}
  {@const c = cut(key, lines)}
  <figure class="tc-fig">
    <figcaption class="tc-cap"><span class="truncate">{caption}</span><span class="badge plain">diff</span></figcaption>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="udiff tc-diff" tabindex="0" aria-label={caption}>{#each c.shown as l, n (n)}<span class="dl" data-k={l.k}>{R(l.t)}
</span>{/each}</pre>
  </figure>
  {@render more(key, c)}
{/snippet}
{#snippet text(key, s, extra = '')}
  {@const c = cut(key, String(s).split('\n'))}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <pre class="tc-text {extra}" tabindex="0" aria-label="Output of {name || 'the tool'}">{R(c.shown.join('\n'))}</pre>
  {@render more(key, c)}
{/snippet}

<details class="tcall" data-tool-call={name || 'unknown'} data-state={phase || status} data-status={status} data-legacy={call?.legacy ? 'true' : undefined}>
  <summary aria-label={fullLabel}>
    {#if status === 'running'}<span class="spin" aria-hidden="true"></span>{:else}<span class="badge" data-tone={STATUS_TONE[status]}><span class="shape" aria-hidden="true"></span>{STATUS_LABEL[status]}</span>{/if}
    <span class="tc-s" data-tool-summary><span class="tc-v">{sum.verb}</span>{#if sum.target}{' '}{#if sum.mono}<code class="tc-t">{sum.quote ? `'${R(sum.target)}'` : R(sum.target)}</code>{:else}<span class="tc-t">{sum.quote ? `'${R(sum.target)}'` : R(sum.target)}</span>{/if}{/if}{#if sum.extra}{' '}<span class="faint tc-x">{R(sum.extra)}</span>{/if}</span>
    {#if chips.length}<span class="tc-foot" data-shell-footer>{#each chips as c (c.key)}<span class="badge {c.tone ? '' : 'plain'}" data-tone={c.tone} data-foot={c.key} title={c.title}>{#if c.tone}<span class="shape" aria-hidden="true"></span>{/if}{#if c.key === 'cwd' || c.key === 'venv'}<code>{R(c.text)}</code>{:else}{R(c.text)}{/if}</span>{/each}</span>{/if}
    {#if gen && !prevErr}<img class="tc-prev" src={gen.src} alt="" aria-hidden="true" loading="lazy" decoding="async" data-tool-preview onerror={() => (prevErr = true)}>{/if}
    {#if call?.legacy}<span class="badge plain xs" title="An older controller stored only the output of this call, without the tool name or arguments">older entry</span>{/if}
  </summary>
  <div class="tc-b" id="tc-{uid}">
    {#if command}<p class="eyebrow">Command</p><pre class="tc-cmd" aria-label="Command">{R(command)}</pre>{/if}
    {#if change?.length}{@render diff('change', change, `Change to ${call.args.path ?? call.args.file_path ?? 'the file'}${call.args.replace_all ? ', every occurrence' : ''}`)}{/if}
    {#if content}{@render code('content', content.lines, content.lang, true, `Content sent to ${call.args.path ?? call.args.file_path ?? 'the file'}`)}{/if}
    {#if status === 'stopped'}<p class="hint xs">Stopped before the result arrived.</p>
    {:else if status === 'no_result'}<p class="hint xs">The stream ended without a result for this call.</p>
    {:else}
      {#if gen}<figure class="tc-shot" data-img-group data-generated-image={gen.id}><ChatImage src={gen.src} alt={gen.alt} id={gen.id} kind="generated" lookup />
        <figcaption class="hint xs">Generated image; press it to see it full size.</figcaption></figure>{/if}
      <div class="tc-out" data-tool-result data-kind={view.kind}>
        {#if view.kind === 'empty'}<p class="hint xs" role={status === 'running' ? 'status' : undefined}>{view.text}</p>
        {:else if view.kind === 'code'}{@render code('out', view.lines, view.lang, view.numbered !== false, view.path || (view.lang === 'json' ? 'JSON output' : 'Output'))}
        {:else if view.kind === 'diff'}{#if !(change?.length && name !== 'git_diff') && view.lines.length}{@render diff('out', view.lines, name === 'git_diff' ? 'Working tree changes' : 'Recorded change')}{:else if !view.lines.length}<p class="hint xs">{view.empty}</p>{/if}
        {:else if view.kind === 'terminal'}
          <div class="tc-term-head"><span class="eyebrow">Output</span>{#if view.exit !== null}<span class="badge" data-tone={view.exit === 0 ? 'ok' : 'bad'} data-exit={view.exit}><span class="shape" aria-hidden="true"></span>exit {view.exit}</span>{:else}<span class="faint xs">exit status not reported</span>{/if}</div>
          {#if view.stdout}{@render text('stdout', view.stdout, 'tc-term')}{:else}<p class="hint xs">No standard output.</p>{/if}
          {#if view.stderr}<p class="eyebrow">Standard error</p>{@render text('stderr', view.stderr, 'tc-term tc-err')}{/if}
        {:else if view.kind === 'table'}
          <div class="table-wrap"><table class="data tc-table"><thead><tr><th>Card</th><th>Status</th><th class="num">Priority</th></tr></thead>
            <tbody>{#each cut('table', view.rows).shown as row, ri (ri)}<tr><td data-label="Card" class="wrap"><span class="block">{R(row.title || '(no title)')}</span><code class="cell-sub" title={row.id}>{shortId(row.id)}</code></td><td data-label="Status"><span class="badge" data-status={row.status}><span class="shape" aria-hidden="true"></span>{row.status}</span></td><td data-label="Priority" class="num">{row.priority}</td></tr>{/each}</tbody></table></div>
          {@render more('table', cut('table', view.rows))}
        {:else if view.kind === 'browser'}
          {#if view.title}<p class="tc-page" data-browser-title><span class="eyebrow">Page</span> <span class="wrap-any">{R(view.title)}</span></p>{/if}
          {#if view.shot}
            <figure class="tc-shot" data-img-group><ChatImage src={view.shot.src} alt={view.title || 'Screenshot of the page'} id={view.shot.att} kind="screenshot" shot={view.shot.id || undefined} />
              <figcaption class="hint xs">Screenshot{#if view.shot.id} <code>{view.shot.id.slice(5, 13)}</code>{/if}; press it to see it full size.</figcaption></figure>
          {/if}
          {#if view.text !== null}{#if view.text}{@render text('out', view.text)}{:else}<p class="hint xs">The page has no visible text.</p>{/if}
            {#if view.next !== null}<p class="hint xs" data-browser-more>More text follows; the next read starts at character {view.next}.</p>{/if}{/if}
          {#if !view.title && !view.shot && view.text === null}<p class="hint xs">Done. The browser returned no page details.</p>{/if}
        {:else if view.kind === 'kv'}
          <dl class="kv small-kv">{#each view.pairs as [k, v] (k)}<dt>{k}</dt><dd>{#if k === 'Card'}<code title={v}>{cardTitle?.(v) || shortId(v)}</code>{:else}{v}{/if}</dd>{/each}</dl>
        {:else}{@render text('out', view.lines.join('\n'), view.tone === 'bad' ? 'tc-err' : view.tone === 'warn' ? 'tc-warn' : '')}{/if}
        {#each view.notes ?? [] as n (n)}<p class="hint xs" data-tool-note>{R(n)}</p>{/each}
      </div>
      {#if call?.truncated}<p class="hint xs" data-truncated>Truncated by the controller{truncLimit ? ` at ${truncLimit} characters` : ''}: this is not the whole output.</p>{/if}
    {/if}
    <div class="tc-raw-bar">
      <button type="button" class="btn small ghost" aria-pressed={raw} aria-controls="tc-raw-{uid}" data-raw-toggle onclick={() => (raw = !raw)}>Raw</button>
      {#if raw}<button type="button" class="btn small ghost" data-raw-copy onclick={copy}>{copyState || 'Copy'}</button><span class="sr" role="status">{copyState}</span>{/if}
    </div>
    <div id="tc-raw-{uid}" class="tc-raw" hidden={!raw} data-raw>
      {#if raw}
        <p class="hint xs">The exact data, as recorded. Secrets are masked.</p>
        {#if r.entry && call?.legacy}<p class="eyebrow">Stored text</p><pre aria-label="Stored text" data-raw-entry>{R(r.entry)}</pre>
        {:else}
          <p class="eyebrow">Arguments</p><pre aria-label="Arguments of {name || 'the tool'}" data-raw-args>{r.args ? R(r.args) : '(not recorded)'}</pre>
          <p class="eyebrow">Output</p><pre aria-label="Output of {name || 'the tool'}, exact" data-raw-output>{r.output ? R(r.output) : '(no output)'}</pre>
        {/if}
      {/if}
    </div>
  </div>
</details>
