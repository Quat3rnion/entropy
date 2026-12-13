<script>
  import {onMount} from 'svelte';
  import {enc, post} from '../lib/api.js';
  import {SANDBOX} from '../lib/interactions.js';
  import {panelRequest, pluginPanelDocument} from '../lib/plugin-panels.js';

  let {plugin, panel, grants} = $props();
  let frame = $state();
  let expanded = $state(false);
  const channel = Array.from(crypto.getRandomValues(new Uint8Array(16)), n => n.toString(16).padStart(2, '0')).join('');
  const doc = $derived(pluginPanelDocument(panel.html, channel));
  onMount(() => {
    let pending = 0, previous = 0, remaining = 128, active = true;
    const on = async ev => {
      const source = frame?.contentWindow;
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
      } catch {
        response = {error: 'The controller refused the panel request.'};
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

<button type="button" class="btn small" aria-controls={'panel-' + channel} aria-pressed={expanded}
  onclick={() => expanded = !expanded}>{expanded ? 'Reduce' : 'Expand'} {panel.title}</button>
<iframe bind:this={frame} id={'panel-' + channel} class="ia-frame" sandbox={SANDBOX} srcdoc={doc} title={panel.title}
  style:height={expanded ? 'max(300px, calc(100dvh - var(--chrome-h) - var(--foot-h) - 2 * var(--ctl)))' : panel.kind === 'card' ? '160px' : '300px'} referrerpolicy="no-referrer" data-plugin-frame></iframe>
