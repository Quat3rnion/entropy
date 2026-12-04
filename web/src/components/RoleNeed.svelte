<script>
  // Why an action is disabled for the signed-in role (M7.30). Put it directly after the disabled control. It renders nothing when the role
  // is enough or sign-in is off. The controller still decides: a 403 that reaches a component shows its message inline.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  let {need = '', what = 'this action'} = $props();
</script>

{#if need}<span class="role-need" data-role-need={need}><InfoNote topic="why {what} is disabled">{#if need === 'unknown'}The controller did not report access for this action.{:else}Needs the {need} role.{/if} You are signed in as <b>{ui.auth.principal?.name}</b> with the {ui.auth.principal?.role} role. An owner can change roles in Control Center, Access.</InfoNote></span>{/if}
