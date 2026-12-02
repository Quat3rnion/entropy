<script>
  // Zen mode switch (M7.29). One browser setting (ui.zen, stored with the other view preferences), shown in the chat header, the card
  // Transcript section and the Sessions transcript header. Each place changes the same setting.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  let {note = true} = $props();
</script>

<span class="zen-ctl">
  <button type="button" class="btn small zen-btn" aria-pressed={!!ui.zen} data-zen-toggle onclick={() => (ui.zen = !ui.zen)}>Zen</button>
  {#if note}<InfoNote topic="Zen mode" data-zen-note>Zen shows only the answers. Thinking and tool calls between two answers fold into one line, for example
    <b>Worked · 3 tools · thought 6s</b>. Expand the line to see every step. Approvals and errors stay visible. The setting applies to chat, card and
    session transcripts in this browser.</InfoNote>{/if}
</span>
