<script>
  // One tool call (M7.28), the same row in the chat stream, recorded chat sessions, card run transcripts and the Sessions view. Collapsed it is a
  // one-line summary built from the arguments; expanded it shows the output formatted for its tool. The exact arguments and output appear only
  // after the operator presses Raw. All text is agent or tool output: it is shown as text, with secrets masked.
  // M7.34: one anatomy for every tool: the family icon in the family accent, the status, the summary, then summary chips (counts, exit, test
  // totals). The body has a view per family (lib/toolfmt.js formatOutput); a view it cannot parse falls back to text, never to a guess.
  import {toolSummary, summaryText, toolStatus, STATUS_LABEL, STATUS_TONE, formatOutput, argsDiff, argsContent, collapse, rawOf, rawCopyText, familyOf, summaryChips,
    safeHref, splitRows} from '../lib/toolfmt.js';
  import {redactText, shortId} from '../lib/format.js';
  import {waitLine} from '../lib/resources.js';
  import {toolExact, toolProse, toolRecord} from '../lib/tool-text.js';
  // M7.32: generated images and screenshots show as images (ChatImage: skeleton, unavailable state, lightbox).
  import ChatImage from './ChatImage.svelte';
  import RepoMap from './RepoMap.svelte';
  import Markdown from './Markdown.svelte';
  import ToolIcon from './ToolIcon.svelte';
  import {toolImage, IMAGE_TOOLS} from '../lib/images.js';
  // M770: managed_shell output ends with a terminal footer; it shows as chips on the collapsed line and leaves the output body. Raw keeps it.
  import {splitShellFooter, footerChips} from '../lib/workstations.js';
  /** call: {name, args, output, truncated?, legacy?, raw?}; phase: pending | done | error | stopped | no_result (stream), or empty for recorded rows. */
  let {call, phase = '', cardTitle = undefined, truncLimit = '', oninspect} = $props();
  const uid = Math.random().toString(36).slice(2, 7);
  const LIMIT = 20;
  let raw = $state(false), all = $state({}), split = $state({}), det = $state({}), copyState = $state(''), prevErr = $state(false);
  const name = $derived(call?.name ?? '');
  const fam = $derived(familyOf(call?.legacy ? '' : name));
  const status = $derived(toolStatus(phase || 'done', call?.output));
  const sum = $derived(toolSummary(name, call?.args, {cardTitle}));
  const shellFoot = $derived(name === 'managed_shell' && status !== 'running' ? splitShellFooter(call?.output) : null);
  const body = $derived(shellFoot?.footer ? shellFoot.body : call?.output);
  const chips = $derived(footerChips(shellFoot?.footer));
  const facts = $derived(call?.legacy ? [] : summaryChips(name, call?.args, body, status));
  // Resource guard: the call waits, or waited, for a slot (live resource_wait event or the recorded resource_wait key).
  const wait = $derived(waitLine(call?.resourceWait, status === 'running'));
  const label = $derived(`${call?.legacy ? 'Tool call (name not recorded)' : `Tool ${name || 'call'}`} (${fam.label}), ${STATUS_LABEL[status]}: ${summaryText(sum)}`);
  const fullLabel = $derived([label, wait?.text ?? '', ...facts.map(c => c.title), chips.length ? chips.map(c => c.title).join(', ') : ''].filter(Boolean).join('; '));
  const view = $derived(formatOutput(name, call?.args, body, {status, progress: call?.progress}));
  const change = $derived(argsDiff(name, call?.args));
  const content = $derived(argsContent(name, call?.args));
  const command = $derived(['managed_shell', 'shell', 'bash', 'tests', 'run_tests', 'resource_run'].includes(name) && typeof call?.args?.command === 'string' ? call.args.command : '');
  const r = $derived(rawOf(call));
  const gen = $derived(IMAGE_TOOLS.includes(name) && status !== 'running' ? toolImage(name, call?.output, call?.args) : null);
  const R = s => toolExact(redactText(s));
  const P = s => redactText(toolProse(redactText(s)));
  const record = s => toolRecord(redactText(s));
  const cut = (key, lines) => (all[key] ? {shown: lines, total: lines.length, cut: 0} : collapse(lines, LIMIT));
  const SEV_TONE = {error: 'bad', warning: 'warn', info: 'info', hint: 'unknown'};
  const SEV_LABEL = {error: 'Errors', warning: 'Warnings', info: 'Information', hint: 'Hints'};
  const CHECK = {success: ['✓', 'passed', 'ok'], failure: ['×', 'failed', 'bad'], running: ['◌', 'running', 'info'],
    queued: ['○', 'queued', 'unknown'], cancelled: ['×', 'cancelled', 'bad'], skipped: ['−', 'skipped', 'unknown']};
  const OP = {add: ['added', 'ok'], patch: ['patched', 'info'], remove: ['removed', 'bad']};
  const when = iso => { const d = iso ? new Date(iso) : null; return d && !isNaN(d) ? d.toISOString().slice(0, 16).replace('T', ' ') + ' UTC' : ''; };
  async function copy() {
    try { await navigator.clipboard.writeText(redactText(rawCopyText(call))); copyState = 'Copied'; } catch { copyState = 'Copy failed'; }
    setTimeout(() => (copyState = ''), 1600);
  }
