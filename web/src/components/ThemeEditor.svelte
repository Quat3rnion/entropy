<script>
  import {onMount} from 'svelte';
  import {registerDraft} from '../lib/unsaved.js';
  // Custom theme editor (M7.35): every token, grouped, with a colour picker and the exact value; a live preview pane (a chat turn with tool
  // rows, a card, notes, buttons and the chart colours) painted with the draft tokens only, so the page keeps its own theme while editing;
  // and the contrast checks of lib/themes.js beside the tokens they involve. Below WCAG AA the save needs a confirmation; a high contrast
  // theme cannot be saved below AAA.
  import {TOKEN_GROUPS, TOKEN_HELP, TOKENS, parseColor, isColor, toHex, contrastChecks, baseOf} from '../lib/themes.js';
  import ToolCallRow from './ToolCallRow.svelte';
  let {theme, isNew = false, onsave, oncancel} = $props();

  // svelte-ignore state_referenced_locally
  const start = theme;
  let name = $state(start.name), mode = $state(start.mode), aaa = $state(start.contrast === 'aaa');
  let values = $state(Object.fromEntries(TOKENS.map(k => [k, start.tokens[k] ?? baseOf(start.mode).tokens[k]])));
  let confirming = $state(false);
  const uid = Math.random().toString(36).slice(2, 7);

  const invalid = $derived(TOKENS.filter(k => !isColor(values[k])));
  const tokens = $derived(Object.fromEntries(TOKENS.map(k => [k, isColor(values[k]) ? values[k].trim() : start.tokens[k]])));
  const draft = $derived({...start, name: name.trim(), mode, contrast: aaa ? 'aaa' : 'aa', tokens});
  const initial = JSON.stringify($state.snapshot(draft));
  onMount(() => registerDraft({scope: 'view', label: 'custom theme', dirty: () => JSON.stringify(draft) !== initial, discard: () => oncancel?.()}));
  const checks = $derived(contrastChecks(draft));
  const failing = $derived(checks.filter(c => !c.pass));
  const byToken = $derived.by(() => {
    const m = {};
    for (const c of failing) for (const k of [c.fg, c.bg]) (m[k] ??= []).push(c);
    return m;
  });
  const previewStyle = $derived(TOKENS.map(k => `--${k}: ${tokens[k]}`).join('; ') + `; color-scheme: ${mode}`);
  const nameProblem = $derived(!name.trim() ? 'Give the theme a name.' : name.trim().length > 60 ? 'Use 60 characters or fewer.' : '');
  const blocked = $derived(nameProblem || invalid.length ? true : aaa && failing.length > 0);

  const hexOf = v => { const c = parseColor(v); return c ? toHex(c) : '#000000'; };
  function picked(k, hex) {
    const old = parseColor(values[k]), c = parseColor(hex);
    values[k] = old && old.a < 1 ? `rgba(${c.r}, ${c.g}, ${c.b}, ${old.a})` : hex;
    confirming = false;
  }
  const fmt = r => `${r.toFixed(2)}:1`;
  const pairLabel = c => `${c.fg} on ${c.bg}`;
  function save() {
    if (blocked) return;
    if (failing.length && !confirming) { confirming = true; return; }
    onsave({...$state.snapshot(draft), builtin: false});
  }

  // Sample rows for the preview: they are the real tool row component, fed with fixed text.
  const sampleRead = {name: 'read', args: {path: 'src/lib.rs', offset: 1, limit: 3}, output: '1\tfn main() {\n2\t    println!("ready");\n3\t}'};
  const sampleShell = {name: 'managed_shell', args: {command: 'cargo test -p harness'}, output: 'running 12 tests\ntest result: ok. 12 passed; 0 failed\n[exit 0]'};
  const sampleFail = {name: 'grep', args: {pattern: 'TODO', path: 'src'}, output: 'error: path not found: src/old'};
</script>

