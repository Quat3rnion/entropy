<script>
  // Where SSH credentials come from. There is deliberately no credential field anywhere.
  let {short = false} = $props();
</script>

{#if short}
  <p class="note info" role="note"><b>SSH credentials stay on the host.</b> Git runs on the controller host. Its SSH agent and <code>~/.ssh/config</code> decide access. This page has no credential field.</p>
{:else}
  <p class="note info" role="note"><b>SSH credentials stay on the host.</b> Cloning runs Git on the controller host as the controller's user. Keys, the SSH agent and <code>~/.ssh/config</code> there decide access. This page has no password or key field and sends no credential. Only <code>git@host:path</code> and <code>ssh://host/path</code> are accepted, without a password.</p>
{/if}