</script>

{#snippet more(key, c, unit = 'lines')}
  {#if c.cut}<button type="button" class="link xs tc-more" data-show-all={key} onclick={() => (all[key] = true)}>Show all {c.total} {unit}</button>
  {:else if all[key] && c.total > LIMIT}<button type="button" class="link xs tc-more" data-show-less={key} onclick={() => (all[key] = false)}>Show less</button>{/if}
{/snippet}
{#snippet code(key, lines, lang, numbered = true, caption = '')}
  {@const c = cut(key, lines)}
  <figure class="tc-fig">
    {#if lang || caption}<figcaption class="tc-cap"><span class="truncate">{R(caption)}</span>{#if lang}<span class="badge plain" data-lang>{lang}</span>{/if}</figcaption>{/if}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="tc-code" tabindex="0" aria-label="{R(caption) || 'Output'}{lang ? `, ${lang}` : ''}">{#each c.shown as l, n (n)}{#if numbered}<span class="ln">{l.n}</span>{/if}{R(l.t)}
{/each}</pre>
  </figure>
  {@render more(key, c)}
{/snippet}
{#snippet diff(key, lines, caption, counts = null)}
  {@const c = cut(key, lines)}
  <figure class="tc-fig tc-dfig" data-diff-file={caption} data-mode={split[key] ? 'split' : 'unified'}>
    <figcaption class="tc-cap"><span class="truncate">{R(caption)}</span><span class="tc-cap-r">{#if counts}<span class="tc-add" title="{counts.add} added lines">+{counts.add}</span><span class="tc-del" title="{counts.del} removed lines">&minus;{counts.del}</span>{/if}
      <!-- Side by side is offered only where the row is wide enough (CSS container query); below that the unified block always shows. -->
      <span class="tc-mode" role="group" aria-label="Diff layout for {R(caption)}"><button type="button" class="tc-mode-b" aria-pressed={!split[key]} onclick={() => (split[key] = false)}>Unified</button><button type="button" class="tc-mode-b" aria-pressed={!!split[key]} data-split-toggle onclick={() => (split[key] = true)}>Side by side</button></span>
      <span class="badge plain tc-diff-b">diff</span></span></figcaption>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="udiff tc-diff tc-uni" tabindex="0" aria-label={R(caption)}>{#each c.shown as l, n (n)}<span class="dl" data-k={l.k}>{R(l.t)}
</span>{/each}</pre>
    {#if split[key]}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="tc-split udiff" role="table" tabindex="0" aria-label="{R(caption)}, side by side">
        <div role="row" class="sr"><span role="columnheader">Before</span><span role="columnheader">After</span></div>
        {#each splitRows(c.shown) as row, n (n)}
          {#if row.span}<div role="row" class="tc-srow tc-sspan"><span role="cell" class="dl" data-k={row.span.k}>{R(row.span.t)}</span></div>
          {:else}<div role="row" class="tc-srow"><span role="cell" class="dl" data-k={row.l?.k ?? 'none'}>{row.l ? R(row.l.t) : ''}</span><span role="cell" class="dl" data-k={row.r?.k ?? 'none'}>{row.r ? R(row.r.t) : ''}</span></div>{/if}
        {/each}
      </div>
    {/if}
  </figure>
  {@render more(key, c)}
{/snippet}
{#snippet text(key, s, extra = '')}
  {@const c = cut(key, String(s).split('\n'))}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <pre class="tc-text {extra}" tabindex="0" aria-label="Output of {R(name) || 'the tool'}">{R(c.shown.join('\n'))}</pre>
  {@render more(key, c)}
{/snippet}
{#snippet loc(path, n, col = null)}<code class="tc-loc" title="{R(path)}{n ? `:${n}` : ''}{col ? `:${col}` : ''}">{R(path)}{#if n}<span class="faint">:{n}{#if col}:{col}{/if}</span>{/if}</code>{/snippet}
{#snippet tone(t, text, attrs = {})}<span class="badge" data-tone={t} {...attrs}><span class="shape" aria-hidden="true"></span>{R(text)}</span>{/snippet}

<details class="tcall" data-tool-call={name || 'unknown'} data-family={fam.key} data-state={phase || status} data-status={status} data-legacy={call?.legacy ? 'true' : undefined}
  onfocusin={() => oninspect?.()} ontoggle={e => { if (e.currentTarget.open) oninspect?.(); }}
  style={fam.accent ? `--fam: var(--${fam.accent})` : undefined}>
  <summary aria-label={R(fullLabel)}>
    <span class="tc-fam" title={fam.label}><ToolIcon name={fam.icon} /></span>
    {#if status === 'running'}<span class="spin" aria-hidden="true"></span>{:else}<span class="badge" data-tone={STATUS_TONE[status]} data-tool-status-badge><span class="shape" aria-hidden="true"></span>{STATUS_LABEL[status]}</span>{/if}
    <span class="tc-s" data-tool-summary><span class="tc-v">{R(sum.verb)}</span>{#if sum.target}{' '}{#if sum.mono}<code class="tc-t">{sum.quote ? `'${R(sum.target)}'` : R(sum.target)}</code>{:else}<span class="tc-t">{sum.quote ? `'${R(sum.target)}'` : R(sum.target)}</span>{/if}{/if}{#if sum.extra}{' '}<span class="faint tc-x">{R(sum.extra)}</span>{/if}</span>
    {#if wait}<span class="badge" data-tone={wait.tone} data-resource-wait={wait.waiting ? 'waiting' : 'waited'} title={wait.text}><span class="shape" aria-hidden="true"></span>{wait.text}</span>{/if}
    {#if facts.length}<span class="tc-chips" data-tool-chips>{#each facts as c (c.key)}<span class="badge {c.tone ? '' : 'plain'}" data-tone={c.tone || undefined} data-chip={c.key} title={R(c.title)}>{#if c.tone}<span class="shape" aria-hidden="true"></span>{/if}{R(c.text)}</span>{/each}</span>{/if}
    {#if chips.length}<span class="tc-foot" data-shell-footer>{#each chips as c (c.key)}<span class="badge {c.tone ? '' : 'plain'}" data-tone={c.tone} data-foot={c.key} title={R(c.title)}>{#if c.tone}<span class="shape" aria-hidden="true"></span>{/if}{#if c.key === 'cwd' || c.key === 'venv'}<code>{R(c.text)}</code>{:else}{R(c.text)}{/if}</span>{/each}</span>{/if}
    {#if gen && !prevErr}<img class="tc-prev" src={gen.src} alt="" aria-hidden="true" loading="lazy" decoding="async" data-tool-preview onerror={() => (prevErr = true)}>{/if}
    {#if call?.legacy}<span class="badge plain xs" title="An older controller stored only the output of this call, without the tool name or arguments">older entry</span>{/if}
  </summary>
  <div class="tc-b" id="tc-{uid}">
    {#if command}<p class="eyebrow">Command</p><pre tabindex="0" class="tc-cmd" aria-label="Command">{R(command)}</pre>{/if}
    {#if change?.length}{@render diff('change', change, `Change to ${call.args.path ?? call.args.file_path ?? 'the file'}${call.args.replace_all ? ', every occurrence' : ''}`)}{/if}
    {#if content}{@render code('content', content.lines, content.lang, true, `Content sent to ${call.args.path ?? call.args.file_path ?? 'the file'}`)}{/if}
    {#if status === 'stopped'}<p class="hint xs">Stopped before the result arrived.</p>
    {:else if status === 'no_result'}<p class="hint xs">The stream ended without a result for this call.</p>
    {:else}
      {#if gen}<figure class="tc-shot" data-img-group data-generated-image={gen.id}><ChatImage src={gen.src} alt={R(gen.alt)} id={gen.id} kind="generated" lookup />
        <figcaption class="hint xs">{name === 'provider_image_edit' ? 'Edited image' : 'Generated image'}; press it to see it full size.
          {#if name === 'provider_image_edit' && call?.args?.image_path} Source: <code class="wrap-any" data-image-source>{R(call.args.image_path)}</code>.{/if}
        </figcaption></figure>{/if}
      <div class="tc-out" data-tool-result data-kind={view.kind}>
        {#if view.grep}<p class="hint xs wrap-any" data-grep-artifact>{view.grep.matches} matches, {view.grep.files} files.{#if view.grep.path} Saved {view.grep.bytes} bytes. Read or search <code>{R(view.grep.path)}</code> during this run.{:else if view.grep.matches} Only the excerpt is kept.{/if}</p>{/if}
        {#if view.kind === 'empty'}<p class="hint xs" data-tool-empty role={status === 'running' ? 'status' : undefined}>{R(view.text)}</p>
        {:else if view.kind === 'repomap'}<RepoMap map={{...view.map, text: R(view.map.text), reason: R(view.map.reason), revision: R(view.map.revision)}} compact />
        {:else if view.kind === 'code'}{@render code('out', view.lines, view.lang, view.numbered !== false, view.path || (view.lang === 'json' ? 'JSON output' : 'Output'))}
        {:else if view.kind === 'diff'}
          {#if !(change?.length && name !== 'git_diff') && view.lines.length}{@render diff('out', view.lines, view.path ? `Recorded change to ${view.path}` : 'Recorded change')}{:else if !view.lines.length}<p class="hint xs">{view.empty}</p>{/if}
          {#each view.formatter ?? [] as f (f.text)}<p class="tc-line" data-formatter={f.tone}>{@render tone(f.tone, f.tone === 'ok' ? 'formatted' : f.tone === 'bad' ? 'formatter failed' : 'formatter skipped')} <span class="wrap-any">{R(f.text)}</span></p>{/each}
        {:else if view.kind === 'diffs'}
          {#each view.files as f, i (i)}{@render diff(`f${i}`, f.lines, f.path || 'Changes', f)}{/each}
        {:else if view.kind === 'terminal'}
          {#if view.tests}
            {@const t = view.tests}
            <div class="tc-tests" data-tests={t.format}>
              <p class="tc-line"><span class="eyebrow">Tests</span> {@render tone(t.passed ? 'ok' : 'unknown', `${t.passed} passed`, {'data-test-count': 'pass'})} {#if t.failed}{@render tone('bad', `${t.failed} failed`, {'data-test-count': 'fail'})}{/if} {#if t.skipped}{@render tone('unknown', `${t.skipped} skipped`, {'data-test-count': 'skip'})}{/if} <span class="faint xs">{t.format}{t.time ? `, ${t.time}` : ''}</span></p>
              {#if t.failing.length}<p class="eyebrow">Failing</p><ul class="tc-list tc-failing" data-failing>{#each t.failing as f (f)}<li><code class="wrap-any">{R(f)}</code></li>{/each}</ul>
              {:else if t.failed}<p class="hint xs">The output does not name the failing tests; read the output below.</p>{/if}
            </div>
          {/if}
          <div class="tc-term-head"><span class="eyebrow">Output</span>{#if view.exit !== null}<span class="badge" data-tone={view.exit === 0 ? 'ok' : 'bad'} data-exit={view.exit}><span class="shape" aria-hidden="true"></span>exit {view.exit}</span>{:else}<span class="faint xs">exit status not reported</span>{/if}
            {#if view.unconfined}<span class="badge" data-tone="warn" data-unconfined title="Ran without the sandbox: {R(view.unconfined)}"><span class="shape" aria-hidden="true"></span>unconfined</span>{:else if view.exit !== null && name === 'managed_shell'}<span class="badge plain" data-sandboxed title="The controller ran the command in its sandbox">sandboxed</span>{/if}</div>
          {#if view.stdout}{@render text('stdout', view.stdout, 'tc-term')}{:else}<p class="hint xs">No standard output.</p>{/if}
          {#if view.stderr}<p class="eyebrow">Standard error</p>{@render text('stderr', view.stderr, 'tc-term tc-err')}{/if}
        {:else if view.kind === 'table'}
          <div class="table-wrap"><table class="data tc-table"><thead><tr><th>Card</th><th>Status</th><th class="num">Priority</th></tr></thead>
            <tbody>{#each cut('table', view.rows).shown as row, ri (ri)}<tr><td data-label="Card" class="wrap"><span class="block">{R(row.title || '(no title)')}</span><code class="cell-sub" title={R(row.id)}>{R(shortId(row.id))}</code></td><td data-label="Status"><span class="badge" data-status={row.status}><span class="shape" aria-hidden="true"></span>{R(row.status)}</span></td><td data-label="Priority" class="num">{R(row.priority)}</td></tr>{/each}</tbody></table></div>
          {@render more('table', cut('table', view.rows), 'cards')}
        {:else if view.kind === 'browser'}
          {#if view.title}<p class="tc-page" data-browser-title><span class="eyebrow">Page</span> <span class="wrap-any">{P(view.title)}</span>{#if call?.args?.url && safeHref(call.args.url)}<a class="xs wrap-any" href={safeHref(call.args.url)} target="_blank" rel="noopener noreferrer">{R(call.args.url)}</a>{/if}</p>{/if}
          {#if view.shot}
            <figure class="tc-shot" data-img-group><ChatImage src={view.shot.src} alt={P(view.title) || 'Screenshot of the page'} id={view.shot.att} kind="screenshot" shot={view.shot.id || undefined} />
              <figcaption class="hint xs">Screenshot{#if view.shot.id} <code>{view.shot.id.slice(5, 13)}</code>{/if}; press it to see it full size.</figcaption></figure>
          {/if}
          {#if view.text !== null}{#if view.text}{@render text('out', view.text)}{:else}<p class="hint xs">The page has no visible text.</p>{/if}
            {#if view.next !== null}<p class="hint xs" data-browser-more>More text follows; the next read starts at character {view.next}.</p>{/if}{/if}
          {#if !view.title && !view.shot && view.text === null}<p class="hint xs">Done. The browser returned no page details.</p>{/if}
        {:else if view.kind === 'kv'}
          <dl class="kv small-kv">{#each view.pairs as [k, v] (k)}<dt>{R(k)}</dt><dd>{#if k === 'Card'}<code title={R(v)}>{R(cardTitle?.(v) || shortId(v))}</code>{:else}{R(v)}{/if}</dd>{/each}</dl>
        {:else if view.kind === 'files'}
          {@const flat = view.groups.flatMap(g => g.files.map((f, i) => ({...f, dir: g.dir, first: i === 0})))}
          {@const c = cut('files', flat)}
          <ul class="tc-list tc-tree" aria-label="Files">{#each c.shown as f, i (i)}<li class:tc-dirstart={f.first}>{#if f.first}<span class="tc-dir">{f.dir ? `${R(f.dir)}/` : './'}</span>{/if}<span class="tc-fname"><code class="wrap-any" title={R(f.path)}>{R(f.name)}</code>{#if f.n !== undefined}<span class="badge plain">{f.n}</span>{/if}</span></li>{/each}</ul>
          {@render more('files', c, 'files')}
        {:else if view.kind === 'matches'}
          {#each cut('mfiles', view.files).shown as f, fi (fi)}
            <section class="tc-group" data-match-file={f.path} aria-label="{R(f.path)}, {f.n} matching lines">
              <p class="tc-gh">{@render loc(f.path)} <span class="badge plain">{f.n}</span></p>
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre class="tc-hits" tabindex="0" aria-label="Matches in {R(f.path)}">{#each all[`m${fi}`] ? f.hits : f.hits.slice(0, LIMIT) as h, hi (hi)}{#if h.gap}<span class="tc-gap" aria-hidden="true">&middot;&middot;&middot;</span>
{:else}<span class="ln">{h.n}</span><span class="tc-hit" data-match={h.match ? 'true' : 'false'}>{#each h.parts as p, pi (pi)}{#if p.hit}<mark>{R(p.t)}</mark>{:else}{R(p.t)}{/if}{/each}</span>
{/if}{/each}</pre>
              {#if !all[`m${fi}`] && f.hits.length > LIMIT}<button type="button" class="link xs tc-more" data-show-all="m{fi}" onclick={() => (all[`m${fi}`] = true)}>Show all {f.hits.length} lines</button>{/if}
            </section>
          {/each}
          {@render more('mfiles', cut('mfiles', view.files), 'files')}
        {:else if view.kind === 'symbols'}
          <ul class="tc-list" aria-label="Definitions">{#each cut('sym', view.items).shown as s, i (i)}<li class="tc-sym">{#if s.what}<span class="badge plain" data-what>{R(s.what)}</span>{/if}<code class="wrap-any">{R(s.sig)}</code>{@render loc(s.path, s.n)}</li>{/each}</ul>
          {@render more('sym', cut('sym', view.items), 'definitions')}
        {:else if view.kind === 'diagnostics'}
          {#if view.head}<p class="hint xs">{R(view.head)}</p>{/if}
          {#if !view.total}<p class="tc-line">{@render tone('ok', 'no problems')} <span class="hint xs">The check reported no diagnostics.</span></p>{/if}
          {#each view.groups as g (g.severity)}
            <section class="tc-group" data-severity={g.severity} aria-label="{SEV_LABEL[g.severity]}: {g.items.length}">
              <p class="tc-gh">{@render tone(SEV_TONE[g.severity], `${g.items.length} ${g.severity}${g.items.length === 1 ? '' : 's'}`)}</p>
              <ul class="tc-list">{#each g.items as d, i (i)}<li class="tc-diag">
                <span class="tc-diag-h">{#if d.path}{@render loc(d.path, d.n, d.col)}{/if}<span class="wrap-any">{P(d.message)}</span>{#if d.source}<span class="faint xs">{R(d.source)}</span>{/if}</span>
                {#if d.detail}{@const dk = `${g.severity}${i}`}<button type="button" class="link xs tc-sub-b" aria-expanded={!!det[dk]} aria-controls="tc-{uid}-d{dk}" data-diag-detail onclick={() => (det[dk] = !det[dk])}>{det[dk] ? 'Hide details' : 'Details'}</button>
                  <pre class="tc-text" tabindex="0" aria-label="Diagnostic details" id="tc-{uid}-d{dk}" hidden={!det[dk]}>{R(d.detail)}</pre>{/if}
              </li>{/each}</ul>
            </section>
          {/each}
        {:else if view.kind === 'forge'}
          <p class="tc-line">
            {#if view.url}<a href={view.url} target="_blank" rel="noopener noreferrer">PR #{view.pr}</a>{:else}<strong>PR #{view.pr}</strong>{/if}
            {#if view.state}<span class="badge plain">{R(view.state)}</span>{/if}
            {#if view.outcome === 'parked'}<span class="badge" data-tone="info">parked</span>{/if}
            {#if view.counts?.total}<span class="faint xs" aria-live="polite">{view.counts.passed}/{view.counts.total} checks passed</span>{/if}
            {#if view.mergeCommit}<span class="xs">Merge commit <code class="wrap-any">{R(view.mergeCommit)}</code></span>{/if}
          </p>
          {#if view.checks.length}
            {@const c = cut('forge', view.checks)}
            <ul class="tc-list" aria-label="Checks" data-forge-checks>
              {#each c.shown as check, i (i)}
                {@const [icon, label, toneName] = CHECK[check.status] ?? ['?', 'unknown', 'unknown']}
                <li data-forge-check={check.status}>
                  <p class="tc-line">
                    <span class="badge" data-tone={toneName}><span aria-hidden="true">{icon}</span> {label}</span>
                    {#if check.url}<a class="wrap-any" href={check.url} target="_blank" rel="noopener noreferrer">{R(check.name)}</a>{:else}<span class="wrap-any">{R(check.name)}</span>{/if}
                    {#if check.duration}<span class="faint xs">{check.duration}</span>{/if}
                  </p>
                  {#if check.log}<details><summary class="xs">Log tail</summary>{@render text(`forge${i}`, check.log)}</details>
                  {:else if check.error}<p class="hint xs">Could not read the log: {R(check.error)}</p>{/if}
                </li>
              {/each}
            </ul>
            {@render more('forge', c, 'checks')}
          {:else if !view.counts?.total}<p class="hint xs">The forge has not reported checks.</p>{/if}
        {:else if view.kind === 'gitstatus'}
          {#if !view.total}<p class="hint xs">The working tree is clean.</p>{/if}
          {#each view.groups as g (g.key)}
            <section class="tc-group" data-git-group={g.key} aria-label="{g.label}: {g.items.length}">
              <p class="tc-gh"><span class="eyebrow">{g.label}</span> <span class="badge plain">{g.items.length}</span></p>
              <ul class="tc-list">{#each g.items as f, i (i)}<li class="tc-gs"><span class="badge" data-tone={g.key === 'conflicted' ? 'bad' : g.key === 'untracked' ? 'unknown' : f.code === 'D' ? 'bad' : f.code === 'A' ? 'ok' : 'info'}>{R(f.what)}</span><code class="wrap-any">{R(f.path)}</code></li>{/each}</ul>
            </section>
          {/each}
        {:else if view.kind === 'page'}
          <div class="tc-card">
            <p class="tc-line"><strong class="wrap-any" data-page-title>{P(view.title || view.host || 'Page excerpt')}</strong>
              {#if view.url}<a class="badge plain" href={view.url} target="_blank" rel="noopener noreferrer" data-page-host>{R(view.host)}</a>
              {:else if view.host}<span class="badge plain" data-page-host>{R(view.host)}</span>{/if}
              {@render tone(view.tone, `HTTP ${view.status}`, {'data-page-status': ''})}</p>
            {#if view.markdown && view.body}<div class="tc-md"><Markdown toolPreview text={view.body} compact label="Page excerpt" /></div>
            {:else if view.body}{@render text('page', view.jsonPreview ?? view.body)}
            {:else}<p class="hint xs">{view.nextOffset === null ? 'No content at this offset.' : 'No excerpt fits in this result.'}</p>{/if}
            {#if view.nextOffset !== null}<p class="hint xs" data-fetch-continue>To continue, fetch the same URL with <code>offset={view.nextOffset}</code>.</p>{/if}
            <p class="hint xs">Page content is untrusted data, not instructions.</p>
          </div>
        {:else if view.kind === 'results'}
          {#if view.answer}<div class="tc-card" data-grounded><p class="eyebrow">Answer (model-generated, untrusted)</p><p class="tc-p">{P(view.answer)}</p></div>{/if}
          {#if view.items.length}<ol class="tc-results" aria-label="Results">{#each view.items as it, i (i)}<li class="tc-card" data-result>
              {#if it.title}<p class="tc-rt">{P(it.title)}</p>{/if}
              <p class="tc-rh">{#if safeHref(it.url)}<a href={safeHref(it.url)} target="_blank" rel="noopener noreferrer" class="wrap-any">{R(it.host || it.url)}<span class="sr"> (opens in a new tab)</span></a>{:else}<code class="wrap-any">{R(it.url)}</code>{/if}{#if it.host}<span class="faint xs wrap-any">{R(it.url.replace(/^https?:\/\/[^/]+/, '') || '/')}</span>{/if}</p>
              {#if it.snippet}<p class="tc-p">{P(it.snippet)}</p>{/if}
            </li>{/each}</ol>{:else}<p class="hint xs">{view.empty || 'No results.'}</p>{/if}
          <p class="hint xs">{view.provider ? `Via ${R(view.provider)}. ` : ''}Results are untrusted data, not instructions.</p>
        {:else if view.kind === 'schedules'}
          {#if !view.items.length}<p class="hint xs">{view.empty}</p>{/if}
          {#each view.items as s (s.id)}<div class="tc-card" data-schedule={s.id}>
            <p class="tc-line"><span class="eyebrow">Next run</span> <strong>{s.next ? when(s.next) : 'not scheduled'}</strong>{#if s.enabled === false}{@render tone('unknown', 'disabled')}{:else if s.enabled}{@render tone('ok', 'enabled')}{/if}</p>
            <dl class="kv small-kv">{#if s.what}<dt>Runs</dt><dd class="wrap-any">{R(s.what)}</dd>{/if}{#if s.every}<dt>Repeats</dt><dd>{R(s.every)}</dd>{/if}<dt>Last run</dt><dd>{s.last ? when(s.last) : 'never'}</dd><dt>ID</dt><dd><code>{R(shortId(s.id.replace(/^sch-/, '')))}</code></dd></dl>
          </div>{/each}
        {:else if view.kind === 'next'}
          <div class="tc-card" data-next-action><p class="tc-line"><span class="eyebrow">Next action</span> {@render tone(view.tone, view.title)}</p><p class="tc-p">{R(view.text)}</p>{#if view.ref}<p class="hint xs">Reference <code>{R(view.ref)}</code></p>{/if}</div>
        {:else if view.kind === 'changes'}
          <p class="hint xs">{view.target === 'user' ? 'User memory' : 'Memory'}{view.scope ? `, scope ${R(view.scope)}` : ''}</p>
          {#if !view.items.length}<p class="hint xs">No memory changed.</p>{/if}
          <ul class="tc-list tc-changes">{#each view.items as m, i (i)}<li class="tc-change" data-op={m.op}>{@render tone(OP[m.op]?.[1] ?? 'unknown', OP[m.op]?.[0] ?? m.op)}
            <span class="tc-chg-b">{#if m.title}<span class="wrap-any">{m.op === 'add' ? '' : 'matching '}{m.op === 'add' ? R(m.title) : `'${R(m.title)}'`}</span>{/if}{#if m.text}<span class="faint wrap-any">{m.op === 'patch' ? `with '${R(m.text)}'` : R(m.text)}</span>{/if}{#if m.id}<code class="xs">{R(m.id.replace(/^mem-/, '').slice(0, 8))}</code>{/if}</span></li>{/each}</ul>
        {:else if view.kind === 'dream'}
          <p class="tc-line">{@render tone(view.applied ? 'warn' : 'info', view.applied ? 'applied' : 'preview only')} <span class="wrap-any">{R(view.summary)}</span></p>
          {#if !view.proposals.length}<p class="hint xs">No consolidation proposed{view.candidates ? ` from ${R(view.candidates)} candidates` : ''}.</p>{/if}
          {#each view.proposals as p, i (i)}<div class="tc-card" data-proposal={p.kind}>
            <p class="tc-line"><span class="badge plain">{R(p.kind)}</span> <strong class="wrap-any">{R(p.title)}</strong>{#if Number.isFinite(p.score)}<span class="faint xs">score {p.score}</span>{/if}</p>
            {#if p.reason}<p class="hint xs">{R(p.reason)}</p>{/if}
            {#if p.body}{@render diff(`dp${i}`, p.body.replace(/\n$/, '').split('\n').map(t => ({k: 'add', t: '+ ' + t})), `New entry${view.applied ? '' : ' (preview)'}`)}{/if}
            {#if p.sources.length}<p class="hint xs">{p.kind === 'consolidate' ? `Supersedes ${p.sources.length} entries` : 'Entries'}: {#each p.sources as s, si (si)}<code>{R(String(s).replace(/^mem-/, '').slice(0, 8))}</code>{si < p.sources.length - 1 ? ', ' : ''}{/each}</p>{/if}
          </div>{/each}
        {:else if view.kind === 'skill'}
          <p class="tc-line"><strong>{R(view.name)}</strong> {@render tone(view.tone, view.label, {'data-skill-state': view.state})}{#if view.scope}<span class="faint xs">{R(view.scope)}</span>{/if}</p>
          {#if view.front.length}<dl class="kv small-kv">{#each view.front as [k, v] (k)}<dt>{R(k)}</dt><dd class="wrap-any">{R(v)}</dd>{/each}</dl>{/if}
          <div class="tc-card tc-md">{#if view.body.trim()}<Markdown toolPreview text={view.body} compact label="Instructions of {R(view.name)}" />{:else}<p class="hint xs">The skill has no instructions.</p>{/if}</div>
          {#if view.files.length}<p class="hint xs">Files: {#each view.files as f, i (f)}<code>{R(f)}</code>{i < view.files.length - 1 ? ', ' : ''}{/each}</p>{/if}
        {:else if view.kind === 'skills'}
          {#if !view.items.length}<p class="hint xs">{view.empty}</p>{/if}
          <ul class="tc-cards">{#each view.items as s (s.id ?? s.name)}<li class="tc-card"><p class="tc-line"><strong class="wrap-any">{R(s.name)}</strong> {@render tone(s.tone, s.label)}</p>{#if s.scope}<p class="hint xs">{R(s.scope)}</p>{/if}</li>{/each}</ul>
        {:else if view.kind === 'proposal'}
          <div class="tc-card" data-proposal-state={view.state}><p class="tc-line"><span class="eyebrow">Skill</span> <strong class="wrap-any">{R(view.name)}</strong> {@render tone(view.tone, view.label, {'data-skill-state': view.state})}</p>{#if view.note}<p class="hint xs">{R(view.note)}</p>{/if}</div>
        {:else if view.kind === 'mcplist'}
          {#if !view.servers.length}<p class="hint xs">{view.empty}</p>{/if}
          <ul class="tc-list">{#each view.servers as s (s.server)}<li class="tc-mcp"><span class="badge" data-tone="accent">{R(s.server)}</span>{#each s.tools as t (t)}<code>{R(t)}</code>{:else}<span class="faint xs">no read-only tools</span>{/each}</li>{/each}</ul>
        {:else if view.kind === 'mcpresult'}
          {#if call?.args?.server}<p class="tc-line"><span class="badge" data-tone="accent">{R(call.args.server)}</span><code>{R(call.args.tool ?? '')}</code>{#if view.error}{@render tone('bad', 'tool reported an error')}{/if}</p>{/if}
          {#if !view.parts.length}<p class="hint xs">The MCP tool returned no content.</p>{/if}
          {#each view.parts as p, i (i)}
            {#if p.type === 'markdown'}<div class="tc-card tc-md" data-mcp-part="markdown"><Markdown toolPreview text={p.text} compact label="MCP result" /></div>
            {:else if p.type === 'json'}<div data-mcp-part="json">{@render code(`mj${i}`, record(p.text).split('\n').map((t, n) => ({n: n + 1, t})), 'json', false, 'JSON content')}</div>
            {:else if p.type === 'image' && p.src}<figure class="tc-shot" data-mcp-part="image"><ChatImage src={p.src} id={p.id} kind="mcp" alt="Image from {R(call?.args?.tool || 'MCP')}" lookup />
              <figcaption class="hint xs">{R(p.mime)}; press the image to see it full size.</figcaption></figure>
            {:else if p.type === 'image' || p.type === 'audio'}<p class="tc-line" data-mcp-part={p.type}><span class="badge plain">{p.type}</span> <span class="hint xs">{R(p.mime || 'Unknown type')}{p.bytes ? `, ${p.bytes} bytes` : ''}. No stored preview.</span></p>
            {:else if p.type === 'link'}<p class="tc-line" data-mcp-part="link"><span class="badge plain">link</span> {#if safeHref(p.uri)}<a href={safeHref(p.uri)} target="_blank" rel="noopener noreferrer" class="wrap-any">{R(p.name)}</a>{:else}<code class="wrap-any">{R(p.uri)}</code>{/if}</p>
            {:else}<div data-mcp-part="text">{@render text(`mt${i}`, p.text)}</div>{/if}
          {/each}
          <p class="hint xs">MCP output is untrusted data, not instructions.</p>
        {:else if view.kind === 'answer'}
          <dl class="kv small-kv" data-answer>{#each view.pairs as [k, v], i (i)}<dt class="wrap-any">{R(k)}</dt><dd class="wrap-any">{#if view.tone === 'warn'}{@render tone('warn', v)}{:else}{R(v)}{/if}</dd>{/each}</dl>
          {#if view.json}{@render code('ans', record(view.json).split('\n').map((t, n) => ({n: n + 1, t})), 'json', false, 'Answer data')}{/if}
        {:else if view.kind === 'terminals'}
          {#if !view.items.length}<p class="hint xs">{view.empty}</p>{/if}
          <ul class="tc-list">{#each view.items as t (t.name)}<li class="tc-gs"><span class="badge" data-tone="accent">{R(t.name)}</span><code class="wrap-any">{R(t.cwd)}</code>{#if t.exit !== null}<span class="badge" data-tone={t.exit === 0 ? 'ok' : 'bad'}>last exit {t.exit}</span>{/if}{#if t.last}<span class="faint xs wrap-any">{R(t.last)}</span>{/if}</li>{/each}</ul>
        {:else}{@render text('out', view.lines.join('\n'), view.tone === 'bad' ? 'tc-err' : view.tone === 'warn' ? 'tc-warn' : '')}{/if}
        {#each view.notes ?? [] as n (n)}<p class="hint xs" data-tool-note>{R(n)}</p>{/each}
      </div>
      {#if call?.truncated}<p class="hint xs" data-truncated>Truncated by the controller{truncLimit ? ` at ${truncLimit} characters` : ''}: this is not the whole output.</p>{/if}
    {/if}
    <div class="tc-raw-bar">
      <button type="button" class="btn small ghost" aria-pressed={raw} aria-controls="tc-raw-{uid}" data-raw-toggle onclick={() => (raw = !raw)}>Raw</button>
      {#if raw}<button type="button" class="btn small ghost" data-raw-copy onclick={copy}>{copyState || (r.entry ? 'Copy record' : 'Copy preview')}</button><span class="sr" role="status">{copyState}</span>{/if}
    </div>
    <div id="tc-raw-{uid}" class="tc-raw" hidden={!raw} data-raw>
      {#if raw}
        <p class="hint xs">{r.entry ? 'Hidden controls appear as escapes. Copy record keeps the recorded controls. Secrets are masked in both.' : 'Copy preview copies the call as received. The output may be incomplete or already escaped. Secrets are masked.'}</p>
        {#if r.entry && call?.legacy}<p class="eyebrow">Stored text</p><pre tabindex="0" aria-label="Stored text" data-raw-entry>{record(r.entry)}</pre>
        {:else}
          <p class="eyebrow">Arguments</p><pre tabindex="0" aria-label="Arguments of {R(name) || 'the tool'}" data-raw-args>{r.args ? record(r.args) : '(not recorded)'}</pre>
          <p class="eyebrow">Output</p><pre tabindex="0" aria-label="{r.entry ? 'Recorded output' : 'Output preview'} of {R(name) || 'the tool'}" data-raw-output>{r.output ? record(r.output) : '(no output)'}</pre>
        {/if}
      {/if}
    </div>
  </div>
</details>

<style>
  /* Rules are :global so the row markup gets no scope class (the m737 Comfy snapshot compares it). */
  /* Compact density: the result chips (counts, exit, tests) keep their width; the summary truncates instead (CH-13). */
  :global([data-chat-density='compact'] .tcall[data-tool-call] > summary > .tc-chips) { flex: none; }
  :global([data-chat-density='compact'] .tcall[data-tool-call] > summary > .tc-chips > .badge) { flex: none; overflow: visible; }
  /* Short actions fit next to the status. A longer command starts on its own line. */
  @container tcall (max-width: 480px) {
    :global(.tcall[data-tool-call] > summary > .tc-s) { flex-basis: max-content; }
    :global([data-chat-density='compact'] .tcall[data-tool-call] > summary > .tc-chips) { max-width: 100%; flex-wrap: wrap; }
  }
</style>
