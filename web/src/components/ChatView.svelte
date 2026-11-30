<script>
  // Operator console for the orchestrator, over POST /api/chat. The controller parses slash commands, $skills and @tools, applies the actions and answers with
  // {text, commands, skills, tool_calls, actions}. Everything shown comes from those answers, from a session transcript or from /api/usage and /api/tools.
  // This page writes no reply of its own. The endpoint does not call a model, so a plain message comes back as an echo.
  import {onMount, tick} from 'svelte';
  import Combo from './Combo.svelte';
  import Markdown from './Markdown.svelte';
  import NoProject from './NoProject.svelte';
  import UsageTiles from './UsageTiles.svelte';
  import {ui, projectLabel} from '../lib/store.svelte.js';
  import {api, post, enc} from '../lib/api.js';
  import {relTime, clock, sessionOptions, redactText, shortId, liveSession} from '../lib/format.js';
  import {parseHelp, skillCatalog, tokenAt, suggest, applySuggestion, makeTurn, actionInfo, actionStatus, visibleActions, bound} from '../lib/orchestrator.js';

  let sessions = $state(null), sessErr = $state(''), sid = $state(''), history = $state(null), histErr = $state('');
  let commands = $state(null), cmdErr = $state(''), cmdLoading = $state(false), skills = $state(null), skillErr = $state(''), tools = $state(null), toolErr = $state('');
  let usage = $state(null), usageErr = $state(''), scope = $state('all');
  let text = $state(''), caret = $state(0), sending = $state(false), dismissed = $state(false), active = $state(0), area = $state(), listEl = $state(), starting = $state(false);
  const key = $derived(`${ui.project}|${sid}`);
  const turns = $derived(ui.chat[key] ?? []);
  const token = $derived(dismissed ? null : tokenAt(text, caret));
  const items = $derived(suggest(token, commands ?? [], skills ?? [], 8, tools ?? []));
  const open = $derived(items.length > 0);
  const sessionChoices = $derived(sessionOptions(sessions));
  const sel = $derived((sessions ?? []).find(s => s.id === sid));
  const orchestrator = $derived(ui.agentsGlobal?.name ?? 'orchestrator');
  const uid = Math.random().toString(36).slice(2, 7);
  // Every action of this tab, newest first, for the activity rail.
  const recent = $derived(turns.flatMap((t, ti) => (t.error ? [{id: t.id + 'e', turn: t.id, n: ti + 1, title: 'Message refused', status: {label: 'refused', tone: 'bad'}, at: t.at}]
    : visibleActions(t.actions).map((a, k) => { let ri = 0; for (let j = 0; j < k; j++) if (visibleActions(t.actions)[j].type === 'run_tool') ri++; const info = actionInfo(a);
      return {id: t.id + k, turn: t.id, n: ti + 1, title: info.type === 'run_tool' ? `@${a.data?.name}` : info.title, status: actionStatus(a, t.tools, ri), at: t.at}; }))).reverse().slice(0, 8));

  async function loadSessions() {
    if (!ui.project) return;
    try { sessions = await api(`/sessions?project=${enc(ui.project)}`); sessErr = ''; } catch (e) { sessErr = e.message; }
  }
  async function loadHistory() {
    history = null; histErr = ''; if (!sid) return; const id = sid;
    try { const h = await api(`/sessions/${enc(id)}/transcript`); if (id === sid) { history = h; ui.chat[key] = []; } } catch (e) { if (id === sid) histErr = e.message; }
    await scroll();
  }
  async function loadCatalogs() {
    skills = null; skillErr = ''; tools = null; toolErr = ''; if (!ui.project) return; const p = ui.project;
    try { const r = await api(`/extensions?kind=skill&scope=project:${p}`); if (p === ui.project) skills = skillCatalog(r); } catch (e) { skillErr = e.message; skills = skillCatalog([]); }
    try { const r = await api('/tools'); if (p === ui.project) tools = Array.isArray(r) ? r.filter(x => typeof x === 'string').sort() : []; } catch (e) { toolErr = e.message; tools = []; }
  }
  // The command catalog is the controller's own /help answer. It is asked for the first time a "/" is typed, so opening this view only reads. With no
  // session id the controller records nothing for it.
  async function loadCommands() {
    if (cmdLoading || commands || !ui.project) return; cmdLoading = true; const p = ui.project;
    try { const r = await post('/chat', {project_id: p, input: '/help'}); if (p === ui.project) { commands = parseHelp(r.text); cmdErr = ''; } } catch (e) { cmdErr = e.message; } finally { cmdLoading = false; }
  }
  async function loadUsage() {
    const s = scope === 'session' && sid ? sid : '';
    try { const u = await api(s ? `/usage?session=${enc(s)}` : '/usage'); if ((scope === 'session' && sid ? sid : '') === s) { usage = u; usageErr = ''; } } catch (e) { usage = null; usageErr = e.message; }
  }
  onMount(loadSessions);
  $effect(() => { if (token?.kind === 'command' && !commands && !cmdErr) loadCommands(); });
  $effect(() => { ui.project; sid = ''; commands = null; cmdErr = ''; loadSessions(); loadCatalogs(); });
  $effect(() => { sid; loadHistory(); });
  $effect(() => { if (!sid && scope === 'session') scope = 'all'; });
  $effect(() => { scope; sid; usage = null; loadUsage(); });

  async function scroll() { await tick(); if (listEl) listEl.scrollTop = listEl.scrollHeight; }
  const sync = () => { caret = area?.selectionStart ?? text.length; };
  function oninput() { dismissed = false; active = 0; sync(); }

  function accept(i = active) {
    const item = items[i]; if (!item || !token) return;
    const r = applySuggestion(text, token, item); text = r.text; dismissed = false; active = 0;
    tick().then(() => { area?.focus(); area?.setSelectionRange(r.caret, r.caret); caret = r.caret; });
  }
  function keydown(e) {
    if (open) {
      if (e.key === 'ArrowDown') { e.preventDefault(); active = (active + 1) % items.length; return; }
      if (e.key === 'ArrowUp') { e.preventDefault(); active = (active - 1 + items.length) % items.length; return; }
      if (e.key === 'Enter' || e.key === 'Tab') { e.preventDefault(); accept(); return; }
      if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); dismissed = true; return; }
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); }
  }

  async function send() {
    const input = text.trim(); if (!input || sending || !ui.project) return;
    sending = true; const k = key, at = new Date().toISOString();
    try {
      const r = await post('/chat', {project_id: ui.project, ...(sid ? {session_id: sid} : {}), input});
      ui.chat[k] = [...(ui.chat[k] ?? []), {...makeTurn(input, r, at), id: at + (ui.chat[k]?.length ?? 0)}]; text = ''; caret = 0;
      if (sid) loadSessions();
    } catch (e) { ui.chat[k] = [...(ui.chat[k] ?? []), {id: at + 'e', at, input, error: e.message, actions: [], tools: [], text: ''}]; }
    finally { sending = false; await scroll(); area?.focus(); loadUsage(); }
  }
  async function startSession() {
    if (starting || !ui.project) return; starting = true;
    try { const s = await post('/sessions', {agent: orchestrator, project: ui.project, goal: 'Operator chat'}); await loadSessions(); sid = s.id; }
    catch (e) { sessErr = e.message; } finally { starting = false; }
  }
  async function jump(id) { await tick(); const el = document.getElementById('turn-' + uid + '-' + id); if (el) { el.scrollIntoView({block: 'nearest'}); el.focus(); } }
  // Persisted transcript entries with an "echo" mark when the controller's answer repeats the message before it.
  const histRows = $derived((history ?? []).map((m, i, all) => ({...m, echo: m.role === 'assistant' && i > 0 && all[i - 1].role === 'user' && all[i - 1].text.trim() === m.text.trim() && !m.text.startsWith('/')})));
  const tone = t => (t === 'bad' ? 'bad' : t === 'warn' ? 'warn' : t === 'ok' ? 'ok' : t === 'unknown' ? 'unknown' : 'info');
  const lineCount = s => (s ? s.split('\n').length : 0);
  const argsText = a => { const s = JSON.stringify(a ?? {}); return bound(s, 240); };
