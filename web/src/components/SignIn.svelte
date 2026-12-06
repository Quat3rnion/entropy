<script>
  // Sign-in screen (M7.30). It replaces the app while sign-in is on and nobody is signed in. The view and project stay in the address and
  // in the store, so after sign-in the operator is back where the session ended. With ENTROPY_REQUIRE_AUTH on and no user yet, it creates
  // the first owner instead (POST /api/auth/setup is open only while no user exists).
  import {onMount, tick} from 'svelte';
  import InfoNote from './InfoNote.svelte';
  import {ui, signIn, setupOwner} from '../lib/store.svelte.js';
  import {signInProblem, setupProblem} from '../lib/auth.js';
  import {viewLabel} from '../lib/nav.js';

  const setup = $derived(!ui.auth.has_users);
  let f = $state({name: '', password: '', confirm: ''}), err = $state(''), busy = $state(false), nameEl = $state();
  const problem = $derived(setup ? setupProblem(f) : signInProblem(f));
  // SH-15: the hint says why the button is disabled; the fields and the button point to it.
  const showProblem = $derived(!!problem && !!(f.name || f.password || f.confirm));
  const hintId = $derived(showProblem ? 'si-problem' : undefined);

  async function go(e) {
    e.preventDefault();
    if (problem || busy) return;
    busy = true; err = '';
    try { await (setup ? setupOwner(f) : signIn(f)); }
    catch (x) { err = x.status === 401 ? 'The name or the password is wrong.' : x.message; f.password = ''; f.confirm = ''; await tick(); document.getElementById('si-pass')?.focus(); }
    finally { busy = false; }
  }
  onMount(() => nameEl?.focus());
</script>

<main class="signin" id="main" data-signin>
  <section class="panel si-card" aria-labelledby="si-h">
    <header>
      <span class="brand">
        <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true" focusable="false"><rect x="1" y="1" width="20" height="20" rx="5" fill="var(--accent-soft)" stroke="var(--accent)" stroke-width="1.4"/><rect x="5" y="5" width="12" height="2.6" rx="1.3" fill="var(--accent)"/><rect x="5" y="9.7" width="8" height="2.6" rx="1.3" fill="var(--accent)" opacity=".8"/><rect x="5" y="14.4" width="4" height="2.6" rx="1.3" fill="var(--accent)" opacity=".55"/></svg>
        Entropy
      </span>
      {#if ui.auth.env_forced}<span class="badge plain" data-env-forced>ENTROPY_REQUIRE_AUTH</span>{/if}
    </header>
    <div class="body">
      <span class="cluster si-title"><h1 id="si-h">{setup ? 'Create the first owner' : 'Sign in'}</h1>
        <InfoNote topic="sign-in">{#if setup}The host starts the controller with <code>ENTROPY_REQUIRE_AUTH</code> on, and no user exists yet. The first user is an owner. An owner adds the other users in Control Center, Access.{:else}Sign-in is on for this controller{ui.auth.env_forced ? ': the host sets ENTROPY_REQUIRE_AUTH' : ': an owner turned it on'}. Your role decides what you can change. The session is a cookie that this page cannot read.{/if}</InfoNote></span>
      {#if ui.auth.expired}<p class="note warn" role="status" data-expired>Your session ended. Sign in again to go back to {viewLabel(ui.view)}.</p>{/if}
      <form class="form" onsubmit={go} aria-labelledby="si-h" novalidate>
        <label class="field"><span>{setup ? 'Owner name' : 'User name'}</span><input id="si-name" aria-describedby={hintId} bind:this={nameEl} bind:value={f.name} autocomplete="username" spellcheck="false" autocapitalize="off" maxlength="120" required></label>
        <label class="field"><span>Password</span><input id="si-pass" aria-describedby={hintId} type="password" bind:value={f.password} autocomplete={setup ? 'new-password' : 'current-password'} required></label>
        {#if setup}<label class="field"><span>Repeat the password</span><input type="password" aria-describedby={hintId} bind:value={f.confirm} autocomplete="new-password" required></label>{/if}
        {#if showProblem}<p class="hint bad-t" id="si-problem" role="status" data-problem>{problem}</p>{/if}
        {#if err}<p class="note bad" role="alert" data-signin-error>{err}</p>{/if}
        <button class="btn primary si-go" aria-describedby={hintId} disabled={busy || !!problem} aria-busy={busy}>{busy ? (setup ? 'Creating…' : 'Signing in…') : setup ? 'Create owner and sign in' : 'Sign in'}</button>
      </form>
    </div>
  </section>
</main>
