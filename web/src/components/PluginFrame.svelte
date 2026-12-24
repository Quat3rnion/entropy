<script>
  import {onMount} from 'svelte';
  import {enc, post, outcomeUnknown} from '../lib/api.js';
  import {SANDBOX, blockFrameNavigation, frameWatch, loadProbe, LOAD_GRACE} from '../lib/interactions.js';
  import {panelRequest, pluginPanelDocument} from '../lib/plugin-panels.js';

  let {plugin, panel, grants} = $props();
  let frame = $state();
  let expanded = $state(false), left = $state(false), inert = $state(false);
  blockFrameNavigation();
  const channel = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('');
  let watch = frameWatch(channel);
  const doc = $derived(pluginPanelDocument(`<script>${loadProbe(channel)}<\/script>${panel.html}`, channel));
  function loaded() {
    const win = frame?.contentWindow;
    if (watch.reloaded(win)) { left = true; return; }
    setTimeout(() => {
      if (win !== frame?.contentWindow) return;
      if (watch.replaced(win)) left = true;
      else if (watch.silent(win)) { inert = true; }
    }, LOAD_GRACE);
  }
  function again() { watch = frameWatch(channel); left = inert = false; }
  onMount(() => {
    let pending = 0, previous = 0, remaining = 128, active = true;
    const on = async ev => {
      if (left) return;
      const source = frame?.contentWindow;
      watch.message(ev, source);
      if (inert && !watch.silent(source)) inert = false;
      const request = panelRequest(ev, source, channel, grants);
      const reply = ev.ports?.[0];
      if (!reply || !request || request.id <= previous || pending >= 8 || remaining < 1) return;
      previous = request.id;
      remaining--;
      pending++;
      let response;
      try {
        response = await post(`/plugins/${enc(plugin.manifest.id)}/ui`, {
          panel: panel.id, revision: plugin.revision, method: request.method, params: request.params
        });
      } catch (e) {
        response = {error: outcomeUnknown(e) ? 'The controller did not answer. The result of the panel request is not known.' : 'The controller refused the panel request.'};
      } finally {
        pending--;
      }
      // A WindowProxy can now point at a different document. Reply only to
      // the request's private port, not to the current frame window.
      if (active) reply.postMessage(response);
      reply.close();
    };
    addEventListener('message', on);
    return () => { active = false; removeEventListener('message', on); };
  });
</script>

{#if left}
  <div class="note warn stack tight" role="status" data-frame-left>
    <p><b>Panel removed.</b> The panel {panel.title} tried to open another address. A plugin panel cannot do this.</p>
    <div><button type="button" class="btn small" onclick={again}>Show the panel again</button></div>
  </div>
{:else}
{#if inert}<p class="note warn slim wrap-any" role="status" data-frame-static>This app does not run plugin panels. To use {panel.title}, open the panel in a browser: <code>{location.origin}</code></p>{/if}
<button type="button" class="btn small" aria-controls={'panel-' + channel} aria-pressed={expanded}
  onclick={() => expanded = !expanded}>{expanded ? 'Reduce' : 'Expand'} {panel.title}</button>
{#key doc}<iframe bind:this={frame} id={'panel-' + channel} class="ia-frame" sandbox={SANDBOX} srcdoc={doc} title={panel.title}
  style:height={expanded ? 'max(300px, calc(100dvh - var(--chrome-h) - var(--foot-h) - 2 * var(--ctl)))' : panel.kind === 'card' ? '160px' : '300px'} referrerpolicy="no-referrer" onload={loaded} data-plugin-frame></iframe>{/key}
{/if}