</script>

{#if !ui.project}
  <NoProject text="Chat talks to the orchestrator of one project." />
{:else}
<div class="stack">
  <div class="note info" role="note">
    <b>The controller handles every message.</b> It parses <code>/commands</code>, <code>$skills</code> and <code>@tool {'{json}'}</code>, applies the actions itself and answers. This chat does not call a model, so a plain message comes back as an echo. Nothing on this page is written by the browser.
  </div>

  <section class="panel console" aria-labelledby="ch-h">
    <header class="c-head">
      <div class="c-id">
        <h2 id="ch-h">Chat</h2>
        <span class="c-proj" data-context="project"><span class="truncate">{projectLabel(ui.project)}</span> <code class="faint">{shortId(ui.project)}</code></span>
        <span class="badge" data-tone={sid ? (sel && liveSession(sel) ? 'ok' : 'info') : 'unknown'} data-context="session"><span class="shape" aria-hidden="true"></span>{sid ? `session ${sel?.status ?? 'selected'}` : 'not recorded'}</span>
        {#if tools && !toolErr}<span class="badge plain" data-context="tools">{tools.length} {tools.length === 1 ? 'tool' : 'tools'}</span>{/if}
        {#if skills}<span class="badge plain" data-context="skills">{skills.length} {skills.length === 1 ? 'skill' : 'skills'}</span>{/if}
        <span class="grow"></span>
        <button class="btn small" disabled={starting} onclick={startSession}>Start recorded session</button>
      </div>
      <div class="c-row">
        <div class="c-sess"><Combo label="Record in session" bind:value={sid} options={sessionChoices} clearable loading={sessions === null && !sessErr} error={sessErr}
          empty="This project has no sessions. Start a recorded session, or chat without recording." placeholder={sid ? '' : 'No session: not recorded'} hint={sid ? 'The controller records this chat in the session.' : 'Not recorded: the controller answers but stores nothing.'} /></div>
        <div class="c-stats">
          <div class="c-stats-head"><span class="eyebrow">Token usage</span>
            <span class="faint xs" title="The usage endpoint has no project filter">{scope === 'all' ? 'every session on the controller, not only this project' : 'this session only'}</span>
            <div class="seg small" role="group" aria-label="Usage scope">
              <button aria-pressed={scope === 'session'} disabled={!sid} title={sid ? '' : 'Select a session to see its usage'} onclick={() => (scope = 'session')}>This session</button>
              <button aria-pressed={scope === 'all'} onclick={() => (scope = 'all')}>All sessions</button></div></div>
          <UsageTiles summary={usage} error={usageErr} label={scope === 'session' ? 'Usage of this session' : 'Usage of all sessions'} compact />
        </div>
      </div>
    </header>

    <div class="c-main">
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <ol class="chat" bind:this={listEl} aria-label="Conversation" tabindex="0">
        {#if sid && histErr}<li class="chat-note"><p class="note bad" role="alert">The transcript could not be read: {histErr}</p></li>{/if}
        {#if sid && history === null && !histErr}<li class="chat-note"><p class="hint">Loading the transcript...</p></li>{/if}
        {#if sid && history && !history.length && !turns.length}<li class="chat-note"><p class="hint">The transcript is empty.</p></li>{/if}
        {#if !sid && !turns.length}<li class="chat-note"><p class="hint">No messages yet. Type a message, or start with <code>/help</code>. Without a recorded session, messages are kept only in this browser tab.</p></li>{/if}
        {#each histRows as m, i (i)}
          <li class="turn hist">
            <div class="msg" data-role={m.role} data-source="transcript">
              <div class="m-head"><span class="m-role">{m.role}</span><time class="faint xs" datetime={m.at} title={clock(m.at)}>{relTime(m.at, ui.now)}</time>{#if m.echo}<span class="badge plain" data-echo title="The controller repeated the message: no model reply was generated">echo</span>{/if}</div>
              <div class="m-body">{#if m.role === 'user'}<p class="pre-wrap">{redactText(m.text)}</p>{:else}<Markdown text={m.text} label="{m.role} message" />{/if}</div>
            </div>
          </li>
        {/each}
        {#each turns as t, ti (t.id)}
          <li class="turn" id="turn-{uid}-{t.id}" tabindex="-1" aria-label="Turn {ti + 1}">
            <div class="msg" data-role="user" data-source="turn">
              <div class="m-head"><span class="m-role">user</span><time class="faint xs" datetime={t.at} title={clock(t.at)}>{relTime(t.at, ui.now)}</time><span class="faint xs mono">#{ti + 1}</span></div>
              <div class="m-body"><p class="pre-wrap">{redactText(t.input)}</p></div>
            </div>
            {#if t.error}
              <div class="msg" data-role="system" data-source="turn">
                <div class="m-head"><span class="m-role">system</span></div>
                <div class="m-body"><p class="note bad" role="alert" data-chat-error>The controller refused this message: {t.error}</p></div>
              </div>
            {:else}
              {#if t.text.trim()}
                <div class="msg" data-role="assistant" data-source="turn">
                  <div class="m-head"><span class="m-role">assistant</span>
                    {#if t.echo}<span class="badge plain" data-echo title="The controller repeated the message: no model reply was generated">echo</span>{/if}
                    {#each t.commands as c (c)}<span class="badge plain" data-command>{c}</span>{/each}{#each t.skills as s (s)}<span class="badge plain" data-skill>${s}</span>{/each}</div>
                  <div class="m-body"><Markdown text={t.text} label="assistant message" /></div>
                </div>
              {/if}
              {#each t.tools as tool, k (k)}
                {@const b = bound(tool.output)}{@const a = argsText(tool.args)}{@const legacy = tool.ok === null && /bytes of output$/.test(tool.output)}
                <div class="msg" data-role="tool" data-source="turn" data-tool={tool.name} data-ok={String(tool.ok)}>
                  <div class="m-head"><span class="m-role">tool</span>
                    <span class="badge" data-tone="warn"><span class="shape" aria-hidden="true"></span>@{tool.name}</span>
                    <span class="badge" data-tone={tool.ok === true ? 'ok' : tool.ok === false ? 'bad' : 'info'} data-tool-status><span class="shape" aria-hidden="true"></span>{tool.ok === true ? 'succeeded' : tool.ok === false ? 'failed' : 'ran'}</span>
                    {#if tool.truncated}<span class="badge" data-tone="warn" data-truncated>truncated by the controller</span>{/if}</div>
                  <div class="m-body">
                    <p class="m-args" title="Arguments sent to the tool"><span class="faint xs">arguments</span> <code>{a.text}{a.cut ? '...' : ''}</code></p>
                    {#if tool.output}
                      <div data-tool-output><Markdown text={b.text} label="{tool.name} output" compact toggle start="source" /></div>
                      <p class="hint xs">{lineCount(tool.output)} {lineCount(tool.output) === 1 ? 'line' : 'lines'}, {tool.output.length} characters{#if b.cut}. <span data-cut>Shown {b.text.length} characters; {b.cut} more were cut.</span>{/if}{#if tool.truncated}. The controller cut the output at 1200 characters.{/if}</p>
                    {:else}<p class="hint">The controller returned no output for this run.</p>{/if}
                    {#if legacy}<p class="hint xs">This controller reports only a byte count, not the tool's own output.</p>{/if}
                  </div>
                </div>
              {/each}
              {#if visibleActions(t.actions).length}
                <div class="msg actions" data-role="system" data-source="turn">
                  <div class="m-head"><span class="m-role">actions</span><span class="faint xs">applied by the controller</span></div>
                  <div class="m-body">
                    <ul class="plain stack tight" aria-label="Orchestrator actions">
                      {#each visibleActions(t.actions) as a, k (k)}
                        {@const info = actionInfo(a)}{@const ri = visibleActions(t.actions).slice(0, k).filter(x => x.type === 'run_tool').length}{@const st = actionStatus(a, t.tools, ri)}
                        <li data-action={info.type}>
                          <details class="disclosure">
                            <summary><span class="badge" data-tone={tone(info.tone)}><span class="shape" aria-hidden="true"></span>{info.title}</span> <span class="badge" data-tone={tone(st.tone)} data-status={st.label}>{st.label}</span> <span class="truncate">{info.detail}</span></summary>
                            <div class="dbody">
                              <p class="hint">{#if info.type === 'run_tool'}The tool result is in the tool message above.{:else}The controller applies this itself and does not report whether it worked. Check the board or the session for the result.{/if}</p>
                              <pre aria-label="{info.title} as returned">{info.json}</pre>
                              {#if info.type === 'ask_approval'}<div><button class="btn small" onclick={() => { ui.view = 'settings'; ui.cc = 'permissions'; }}>Open tool permissions</button></div>{/if}
                              {#if ['dispatch', 'ready_card', 'create_card'].includes(info.type)}<div><button class="btn small" onclick={() => (ui.view = 'board')}>Open the board</button></div>{/if}
                            </div>
                          </details>
                        </li>
                      {/each}
                    </ul>
                  </div>
                </div>
              {/if}
            {/if}
          </li>
        {/each}
      </ol>

      <aside class="c-rail" aria-label="Recent actions">
        <h3 class="eyebrow">Recent actions {#if recent.length}<span class="count">{recent.length}</span>{/if}</h3>
        {#if !recent.length}<p class="hint xs">Actions the controller applies for your messages are listed here, newest first.</p>
        {:else}
          <ol class="plain rail-acts">
            {#each recent as r (r.id)}
              <li><button class="ra" data-recent={r.title} onclick={() => jump(r.turn)} aria-label="{r.title}, {r.status.label}, turn {r.n}">
                <span class="badge" data-tone={tone(r.status.tone)}><span class="shape" aria-hidden="true"></span>{r.status.label}</span>
                <span class="ra-t truncate">{r.title}</span><span class="faint xs mono">#{r.n}</span></button></li>
            {/each}
          </ol>
        {/if}
        {#if tools?.length && !toolErr}
          <details class="c-ctx"><summary>Tool context <span class="faint">{tools.length} tools</span></summary>
            <ul class="tool-chips plain" aria-label="Built-in tools">{#each tools as t (t)}<li><code>{t}</code></li>{/each}</ul></details>
        {/if}
      </aside>
    </div>

    <form class="composer" onsubmit={e => { e.preventDefault(); send(); }} aria-label="Message composer">
      <div class="composer-box">
        {#if open}
          <ul class="suggest" id="sug-{uid}" role="listbox" aria-label={token?.kind === 'command' ? 'Slash commands' : token?.kind === 'tool' ? 'Tools' : 'Skills'}>
            {#each items as it, i (it.name)}
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <li id="sug-{uid}-{i}" role="option" aria-selected={i === active} class:on={i === active} onmousedown={e => { e.preventDefault(); accept(i); }}>
                <b>{it.insert}</b>{#if it.description}<span class="faint xs">{it.description}</span>{/if}</li>
            {/each}
          </ul>
        {/if}
        <label class="field"><span>Message to the orchestrator</span>
          <textarea bind:this={area} bind:value={text} rows="3" role="combobox" aria-autocomplete="list" aria-expanded={open} aria-controls={open ? `sug-${uid}` : undefined}
            aria-activedescendant={open ? `sug-${uid}-${active}` : undefined} aria-haspopup="listbox" spellcheck="false"
            placeholder="Type / for commands, $ for skills, @ for tools" oninput={oninput} onkeydown={keydown} onkeyup={sync} onclick={sync} onselect={sync}></textarea></label>
      </div>
      <div class="cluster">
        <button class="btn primary" disabled={sending || !text.trim()}>{sending ? 'Sending...' : 'Send'}</button>
        <span class="faint xs">Enter sends, Shift+Enter adds a line. A <code>/command</code> starts the message; <code>@tool {'{json}'}</code> runs a tool.</span>
      </div>
      {#if cmdErr}<p class="hint err">Slash commands could not be loaded, so they are not suggested: {cmdErr}</p>{:else if cmdLoading}<p class="hint xs" role="status">Loading slash commands from the controller...</p>{/if}
      {#if skillErr}<p class="hint err">Skills could not be loaded, so only the built-in skill is suggested: {skillErr}</p>{/if}
      {#if toolErr}<p class="hint err">Tools could not be loaded, so they are not suggested: {toolErr}</p>{/if}
      {#if skills}<p class="hint xs" data-catalog>{commands ? `${commands.length} commands` : 'Commands load the first time you type /'}, {skills.length} skills{tools && !toolErr ? ` and ${tools.length} tools` : ''} from the controller. Chat recognises the skills of this project's catalog, not user-scope ones.</p>{/if}
    </form>
  </section>
</div>
{/if}
