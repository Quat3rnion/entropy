<script>
  // Choose an existing user from GET /api/auth/users. Role changes use a
  // separate route and do not send the password fields.
  import {tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import Combo from './Combo.svelte';
  import {ui, submit, need, loadAuth} from '../lib/store.svelte.js';
  import {api, enc, post} from '../lib/api.js';
  import {ROLES, ROLE_HELP, passwordProblem, passwordPayload, authFailure} from '../lib/settings.js';

  let {onsaved = () => {}, users = null, usersErr = ''} = $props();
  let mode = $state('new');
  let f = $state({name: '', role: 'operator', password: '', confirm: ''}), done = $state(null), err = $state('');
  let roleError = $state(false);
  const uid = Math.random().toString(36).slice(2, 7);
  const known = $derived(new Map((users ?? []).map(u => [u.name, u])));
  const userOptions = $derived((users ?? []).map(u => ({value: u.name, label: u.name, sub: u.role})));
  const clash = $derived(mode === 'new' && known.has(f.name.trim()) ? 'A user with this name exists. Choose Existing user to change it.' : '');
  const problem = $derived(mode === 'existing' && !known.has(f.name) ? 'Choose the user.' : clash || passwordProblem(f));
  const mismatch = $derived(!!f.confirm && f.password !== f.confirm);
  const kind = $derived(authFailure(err));
  const denied = $derived(need('POST', '/auth/password'));
  const current = $derived(mode === 'existing' ? known.get(f.name) : null);
  const rolePath = name => `/auth/users/${enc(name)}/role`;
  const roleDenied = $derived(current ? need('PATCH', rolePath(current.name), {signedIn: true}) : '');
  const roleChanged = $derived(!!current && current.role !== f.role);
  const demotion = $derived(roleChanged && ROLES.indexOf(f.role) < ROLES.indexOf(current.role));

  function clearPassword() { f.password = ''; f.confirm = ''; }
  function setMode(next) { mode = next; f.name = ''; f.role = 'operator'; done = null; err = ''; clearPassword(); }
  function pickUser(name) {
    clearPassword(); f.name = name ?? '';
    const u = known.get(f.name); if (u) f.role = u.role;
  }
  // Called from a row of the user list.
  export async function change(name) {
    mode = 'existing'; done = null; err = ''; pickUser(name);
    await tick();
    const section = document.getElementById('au-h');
    section?.scrollIntoView({block: 'start'});
    document.querySelector('[data-auth-role] button[aria-pressed="true"]')?.focus();
  }

  async function save() {
    if (problem || ui.busy || denied) return; err = ''; roleError = false; done = null; const body = passwordPayload(f);
    if (current) { body.name = current.name; body.role = current.role; }
    const ok = await submit(async () => post('/auth/password', body), r => `Password set for ${r.name}.`, body.name);
    clearPassword();
    if (ok) {
      done = {name: body.name, role: body.role, action: 'password'};
      if (mode === 'new') f.name = ''; else f.role = body.role;
      await onsaved();
    } else err = ui.failure;
  }

  async function saveRole() {
    if (!roleChanged || ui.busy || roleDenied) return;
    const {name} = current, role = f.role, self = name === ui.auth.principal?.name;
    err = ''; roleError = true; done = null; clearPassword();
    const ok = await submit(
      () => api(rolePath(name), {method: 'PATCH', body: JSON.stringify({role})}),
      `Role changed for ${name} to ${role}.`,
      name
    );
    if (!ok) { err = ui.failure; return; }
    done = {name, role, action: 'role'};
    if (self) await loadAuth();
    else await onsaved();
  }
</script>

<section class="panel" aria-labelledby="au-h">
  <header><span class="cluster"><h2 id="au-h">Add or change a user</h2><InfoNote topic="passwords"><b>Write-only.</b> A password typed here is sent once to the controller, which stores only a hash. It is never shown again, and this page clears it when the request ends.</InfoNote></span><span class="badge plain" data-auth-scope>credential change</span></header>
  <div class="body">
    <form class="form narrow" autocomplete="off" onsubmit={e => { e.preventDefault(); save(); }} aria-label={mode === 'existing' ? 'Change role or password' : 'Set a password'}>
      <div class="field"><span id="am-{uid}">User</span>
        <div class="seg" role="group" aria-labelledby="am-{uid}" data-auth-mode>
          <button type="button" aria-pressed={mode === 'new'} onclick={() => setMode('new')}>New user</button>
          <button type="button" aria-pressed={mode === 'existing'} onclick={() => setMode('existing')} disabled={!users?.length}>Existing user</button></div></div>
      {#if mode === 'new'}
        <label class="field"><span>User name (new user)</span><input bind:value={f.name} required autocomplete="off" spellcheck="false" maxlength="120" aria-invalid={clash ? 'true' : undefined}></label>
      {:else}
        <Combo label="Existing user" value={f.name} onchange={pickUser} options={userOptions} loading={users === null && !usersErr} error={usersErr}
          empty="The controller listed no users." placeholder="Search users by name" />
        {#if current}<p class="hint xs" data-auth-current>Current role: <b>{current.role}</b>.</p>{/if}
      {/if}
      <div class="field"><span id="rl-{uid}">Role</span>
        <div class="seg scroll" role="group" aria-labelledby="rl-{uid}" data-auth-role>{#each ROLES as r (r)}<button type="button" aria-pressed={f.role === r} onclick={() => (f.role = r)}>{r}</button>{/each}</div></div>
      <p class="hint xs" data-role-help>{f.role}: {ROLE_HELP[f.role]}.{f.role === 'owner' ? ' An owner can change every credential.' : ''}</p>
      {#if mode === 'existing'}
        <p class="hint xs">{demotion ? 'Lowering the role ends the user’s sessions. The password stays the same.' : 'A role change does not require a new password.'}</p>
        <div class="cluster"><button type="button" class="btn" disabled={!roleChanged || ui.busy || !!roleDenied} onclick={saveRole}>Save role</button><RoleNeed need={roleDenied} what="save role" /></div>
        <p class="hint xs">Use Set password to replace the password without saving the selected role. A new password ends the user’s sessions.</p>
      {/if}
      <label class="field"><span>{mode === 'existing' ? 'New password (never shown again)' : 'Password (never shown again)'}</span><input type="password" bind:value={f.password} autocomplete="new-password" spellcheck="false" aria-describedby={problem ? `ap-${uid}` : undefined}></label>
      <label class="field"><span>Repeat the password</span><input type="password" bind:value={f.confirm} autocomplete="new-password" spellcheck="false" aria-invalid={mismatch ? 'true' : undefined} aria-describedby={problem ? `ap-${uid}` : undefined}></label>
      <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!denied}>Set password</button><RoleNeed need={denied} what="Set password" /></div>
      {#if problem && (f.name || f.password || f.confirm)}<p class="hint" class:bad-t={mismatch || !!clash} id="ap-{uid}" data-problem>Not ready: {problem}</p>{/if}
      {#if err}
        <p class="note bad" role="alert" data-auth-error data-auth-kind={kind}><b>{kind === 'unauthorised' ? 'Sign-in required.' : kind === 'missing' && !roleError ? 'This controller has no credential endpoint (HTTP 404).' : 'The controller refused the change.'}</b> {err}</p>
      {/if}
    </form>
    {#if done}<p class="note ok" role="status" data-auth-done>{#if done.action === 'role'}Role changed for <b>{done.name}</b> to <b>{done.role}</b>.{:else}Password set for <b>{done.name}</b> with role <b>{done.role}</b>. The password was not kept in this page.{/if}</p>{/if}
  </div>
</section>
