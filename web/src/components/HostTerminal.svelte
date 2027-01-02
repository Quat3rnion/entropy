<script>
  import {onDestroy, tick} from 'svelte';
  import {Terminal} from '@xterm/xterm';
  import {FitAddon} from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';
  import {api, post} from '../lib/api.js';
  import {inputChunks, outputBytes} from '../lib/checkout.js';
  import {registerDraft} from '../lib/unsaved.js';
  import {activeTheme} from '../lib/store.svelte.js';

  let {project, directory, remote = false} = $props();
  let host, closeButton = $state(), active, terminal, observer, timer, expiry;
  let termMounted = $state(false);
  function terminalTheme() {
    if (!host) return null;
    const style = getComputedStyle(host);
    const token = key => style.getPropertyValue(key).trim();
    return {background: token('--bg'), foreground: token('--text'), cursor: token('--accent'), selectionBackground: token('--selection')};
  }
  $effect(() => {
    activeTheme();
    if (!termMounted || !terminal || !host) return;
    tick().then(() => { const theme = terminalTheme(); if (terminal && theme) terminal.options.theme = theme; });
  });
  let state = $state('Closed'), error = $state(''), notice = $state(''), size = $state(''), resumed = $state(false);
  const connected = $derived(state === 'Connected');
  const reconnecting = $derived(state === 'Reconnecting');
  const live = $derived(connected || reconnecting);
  const LOST_OUTPUT = 'The connection is back. Some output can be missing.';
  const BUSY = 'The program does not read its input now. Your input waits and is sent in order.';
  const UNKNOWN_INPUT = 'The connection failed while your input was sent. The host may have received it. It was not sent again, and later input was discarded. Check the screen before you type.';
  // The controller does not have this session any more, or refuses this caller. Each other failure can be temporary.
  const gone = e => [401, 403, 404].includes(e.status);
  const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
  const backoff = failures => Math.min(500 * 2 ** failures, 10000);
  const busy = $derived(state === 'Opening' || state === 'Closing');
  const dimensions = () => ({cols: terminal.cols, rows: terminal.rows});

  function dispose() {
    clearTimeout(timer); clearTimeout(expiry); expiry = null;
    observer?.disconnect();
    terminal?.dispose();
    terminal = null; termMounted = false; size = '';
  }
  function release({project, session}) {
    return api('/terminal/close', {method: 'POST', body: JSON.stringify({project, session}), keepalive: true});
  }
  async function close(reason = '') {
    const previous = active;
    active = null; dispose();
    error = reason; notice = ''; resumed = false;
    state = 'Closing';
    if (previous?.session) {
      try { await release(previous); }
      catch (e) { error = `${reason} Could not confirm that the shell closed: ${e.message} The controller closes a shell after 30 minutes without requests.`.trim(); }
    }
    state = 'Closed';
  }
  // Leaving this view ends the shell, so the panel asks first, as it does for unsaved text.
  const unregister = registerDraft({label: 'the open terminal (its shell and the command in it will stop)', dirty: () => !!active?.session, discard: () => {}});
  onDestroy(() => { unregister(); close(); });
  function beforeUnload(event) { if (active?.session) { event.preventDefault(); event.returnValue = true; } }

  // Keep the last screen. There is no session to close.
  function end(run, reason) {
    if (active !== run) return;
    clearTimeout(timer); clearTimeout(expiry); expiry = null;
    active = null; error = reason; state = 'Exited';
    terminal.options.disableStdin = true;
  }
  function reconnect(run) {
    if (active !== run) return;
    state = 'Reconnecting'; resumed = false;
    terminal.options.disableStdin = true;
    if (remote) expiry ??= setTimeout(() => {
      if (active === run) close('The SSH terminal did not reconnect within two minutes. Input was not replayed.');
    }, 120000);
  }

  let polling, failures = 0, lostOutput = false;
  async function poll(run) {
    clearTimeout(timer);
    if (polling === run) return;
    polling = run;
    let delay = 120;
    try {
      const {output, exited} = await post('/terminal/poll', run, 35000);
      if (active !== run) return;
      if (output) { terminal.write(outputBytes(output)); delay = 10; }
      if (exited) { end(run, ''); return; }
      failures = 0; clearTimeout(expiry); expiry = null;
      if (state === 'Reconnecting') {
        state = 'Connected'; resumed = remote; terminal.options.disableStdin = false;
        if (lostOutput && !notice.includes(LOST_OUTPUT)) notice = `${notice} ${LOST_OUTPUT}`.trim();
        lostOutput = false;
      }
    } catch (e) {
      if (active !== run) return;
      if (gone(e)) { end(run, `The controller ended this terminal session: ${e.message}`); return; }
      // The controller removes output from its buffer when it answers, so a lost answer is lost output.
      if (e.status !== 429) lostOutput = true;
      reconnect(run);
      delay = backoff(failures++);
    } finally { if (polling === run) polling = null; }
    timer = setTimeout(() => poll(run), delay);
  }
  async function open() {
    if (active || busy) return;
    dispose(); error = ''; notice = ''; resumed = false; state = 'Opening';
    const run = active = {project};
    try {
      const access = await post('/fs/access', run);
      if (active !== run) return;
      if (access?.terminal !== true) throw new Error(remote ? 'The controller did not grant access to this remote shell.' : 'A shell needs an administrator session or a direct local connection with sign-in off.');
      const style = getComputedStyle(host);
      const token = key => style.getPropertyValue(key).trim();
      terminal = new Terminal({
        scrollback: 10000, screenReaderMode: true, disableStdin: true, minimumContrastRatio: 4.5,
        fontFamily: token('--font-mono'), fontSize: parseFloat(style.fontSize),
        theme: terminalTheme()
      });
      termMounted = true;
      const fit = new FitAddon();
      terminal.loadAddon(fit);
      terminal.open(host); fit.fit();
      const initial = dimensions();
      const response = await post('/terminal/open', {...run, ...initial});
      if (!response?.session) throw new Error('The controller did not return a shell session.');
      run.session = response.session;
      if (active !== run) { await release(run); return; }
      state = 'Connected'; terminal.options.disableStdin = false;
      failures = 0; lostOutput = false;
      let queue = Promise.resolve(), batch = 0;
      // Preserve order across keystrokes, paste chunks and resize events. A 429 means that nothing was accepted, so the same request is sent
      // again. After any other failure the host may have the input: it is not sent again, and the input behind it is dropped, because a
      // command with a missing part can do something else. A resize can always be sent again.
      function send(action, payload) {
        const mine = batch, input = action === 'input';
        queue = queue.then(async () => {
          for (let tries = 0; active === run && (!input || mine === batch); tries++) {
            try {
              await post(`/terminal/${action}`, {...run, ...payload});
              if (input && notice === BUSY) notice = '';
              return;
            } catch (e) {
              if (active !== run) return;
              if (gone(e)) { end(run, `The controller ended this terminal session: ${e.message}`); return; }
              const refused = e.status >= 400 && e.status < 500 && e.status !== 408;
              if (e.status === 429) { if (input) notice = BUSY; }
              else if (input) {
                batch++;
                if (refused) error = `The controller refused the input: ${e.message}`;
                else { notice = UNKNOWN_INPUT; reconnect(run); }
                return;
              } else if (refused) return;
              await wait(backoff(tries));
            }
          }
        });
      }
      terminal.onData(text => { for (const data of inputChunks(text)) send('input', {data}); });
      terminal.onBinary(bytes => send('input', {data: btoa(bytes)}));
      terminal.attachCustomKeyEventHandler(event => {
        if (event.key === 'Tab' && event.shiftKey) {
          event.preventDefault(); closeButton?.focus(); return false;
        }
        return true;
      });
      terminal.onResize(({cols, rows}) => {
        size = `${cols} × ${rows}`;
        if (active === run) send('resize', {cols, rows});
      });
      size = `${initial.cols} × ${initial.rows}`;
      observer = new ResizeObserver(() => { if (terminal) fit.fit(); });
      observer.observe(host);
      await tick();
      if (active === run) { terminal.focus(); poll(run); }
    } catch (e) { if (active === run) close(e.message); }
  }
  async function paste() {
    const run = active;
    try {
      const text = await navigator.clipboard.readText();
      if (!run || run !== active || !connected) return;
      if (/[\r\n]/.test(text) && !confirm('The clipboard contains line breaks. Pasting can run commands immediately. Paste anyway?')) return;
      error = ''; terminal.paste(text); terminal.focus();
    } catch { if (run === active) error = 'Clipboard access failed. Use the browser paste command in the terminal.'; }
  }