<div class="th-editor" data-theme-editor>
  <div class="between">
    <h3>{isNew ? 'New custom theme' : `Edit ${start.name}`}</h3>
    <span class="badges"><span class="badge" data-tone={failing.length ? 'warn' : 'ok'} data-theme-check-summary><span class="shape" aria-hidden="true"></span>{checks.length - failing.length} of {checks.length} contrast pairs pass</span></span>
  </div>
  <div class="th-grid">
    <div class="stack tight th-form">
      <div class="split">
        <label class="field"><span>Name</span><input bind:value={name} maxlength="80" autocomplete="off" data-theme-name></label>
        <label class="field"><span>Mode</span><select bind:value={mode} data-theme-mode><option value="dark">Dark</option><option value="light">Light</option></select></label>
      </div>
      {#if nameProblem}<p class="hint bad-t" data-problem>{nameProblem}</p>{/if}
      <label class="check"><input type="checkbox" bind:checked={aaa} data-theme-aaa> High contrast theme: text must reach WCAG AAA (7:1)</label>
      {#each TOKEN_GROUPS as g, gi (g.id)}
        <details class="disclosure" open={gi < 3} data-token-group={g.id}>
          <summary>{g.label} {#if g.tokens.some(k => byToken[k])}<span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>{g.tokens.filter(k => byToken[k]).length} to check</span>{/if}</summary>
          <div class="dbody th-tokens">
            {#each g.tokens as k (k)}
              <div class="th-tok" data-token={k}>
                <input type="color" value={hexOf(values[k])} oninput={e => picked(k, e.currentTarget.value)} aria-label="Pick {k}" class="th-color">
                <label class="field th-val"><span><code>--{k}</code> <span class="faint xs">{TOKEN_HELP[k]}</span></span>
                  <input value={values[k]} oninput={e => { values[k] = e.currentTarget.value; confirming = false; }} spellcheck="false" autocomplete="off" class="mono" aria-invalid={!isColor(values[k])}
                    aria-describedby={!isColor(values[k]) || byToken[k] ? `${uid}-${k}` : undefined}></label>
                {#if !isColor(values[k])}<p class="hint bad-t th-msg" id="{uid}-{k}" data-problem>Use #rrggbb, #rrggbbaa, rgb(), rgba() or transparent.</p>
                {:else if byToken[k]}<p class="hint warn-t th-msg" id="{uid}-{k}" data-contrast-warning={k}>{byToken[k].map(c => `${pairLabel(c)} ${fmt(c.ratio)}, needs ${c.min}:1`).join('; ')}</p>{/if}
              </div>
            {/each}
          </div>
        </details>
      {/each}
      <details class="disclosure flat" data-theme-checks><summary>All contrast checks ({checks.length})</summary>
        <div class="table-wrap free"><table class="data"><thead><tr><th>Pair</th><th class="num">Ratio</th><th class="num">Needs</th><th>Result</th></tr></thead>
          <tbody>{#each checks as c (c.id)}<tr><td data-label="Pair"><code>{c.fg}</code> on <code>{c.bg}</code></td><td data-label="Ratio" class="num">{fmt(c.ratio)}</td><td data-label="Needs" class="num">{c.min}:1</td>
            <td data-label="Result"><span class="badge" data-tone={c.pass ? 'ok' : 'warn'}><span class="shape" aria-hidden="true"></span>{c.pass ? 'pass' : 'below'}</span></td></tr>{/each}</tbody></table></div>
      </details>
    </div>

    <div class="th-preview-wrap">
      <p class="eyebrow" id="{uid}-pv">Live preview</p>
      <div class="th-preview" style={previewStyle} role="group" aria-labelledby="{uid}-pv" data-theme-preview>
        <div class="msg" data-role="user"><div class="m-head"><b class="m-role">You</b></div><div class="m-body"><p>Run the tests and fix the failing one.</p></div></div>
        <div class="msg" data-role="assistant"><div class="m-head"><b class="m-role">Assistant</b><span class="badge plain">model-1</span></div>
          <div class="m-body stack tight">
            <ToolCallRow call={sampleRead} phase="done" />
            <ToolCallRow call={sampleShell} phase="done" />
            <ToolCallRow call={sampleFail} phase="error" />
            <p>All 12 tests pass. See <a href="#preview" onclick={e => e.preventDefault()}>the run log</a> and <code>src/lib.rs</code>.</p>
          </div></div>
        <div class="item-card"><div class="between"><b>Fix the flaky test</b><span class="badges"><span class="badge" data-status="running"><span class="shape" aria-hidden="true"></span>running</span><span class="badge" data-status="review"><span class="shape" aria-hidden="true"></span>review</span></span></div>
          <p class="muted small">Secondary text <span class="faint">and a faint label</span></p>
          <div class="cluster"><button type="button" class="btn small primary" tabindex="-1">Primary</button><button type="button" class="btn small" tabindex="-1">Button</button><button type="button" class="btn small danger" tabindex="-1">Delete</button><button type="button" class="btn small armed" tabindex="-1">Confirm</button></div></div>
        <p class="note ok slim">Saved.</p><p class="note warn slim">Model busy: retry in a minute.</p><p class="note bad slim">The run failed.</p><p class="note info slim">Two cards wait for review.</p>
        <div class="th-chart" aria-label="Chart colours">{#each [1, 2, 3, 4, 5, 6] as i (i)}<span style:background="var(--chart-{i})" style:height="{18 + i * 6}px"></span>{/each}</div>
        <pre class="udiff"><span class="dl" data-k="hunk">@@ -1,2 +1,2 @@</span><span class="dl" data-k="del">-let ready = false;</span><span class="dl" data-k="add">+let ready = true;</span></pre>
        <button type="button" class="btn small th-focus" tabindex="-1">Focus ring</button>
      </div>
    </div>
  </div>

  {#if invalid.length}<p class="note bad slim" role="alert">{invalid.length} token{invalid.length === 1 ? ' has' : 's have'} a value that is not a colour: {invalid.join(', ')}.</p>{/if}
  {#if aaa && failing.length}<p class="note warn slim" role="status" data-theme-aaa-block>A high contrast theme needs AAA: {failing.length} pair{failing.length === 1 ? ' is' : 's are'} below the bar. Fix them, or clear "High contrast theme".</p>
  {:else if confirming}<p class="note warn slim" role="alert" data-theme-confirm>{failing.length} pair{failing.length === 1 ? ' is' : 's are'} below WCAG AA (4.5:1 for text, 3:1 for UI parts). Text may be hard to read. Save anyway?</p>{/if}
  <div class="cluster">
    <button class="btn primary" onclick={save} disabled={blocked} data-theme-save>{confirming ? 'Save anyway' : isNew ? 'Save theme' : 'Save changes'}</button>
    <button class="btn" onclick={oncancel} data-theme-cancel>Cancel</button>
    <span class="hint">Changes show only in the preview until you save.</span>
  </div>
</div>
