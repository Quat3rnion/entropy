<script>
  // Chat density switch (M7.37). One browser setting (ui.chatDensity, stored with the other view preferences), shown beside Zen in the chat
  // header, the card Transcript section and the Sessions transcript header. Pressed means Compact (IRC style lines); not pressed is Comfy.
  import {ui} from '../lib/store.svelte.js';
  import {otherChatDensity} from '../lib/chatline.js';
  const on = $derived(ui.chatDensity === 'compact');
</script>

<button type="button" class="btn small zen-btn dens-btn" aria-pressed={on} data-chat-density-toggle title="Chat density: {on ? 'Compact (one line per message)' : 'Comfy'}. Press for {on ? 'Comfy' : 'Compact'}."
  onclick={() => (ui.chatDensity = otherChatDensity(ui.chatDensity))}>Compact</button>
