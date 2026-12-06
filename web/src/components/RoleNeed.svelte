<script>
  // Why an action is disabled for the signed-in role (M7.30). Put it directly after the disabled control. It renders nothing when the role
  // is enough or sign-in is off. The controller still decides: a 403 that reaches a component shows its message inline.
  // need = 'sign-in' (from blockOf): the route needs a session even while sign-in is off. Then `role` names the role the controller wants.
  import InfoNote from './InfoNote.svelte';
  import {ui} from '../lib/store.svelte.js';
  let {need = '', what = 'this action', role = ''} = $props();
  const article = r => (/^[aeiou]/i.test(r) ? 'an' : 'a');
  const Role = $derived(role ? role[0].toUpperCase() + role.slice(1) : '');
  function openAccess() { ui.view = 'settings'; ui.cc = 'auth'; }
</script>

{#if need === 'sign-in'}<span class="role-need sign-in-need" data-role-need="sign-in">
    <span class="hint">{Role ? `Sign in as ${article(Role)} ${Role} or higher for ${what}.` : `Sign in for ${what}.`}</span>
    {#if !(ui.view === 'settings' && ui.cc === 'auth')}<button type="button" class="btn small ghost" onclick={openAccess} data-open-access>Open Access</button>{/if}
  </span>
{:else if need}<span class="role-need" data-role-need={need}><InfoNote topic="why {what} is disabled">{#if need === 'unknown'}The controller did not report access for this action.{:else}Needs the {need} role.{/if} You are signed in as <b>{ui.auth.principal?.name}</b> with the {ui.auth.principal?.role} role. An owner can change roles in Control Center, Access.</InfoNote></span>{/if}

<style>
  .sign-in-need { display: inline-flex; flex-wrap: wrap; align-items: center; gap: var(--s-2); }
  .sign-in-need .hint { margin: 0; }
</style>
