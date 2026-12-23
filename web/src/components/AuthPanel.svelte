<script>
  // Choose an existing user from GET /api/auth/users. A role change (PATCH /auth/users/{name}/role) and a new password (POST /auth/password)
  // are two forms, so Enter submits only the form it is typed in. The password form keeps the saved role and says which one.
  // The controller decides: it refuses to demote or remove the last owner, and it ends the sessions of a user whose password
  // changes or whose role goes down. The texts below say that before the request, also when the user is you.
  import {tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import Combo from './Combo.svelte';
  import {ui, submit, need, loadAuth} from '../lib/store.svelte.js';
  import {api, enc, post, outcomeUnknown} from '../lib/api.js';
  import {PASSWORD_HINT} from '../lib/auth.js';
  import {ROLES, ROLE_HELP, passwordProblem, passwordPayload, authFailure} from '../lib/settings.js';

  let {onsaved = () => {}, users = null, usersErr = ''} = $props();
  let mode = $state('new');
  let f = $state({name: '', role: 'operator', password: '', confirm: ''}), done = $state(null), err = $state('');
  let roleError = $state(false);
  const uid = Math.random().toString(36).slice(2, 7);
  const known = $derived(new Map((users ?? []).map(u => [u.name, u])));
  const owners = $derived((users ?? []).filter(u => u.role === 'owner').length);
  const userOptions = $derived((users ?? []).map(u => ({value: u.name, label: u.name, sub: u.role})));
  const clash = $derived(mode === 'new' && known.has(f.name.trim()) ? 'A user with this name exists. Choose Existing user to change it.' : '');
  const current = $derived(mode === 'existing' ? known.get(f.name) : null);
  const self = $derived(!!current && current.name === ui.auth.principal?.name);
  // The password form sends the saved role, never the unsaved choice in the role form.
  const pwForm = $derived(current ? {name: current.name, role: current.role, password: f.password, confirm: f.confirm} : f);
  const problem = $derived(mode === 'existing' && !current ? 'Choose the user.' : clash || passwordProblem(pwForm));
  const mismatch = $derived(!!f.confirm && f.password !== f.confirm);
  const kind = $derived(authFailure(err));
  const denied = $derived(need('POST', '/auth/password'));
  const rolePath = name => `/auth/users/${enc(name)}/role`;
  const roleDenied = $derived(current ? need('PATCH', rolePath(current.name), {signedIn: true}) : '');
  const roleChanged = $derived(!!current && current.role !== f.role);
  const demotion = $derived(roleChanged && ROLES.indexOf(f.role) < ROLES.indexOf(current.role));
  // auth.rs check_demotion: the last owner cannot go to a lower role. Do not offer a save the controller refuses.
  const lastOwner = $derived(demotion && current.role === 'owner' && owners <= 1);
  const roleBlocked = $derived(!roleChanged || lastOwner || ui.busy || !!roleDenied);

  function clearPassword() { f.password = ''; f.confirm = ''; }
  function setMode(next) { mode = next; f.name = ''; f.role = 'operator'; done = null; err = ''; clearPassword(); }
  function pickUser(name) {
    clearPassword(); err = ''; f.name = name ?? '';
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
    if (problem || ui.busy || denied) return; err = ''; roleError = false; done = null;
    const body = passwordPayload(pwForm), mine = self;
    // The precondition names the form to the controller: an existing save must not touch a user
    // whose role moved or that was deleted, and a new save must not overwrite an existing user.
    body.precondition = current ? 'role-unchanged' : 'absent';
    // The listed name is exact: a trimmed variant names a different user (' bo ' is not 'bo').
    if (current) body.name = current.name;
    const ok = await submit(async () => post('/auth/password', body), r => `Password set for ${r.name}.${mine ? ' Your session ended; sign in again.' : ''}`, body.name);
    clearPassword();
    if (!ok) { err = ui.failure; await readAgain(mine); return; }
    done = {name: body.name, role: body.role, action: 'password', self: mine};
    if (mode === 'new') f.name = '';
    // A new password ends every session of that user, so your own page is signed out.
    if (mine) await loadAuth(); else await onsaved();
  }

  // No answer came: show the users (and this session) as the controller has them now.
  async function readAgain(mine) { if (outcomeUnknown(err)) await (mine ? loadAuth() : onsaved()); }

  async function saveRole() {
    if (roleBlocked) return;
    const {name} = current, role = f.role, mine = self, lower = demotion;
    err = ''; roleError = true; done = null; clearPassword();
    const ok = await submit(
      () => api(rolePath(name), {method: 'PATCH', body: JSON.stringify({role})}),
      `Role changed for ${name} to ${role}.${mine && lower ? ' Your session ended; sign in again.' : ''}`,
      name
    );
    if (!ok) { err = ui.failure; await readAgain(mine); return; }
    done = {name, role, action: 'role', self: mine && lower};
    if (mine) await loadAuth();
    else await onsaved();
  }
</script>

{#snippet roles()}
  <div class="field"><span id="rl-{uid}">{mode === 'existing' ? 'New role' : 'Role'}</span>
    <div class="seg scroll" role="group" aria-labelledby="rl-{uid}" data-auth-role>{#each ROLES as r (r)}<button type="button" aria-pressed={f.role === r} onclick={() => (f.role = r)}>{r}</button>{/each}</div></div>
  <p class="hint xs" data-role-help>{f.role}: {ROLE_HELP[f.role]}.{f.role === 'owner' ? ' An owner can change every credential.' : ''}</p>
{/snippet}

{#snippet passwords(label)}
  <div class="stack tight"><label class="field"><span>{label}</span><input type="password" bind:value={f.password} autocomplete="new-password" spellcheck="false" aria-describedby="ap-min-{uid}{problem ? ` ap-${uid}` : ''}"></label>
    <p class="hint xs" id="ap-min-{uid}" data-password-hint>{PASSWORD_HINT}</p></div>
  <label class="field"><span>Repeat the password</span><input type="password" bind:value={f.confirm} autocomplete="new-password" spellcheck="false" aria-invalid={mismatch ? 'true' : undefined} aria-describedby={problem ? `ap-${uid}` : undefined}></label>
{/snippet}

{#snippet notReady()}
  {#if problem && (f.name || f.password || f.confirm)}<p class="hint" class:bad-t={mismatch || !!clash} id="ap-{uid}" data-problem>Not ready: {problem}</p>{/if}
{/snippet}

<section class="panel" aria-labelledby="au-h">
  <header><span class="cluster"><h2 id="au-h">Add or change a user</h2><InfoNote topic="passwords"><b>Write-only.</b> A password typed here is sent once to the controller, which stores only a hash. It is never shown again, and this page clears it when the request ends.</InfoNote></span><span class="badge plain" data-auth-scope>credential change</span></header>
  <div class="body stack">
    <div class="field"><span id="am-{uid}">User</span>
      <div class="seg" role="group" aria-labelledby="am-{uid}" data-auth-mode>
        <button type="button" aria-pressed={mode === 'new'} onclick={() => setMode('new')}>New user</button>
        <button type="button" aria-pressed={mode === 'existing'} onclick={() => setMode('existing')} disabled={!users?.length}>Existing user</button></div></div>

    {#if mode === 'new'}
      <form class="form narrow" autocomplete="off" onsubmit={e => { e.preventDefault(); save(); }} aria-label="Set a password">
        <label class="field"><span>User name (new user)</span><input bind:value={f.name} required autocomplete="off" spellcheck="false" maxlength="120" aria-invalid={clash ? 'true' : undefined}></label>
        {@render roles()}
        {@render passwords('Password (never shown again)')}
        <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!denied}>Set password</button><RoleNeed need={denied} what="Set password" /></div>
        {@render notReady()}
      </form>
    {:else}
      <div class="form narrow">
        <Combo label="Existing user" value={f.name} onchange={pickUser} options={userOptions} loading={users === null && !usersErr} error={usersErr}
          empty="The controller listed no users." placeholder="Search users by name" />
        {#if current}<p class="hint xs" data-auth-current>Current role: <b>{current.role}</b>.{#if self}{' '}This is you.{/if}</p>{/if}
      </div>
      {#if current}
        <form class="form narrow au-op" autocomplete="off" onsubmit={e => { e.preventDefault(); saveRole(); }} aria-labelledby="au-role-{uid}" data-auth-op="role">
          <h3 id="au-role-{uid}" class="wrap-any">Change the role of {current.name}</h3>
          {@render roles()}
          {#if lastOwner}
            <p class="note warn" role="status" data-last-owner><b>{current.name} is the last owner.</b> The controller keeps one owner. Give another user the owner role first.</p>
          {:else if demotion}
            <p class="hint xs" data-role-effect>{self ? 'Lowering your own role ends your session on every device. You then sign in again with the lower role.' : `Lowering the role ends the sessions of ${current.name}. The password stays the same.`}</p>
          {:else}
            <p class="hint xs" data-role-effect>A role change keeps the password{roleChanged ? ' and the current sessions' : ''}.</p>
          {/if}
          <div class="cluster"><button class="btn" disabled={roleBlocked}>Save role</button><RoleNeed need={roleDenied} what="save role" /></div>
        </form>
        <form class="form narrow au-op" autocomplete="off" onsubmit={e => { e.preventDefault(); save(); }} aria-labelledby="au-pw-{uid}" data-auth-op="password">
          <h3 id="au-pw-{uid}" class="wrap-any">Set a new password for {current.name}</h3>
          <p class="hint xs" data-auth-effective>The role stays {current.role}{roleChanged ? `; the unsaved ${f.role} choice above is not sent` : ''}.</p>
          {@render passwords('New password (never shown again)')}
          {#if self}<p class="note warn" data-self-password><b>This is your own password.</b> Setting it ends your session on every device. You then sign in again with the new password.</p>
          {:else}<p class="hint xs">A new password ends the sessions of {current.name}.</p>{/if}
          <div class="cluster"><button class="btn primary" disabled={ui.busy || !!problem || !!denied}>Set password</button><RoleNeed need={denied} what="Set password" /></div>
          {@render notReady()}
        </form>
      {/if}
    {/if}
    {#if err}
      <p class="note {kind === 'unknown' ? 'warn' : 'bad'}" role="alert" data-auth-error data-auth-kind={kind}><b>{kind === 'unknown' ? 'Result not known.' : kind === 'unauthorised' ? 'Sign-in required.' : kind === 'missing' && !roleError ? 'This controller has no credential endpoint (HTTP 404).' : 'The controller refused the change.'}</b> {err}</p>
    {/if}
    {#if done}<p class="note ok" role="status" data-auth-done>{#if done.action === 'role'}Role changed for <b>{done.name}</b> to <b>{done.role}</b>.{:else}Password set for <b>{done.name}</b> with role <b>{done.role}</b>. The password was not kept in this page.{/if}{#if done.self}{' '}Your session ended; sign in again.{/if}</p>{/if}
  </div>
</section>

<style>
  .au-op { padding-top: var(--s-3); border-top: 1px solid var(--line-soft); }
  .au-op h3 { margin: 0; }
</style>
