<script>
  // Control Center, Access (M7.30). What the operator sees depends on GET /api/auth/state:
  //   no user yet           -> create the first owner (POST /api/auth/setup), which also signs in;
  //   users, nobody signed in, sign-in off -> a sign-in form, so an owner can manage access;
  //   signed in             -> the account (name, role, Sign out);
  //   owner                 -> the sign-in switch, the user list, and the form for role and password changes.
  // The controller decides every change; its errors (409 and others) show inline, unchanged. No password is ever read back.
  import {onMount} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import AuthPanel from './AuthPanel.svelte';
  import {ui, loadAuth, signIn, setupOwner, signOut, setSignInRequired, submit} from '../lib/store.svelte.js';
  import {api, del, enc} from '../lib/api.js';
  import {setupProblem, signInProblem, signInFailure, PASSWORD_HINT, ROLE_ORDER} from '../lib/auth.js';

  const a = $derived(ui.auth);
  const me = $derived(a.principal);
  const owner = $derived(me?.role === 'owner');
  let f = $state({name: '', password: '', confirm: ''}), formErr = $state(''), formBusy = $state(false);
  const setup = $derived(!a.has_users);
  const problem = $derived(setup ? setupProblem(f) : signInProblem(f));
  // CC-12: a mismatch shows only after the user types the confirmation.
  const mismatch = $derived(setup && !!f.confirm && f.password !== f.confirm);
  let authPanel = $state();
  let users = $state(null), usersErr = $state(''), rowErr = $state({}), switchErr = $state(''), outErr = $state('');

  async function loadUsers() {
    if (!owner) { users = null; return; }
    try { const list = await api('/auth/users'); users = Array.isArray(list) ? [...list].sort((x, y) => ROLE_ORDER.indexOf(y.role) - ROLE_ORDER.indexOf(x.role) || String(x.name).localeCompare(String(y.name))) : []; usersErr = ''; }
    catch (e) { usersErr = e.message; }
  }
  $effect(() => { if (owner) loadUsers(); });
  onMount(() => { loadAuth(); });

  async function go(e) {
    e.preventDefault();
    if (problem || formBusy) return;
    formBusy = true; formErr = '';
    try { await (setup ? setupOwner(f) : signIn(f)); f = {name: '', password: '', confirm: ''}; }
    catch (x) { const r = signInFailure(x); formErr = r.text; if (!r.busy) { f.password = ''; f.confirm = ''; } }
    finally { formBusy = false; }
  }
  async function flip(on) {
    switchErr = '';
    const ok = await submit(() => setSignInRequired(on), on ? 'Sign-in is on. Everyone needs to sign in now.' : 'Sign-in is off.', 'sign-in');
    if (!ok) switchErr = ui.failure;
  }
  // auth.rs remove_principal: the last owner cannot be removed. Removing yourself ends your session.
  const owners = $derived((users ?? []).filter(u => u.role === 'owner').length);
  const lastOwner = u => u.role === 'owner' && owners <= 1;
  async function remove(u) {
    if (lastOwner(u)) return;
    const mine = u.name === me?.name;
    rowErr = {...rowErr, [u.name]: ''};
    const ok = await submit(() => del(`/auth/users/${enc(u.name)}`), mine ? `Removed ${u.name}. Your session ended.` : `Removed ${u.name}.`, u.name);
    if (!ok) { rowErr = {...rowErr, [u.name]: ui.failure}; return; }
    if (mine) { await loadAuth(); return; }
    await loadUsers(); document.getElementById('ac-users-h')?.focus();
  }
  async function out() { outErr = ''; try { await signOut(); } catch (e) { outErr = e.message; } }
</script>