</script>

<svelte:window onbeforeunload={beforeUnload} onpagehide={() => close()} ononline={() => { if (reconnecting) poll(active); }} />
<section class="panel" aria-labelledby="terminal-h">
  <header>
    <h2 id="terminal-h">Terminal <span class="badge" class:plain={!reconnecting} role="status" data-tone={connected ? 'ok' : reconnecting ? 'warn' : undefined}>{state}</span></h2>
    <div class="cluster">
      {#if live || state === 'Exited'}
        <span class="small muted num">{size}</span>
        {#if connected}<button class="btn small" onclick={paste}>Paste</button>{/if}
        {#if reconnecting}<button class="btn small primary" onclick={() => poll(active)}>Try now</button>{/if}
        <button class="btn small" onclick={() => { notice = ''; terminal.clear(); terminal.focus(); }}>Clear</button>
        <button class="btn small" bind:this={closeButton} onclick={() => close()}>Close terminal</button>
      {/if}
      {#if !live}<button class="btn small primary" disabled={busy} onclick={open}>{state === 'Exited' ? 'Reopen terminal' : 'Open terminal'}</button>{/if}
    </div>
  </header>
  <div class="body">
    <p class="small muted wrap-any">Starting directory <code>{directory}</code></p>
    {#if reconnecting}
      <p class="note warn" role="status" data-terminal-reconnecting><b>Connection lost.</b> The shell and its command continue on the host. The panel tries again{remote ? ' for up to two minutes' : ''}. You cannot type until the connection is back.</p>
    {:else if remote && !connected}
      <p class="note warn"><b>SSH shell.</b> Commands run as the remote SSH account, outside the sandbox. They can change files outside this project. Output is not redacted. Leaving this page or changing projects closes the shell.</p>
    {:else if !connected}
      <p class="note warn"><b>Host shell.</b> Commands run as the controller user, outside the sandbox. They can change files outside this project. Output is not redacted. Leaving this page or changing projects closes the shell.</p>
    {:else}
      <p class="hint">{remote ? 'Remote SSH account' : 'Host shell'} · Output is not redacted. Press Shift+Tab to return to the controls.</p>
    {/if}
    {#if notice}<p class="note warn" role="status" data-terminal-notice>{notice}</p>{/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
    {#if resumed && connected}<p class="hint" role="status">Reconnected. Check the shell before continuing. Input was not replayed.</p>{/if}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="terminal-frame" hidden={state === 'Closed' || state === 'Closing'} onkeydown={event => event.stopPropagation()}>
      <div class="screen" bind:this={host}></div>
    </div>
  </div>
</section>

<style>
  .terminal-frame { background: var(--bg); padding: var(--s-2); border: 1px solid var(--line-strong); border-radius: var(--r-md); }
  .terminal-frame:focus-within { outline: 2px solid var(--focus); }
  .screen { height: clamp(14rem, calc(100dvh - 20rem), 72rem); font-size: var(--fs-md); overflow: hidden; }
  .screen :global(.xterm-helper-textarea) { min-height: 0; resize: none; }
</style>
