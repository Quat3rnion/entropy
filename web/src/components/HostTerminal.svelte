<script>
  import {onDestroy, tick} from 'svelte';
  import {Terminal} from '@xterm/xterm';
  import {FitAddon} from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';
  import {api, post} from '../lib/api.js';
  import {inputChunks, outputBytes} from '../lib/checkout.js';

  let {project, directory} = $props();
  let host, closeButton = $state(), active, terminal, observer, timer;
  let state = $state('Closed'), error = $state(''), size = $state('');
  const connected = $derived(state === 'Connected');
  const busy = $derived(state === 'Opening' || state === 'Closing');
  const dimensions = () => ({cols: terminal.cols, rows: terminal.rows});

  function dispose() {
    clearTimeout(timer);
    observer?.disconnect();
    terminal?.dispose();
    terminal = null; size = '';
  }
  function release({project, session}) {
    return api('/terminal/close', {method: 'POST', body: JSON.stringify({project, session}), keepalive: true});
  }
  async function close(reason = '') {
    const previous = active;
    active = null; dispose();
    error = reason;
    state = 'Closing';
    if (previous?.session) {
      try { await release(previous); }
      catch (e) { error = `${reason} Could not confirm that the shell closed: ${e.message}`.trim(); }
    }
    state = 'Closed';
  }
  onDestroy(() => { close(); });

  async function poll(run) {
    try {
      const {output, exited} = await post('/terminal/poll', run, 35000);
      if (active !== run) return;
      if (output) terminal.write(outputBytes(output));
      if (exited) {
        active = null;
        terminal.options.disableStdin = true;
        state = 'Exited';
      } else timer = setTimeout(() => poll(run), output ? 10 : 120);
    } catch (e) { if (active === run) close(`Terminal disconnected: ${e.message}`); }
  }
  async function open() {
    if (active || busy) return;
    dispose(); error = ''; state = 'Opening';
    const run = active = {project};
    try {
      const access = await post('/fs/access', run);
      if (active !== run) return;
      if (access?.terminal !== true) throw new Error('A shell needs an administrator session or a direct local connection with sign-in off.');
      const style = getComputedStyle(host);
      const token = key => style.getPropertyValue(key).trim();
      terminal = new Terminal({
        scrollback: 10000, screenReaderMode: true, disableStdin: true, minimumContrastRatio: 4.5,
        fontFamily: token('--font-mono'), fontSize: parseFloat(style.fontSize),
        theme: {background: token('--bg'), foreground: token('--text'), cursor: token('--accent'), selectionBackground: token('--selection')}
      });
      const fit = new FitAddon();
      terminal.loadAddon(fit);
      terminal.open(host); fit.fit();
      const initial = dimensions();
      const response = await post('/terminal/open', {...run, ...initial});
      if (!response?.session) throw new Error('The controller did not return a shell session.');
      run.session = response.session;
      if (active !== run) { await release(run); return; }
      state = 'Connected'; terminal.options.disableStdin = false;
      let queue = Promise.resolve();
      // Preserve order across keystrokes, paste chunks and resize events. Do not replay failed input.
      function send(action, payload) {
        queue = queue.then(() => {
          if (active === run) return post(`/terminal/${action}`, {...run, ...payload});
        }).catch(e => { if (active === run) close(`Terminal ${action} failed: ${e.message}`); });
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
      if (!run || run !== active) return;
      if (/[\r\n]/.test(text) && !confirm('The clipboard contains line breaks. Pasting can run commands immediately. Paste anyway?')) return;
      error = ''; terminal.paste(text); terminal.focus();
    } catch { if (run === active) error = 'Clipboard access failed. Use the browser paste command in the terminal.'; }
  }
</script>

<svelte:window onpagehide={() => close()} />
<section class="panel" aria-labelledby="terminal-h">
  <header>
    <h2 id="terminal-h">Terminal <span class="badge plain" role="status" data-tone={connected ? 'ok' : undefined}>{state}</span></h2>
    <div class="cluster">
      {#if connected || state === 'Exited'}
        <span class="small muted num">{size}</span>
        {#if connected}<button class="btn small" onclick={paste}>Paste</button>{/if}
        <button class="btn small" onclick={() => { terminal.clear(); terminal.focus(); }}>Clear</button>
        <button class="btn small" bind:this={closeButton} onclick={() => close()}>Close terminal</button>
      {/if}
      {#if !connected}<button class="btn small primary" disabled={busy} onclick={open}>{state === 'Exited' ? 'Reopen terminal' : 'Open terminal'}</button>{/if}
    </div>
  </header>
  <div class="body">
    <p class="small muted">Starting directory <code>{directory}</code></p>
    {#if !connected}
      <p class="note warn"><b>Host shell.</b> Commands run as the controller user, outside the sandbox. They can change files outside this project. Output is not redacted. Leaving this page or changing projects closes the shell.</p>
    {:else}
      <p class="hint">Host shell · Output is not redacted. Press Shift+Tab to return to the controls.</p>
    {/if}
    {#if error}<p class="note bad" role="alert">{error}</p>{/if}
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
