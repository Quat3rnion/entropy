<script>
  // The head of one message in Compact chat density (M7.37): `HH:MM nick>` in fixed-width columns. The time is a <time> element (screen
  // readers hear it, also when it is hidden below 420px or in Zen); the nick is the role or agent name, tinted per role or agent, with an
  // ellipsis when it is too long (the full name is in the title). The marker is decoration only.
  import {lineHead} from '../lib/chatline.js';
  let {role, name = '', at = '', extra = '', zen = false} = $props();
  const h = $derived(lineHead({role, name, at, extra}));
</script>

<span class="cl-h" data-line-head title={h.title}>
  {#if h.time}<time class="cl-time" class:cl-zen={zen} datetime={h.datetime}>{h.time}</time>{:else}<span class="cl-time" aria-hidden="true"></span>{/if}
  <span class="cl-nick" data-nick-tone={h.tone} data-nick={h.nick}><span class="cl-name">{h.nick}</span><span class="cl-mark" aria-hidden="true">{h.marker}</span></span>
  {#if extra}<span class="sr">{extra}</span>{/if}
</span>
