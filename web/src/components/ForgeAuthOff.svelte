<script>
  // Shown in place of the token editor when controller sign-in is off. Token management needs a signed-in Admin or Owner,
  // so with sign-in off nobody can add a token here. The button opens Control Center, Access, where sign-in is turned on.
  import {ui} from '../lib/store.svelte.js';
  let {what = 'a token for this Entropy project'} = $props();
  const open = () => { ui.view = 'settings'; ui.cc = 'auth'; ui.rail = false; };
</script>

<p class="hint" data-forge-auth-off>Sign-in is off on this controller. Only a signed-in Admin or Owner can add, replace or remove {what}, so token management is not available. Use the controller host sign-in, or turn on sign-in.</p>
<div><button type="button" class="btn small" onclick={open} data-open-access>Open Access settings</button></div>