<div class="stack" data-access>
  <section class="panel" aria-labelledby="ac-h">
    <header><span class="cluster"><h2 id="ac-h">Sign-in</h2><InfoNote topic="panel sign-in">When sign-in is on, everyone who opens this panel needs to sign in, and each user's role decides what they can change: a <b>viewer</b> reads, an <b>operator</b> works with cards, chat, runs, approvals and the queue, an <b>admin</b> also changes configuration, and an <b>owner</b> also manages users and this switch. The CLI and other clients send <code>Authorization: Bearer &lt;token&gt;</code> with the token from <code>POST /api/auth/login</code>. The host can force sign-in on with <code>ENTROPY_REQUIRE_AUTH</code>.</InfoNote></span>
      <span class="badges">
        <span class="badge" data-tone={a.required ? 'ok' : 'unknown'} data-signin-state={a.required ? 'on' : 'off'}><span class="shape" aria-hidden="true"></span>{a.status === 'loading' ? 'checking' : a.required ? 'sign-in on' : 'sign-in off'}</span>
        {#if a.env_forced}<span class="badge plain" data-env-forced>forced by ENTROPY_REQUIRE_AUTH</span>{/if}
      </span></header>
    <div class="body">
      {#if a.error}
        {#if a.absent}<p class="note warn" role="status">This controller has no panel sign-in (GET /api/auth/state answered 404). Update the controller to manage access here.</p>
        {:else}<p class="note bad" role="alert">GET /api/auth/state failed: {a.error} <button class="btn small" onclick={loadAuth}>Retry</button></p>{/if}
      {/if}

      {#if a.status === 'ready' && !a.absent && !me}
        {#if setup}
          <p data-setup-intro><b>No user exists yet.</b> Create the first owner. You are then signed in as that owner, and you can turn sign-in on.</p>
        {:else}
          <p data-signin-intro>{a.required ? 'Sign in to manage access.' : 'Sign-in is off, so roles are not enforced. An owner signs in here to change who has access.'}</p>
        {/if}
        <form class="form narrow" onsubmit={go} aria-label={setup ? 'Create the first owner' : 'Sign in'} data-access-form={setup ? 'setup' : 'signin'}>
          <label class="field"><span>{setup ? 'Owner name' : 'User name'}</span><input bind:value={f.name} autocomplete="username" spellcheck="false" autocapitalize="off" maxlength="120"></label>
          <div class="stack tight"><label class="field"><span>Password</span><input type="password" bind:value={f.password} autocomplete={setup ? 'new-password' : 'current-password'} aria-describedby={[setup && 'ac-min', problem && 'ac-problem'].filter(Boolean).join(' ') || undefined}></label>
            {#if setup}<p class="hint xs" id="ac-min" data-password-hint>{PASSWORD_HINT}</p>{/if}</div>
          {#if setup}<label class="field"><span>Repeat the password</span><input type="password" bind:value={f.confirm} autocomplete="new-password" aria-describedby={problem ? 'ac-problem' : undefined} aria-invalid={mismatch ? 'true' : undefined}></label>{/if}
          {#if problem && (f.name || f.password || f.confirm)}<p class="hint" class:bad-t={mismatch} id="ac-problem" data-problem>{problem}</p>{/if}
          {#if formErr}<p class="note bad" role="alert" data-access-error>{formErr}</p>{/if}
          <div class="cluster"><button class="btn primary" disabled={formBusy || !!problem}>{setup ? 'Create owner and sign in' : 'Sign in'}</button></div>
        </form>
      {/if}

      {#if me}
        <dl class="kv" data-account>
          <dt>Signed in as</dt><dd><b class="wrap-any" data-account-name>{me.name}</b> <span class="badge plain" data-account-role>{me.role}</span></dd>
          <dt>Session</dt><dd>A cookie that this page cannot read. Sign out ends it on the controller.</dd>
        </dl>
        <div class="cluster"><button class="btn" onclick={out} data-access-signout>Sign out</button></div>
        {#if outErr}<p class="note bad" role="alert">{outErr}</p>{/if}
      {/if}

      {#if owner}
        <div class="ac-switch" data-signin-switch>
          <p class="grow"><b>Sign-in is {a.required ? 'on' : 'off'}.</b> {a.required ? 'Everyone needs to sign in, and roles are enforced.' : 'Anyone who can reach the controller can use this panel.'}</p>
          <span class="cluster">
            {#if a.required}
              <ConfirmButton small label="Turn sign-in off" confirmLabel="Confirm: anyone can use the panel" disabled={ui.busy || a.env_forced} onconfirm={() => flip(false)} />
            {:else}
              <ConfirmButton small danger={false} label="Turn sign-in on" confirmLabel="Confirm: everyone must sign in" disabled={ui.busy} onconfirm={() => flip(true)} />
            {/if}
            {#if a.env_forced}<InfoNote topic="why sign-in cannot be turned off">The host starts the controller with <code>ENTROPY_REQUIRE_AUTH</code> on. Sign-in stays on until the host removes that setting and restarts the controller.</InfoNote>
            {:else if !a.required}<InfoNote topic="turning sign-in on">After this, everyone needs to sign in to use the panel, and the CLI needs to send <code>Authorization: Bearer &lt;token&gt;</code>. You stay signed in as {me.name}.</InfoNote>{/if}
          </span>
        </div>
        {#if switchErr}<p class="note bad" role="alert" data-switch-error>{switchErr}</p>{/if}
      {/if}
    </div>
  </section>

  {#if owner}
    <section class="panel" aria-labelledby="ac-users-h">
      <header><h2 id="ac-users-h" tabindex="-1">Users {#if users}<span class="count">{users.length}</span>{/if}</h2><button class="btn small" onclick={loadUsers}>Refresh</button></header>
      <div class="body">
        {#if usersErr}<p class="note bad" role="alert">GET /api/auth/users failed: {usersErr} <button class="btn small" onclick={loadUsers}>Retry</button></p>
        {:else if !users}<p class="hint" role="status">Loading users…</p>
        {:else if !users.length}<div class="empty left"><h3>No users</h3><p>The controller listed no users.</p></div>
        {:else}
          <ul class="plain stack tight ac-users">
            {#each users as u, i (u.name)}
              {@const mine = u.name === me.name}
              <li class="item-card" data-user={u.name}>
                <div class="between"><b class="wrap-any">{u.name}{#if mine}{' '}<span class="faint">(you)</span>{/if}</b><span class="badge plain" data-user-role>{u.role}</span></div>
                <div class="cluster row-acts"><button type="button" class="btn small" disabled={ui.busy} onclick={() => authPanel?.change(u.name)} aria-label="Change the role or password of {u.name}" data-user-change>Change role or password</button>
                  {#if lastOwner(u)}<button type="button" class="btn small" disabled aria-describedby="ac-last-{i}">Remove</button>
                  {:else}<ConfirmButton small label={mine ? 'Remove yourself' : 'Remove'} confirmLabel={mine ? 'Confirm: remove yourself and sign out' : `Confirm remove ${u.name}`} disabled={ui.busy} onconfirm={() => remove(u)} />{/if}</div>
                {#if lastOwner(u)}<p class="hint xs" id="ac-last-{i}" data-last-owner>The last owner cannot be removed. Give another user the owner role first.</p>
                {:else if mine}<p class="hint xs" data-self-remove>Removing yourself ends your session on every device. You cannot sign in again as {u.name}.</p>{/if}
                {#if rowErr[u.name]}<p class="note bad" role="alert" data-row-error>{rowErr[u.name]}</p>{/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </section>
    <AuthPanel bind:this={authPanel} onsaved={loadUsers} {users} {usersErr} />
  {/if}
</div>
