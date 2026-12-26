<script>
  // The usage section of the chat details: the output speed and the other recorded values.
  import {ui} from '../lib/store.svelte.js';
  import {outputSpeed, usageTiles} from '../lib/format.js';
  let {usage = null, usageErr = '', usageScope = 'all'} = $props();
  const sp = $derived(outputSpeed(usage));
  const usageNote = $derived(usageScope === 'session' ? 'this session' : 'all sessions');
</script>

<div class="chat-usage">
  <p class="cu-head" data-speed data-state={sp.state} data-source={sp.source} title={usageErr ? usageErr : `${sp.why} Scope: ${usageNote}.`}>
    <span class="sf-k">Usage</span>
    {#if usageErr}<span class="sf-v unk">unavailable</span>
    {:else if sp.state === 'known'}<span class="sf-v">{sp.text}</span> <span>tok/s</span>
    {:else if sp.state === 'loading'}<span class="sf-v unk">loading</span>
    {:else}<span class="sf-v unk">unknown</span> <span>tok/s</span>{/if}
    <span class="sf-scope">{usageNote}</span>
  </p>
  <div class="usage-breakdown">
    <p class="hint xs" class:bad-t={!!usageErr}>{usageErr || sp.why}</p>
    {#if usage && !usageErr}
      <dl>{#each usageTiles(usage).slice(1) as item (item.key)}
        <div><dt>{item.label}</dt><dd>{item.value} {item.unit}</dd></div>
      {/each}</dl>
    {/if}
    <button type="button" class="link small" onclick={() => { ui.view = 'settings'; ui.cc = 'usage'; }} aria-label="Open the detailed usage breakdown in Control Center">Open usage in Control Center</button>
  </div>
</div>
