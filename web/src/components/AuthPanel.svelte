<script>
  // Add a user or update one (POST /api/auth/password {name, role, password}; owner only while sign-in is on). The password is write-only:
  // it is sent once, never read back and cleared from this page as soon as the request finishes.
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import {ui, submit, need} from '../lib/store.svelte.js';
  import {post} from '../lib/api.js';
  import {ROLES, ROLE_HELP, passwordProblem, passwordPayload, authFailure} from '../lib/settings.js';

  let {onsaved = () => {}} = $props();
  let f = $state({name: '', role: 'operator', password: '', confirm: ''}), done = $state(null), err = $state('');
  const uid = Math.random().toString(36).slice(2, 7);
  const problem = $derived(passwordProblem(f));
  const kind = $derived(authFailure(err));
  const denied = $derived(need('POST', '/auth/password'));

  async function save() {
    if (problem || ui.busy || denied) return; err = ''; done = null; const body = passwordPayload(f);
    const ok = await submit(async () => post('/auth/password', body), r => `Password set for ${r.name}.`, body.name);
    f.password = ''; f.confirm = '';
    if (ok) { done = {name: body.name, role: body.role}; f.name = ''; onsaved(); } else err = ui.failure;
  }
</script>

<section class="panel" aria-labelledby="au-h">
  <header><span class="cluster"><h2 id="au-h">Add or update a user</h2><InfoNote topic="passwords"><b>Write-only.</b> A password typed here is sent once to the controller, which stores only a hash. It is never shown again, and this page clears it when the request ends. A name that exists gets the new role and password.</InfoNote></span><span class="badge plain" data-auth-scope>credential change</span></header>
  <div class="body">
    <form class="form narrow" autocomplete="off" onsubmit={e => { e.preventDefault(); save(); }} aria-label="Set a password">
      <label class="field"><span>User name (created if it does not exist)</span><input bind:value={f.name} required autocomplete="off" spellcheck="false" maxlength="120"></label>
      <div class="field"><span id="rl-{uid}">Role</span>
        <div class="seg scroll" role="group" aria-labelledby="rl-{uid}">{#each ROLES as r (r)}<button type="button" aria-pressed={f.role === r} onclick={() => (f.role = r)}>{r}</button>{/each}</div></div>
      <p class="hint xs" data-role-help>{f.role}: {ROLE_HELP[f.role]}.{f.role === 'owner' ? ' An owner can change every credential.' : ''}</p>
      <label class="field"><span>Password (never shown again)</span><input type="password" bind:value={f.password} autocomplete="new-password" spellcheck="false"></label>
      <label class="field"><span>Repeat the password</span><input type="password" bind:value={f.confirm} autocomplete="new-password" spellcheck="false"></label>
      <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!denied}>Set password</button><RoleNeed need={denied} what="Set password" /></div>
      {#if problem && (f.name || f.password || f.confirm)}<p class="hint" data-problem>Not ready: {problem}</p>{/if}
    </form>
    {#if done}<p class="note ok" role="status" data-auth-done>Password set for <b>{done.name}</b> with role <b>{done.role}</b>. The password was not kept in this page.</p>{/if}
    {#if err}
      <p class="note bad" role="alert" data-auth-error data-auth-kind={kind}><b>{kind === 'unauthorised' ? 'Sign-in required.' : kind === 'missing' ? 'This controller has no credential endpoint (HTTP 404).' : 'The controller refused the change.'}</b> {err}</p>
    {/if}
  </div>
</section>
