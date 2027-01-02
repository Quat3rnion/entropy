<script>
  import {allowDiscard, registerDraft} from '../lib/unsaved.js';
  import {onMount} from 'svelte';
  import EditConflict from './EditConflict.svelte';
  import {conflictRows, saveOver} from '../lib/editConflict.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import InfoNote from './InfoNote.svelte';
  import MessagingCredentials from './MessagingCredentials.svelte';
  import RoleNeed from './RoleNeed.svelte';
  import Tabs from './Tabs.svelte';
  import {api, del, enc, post, put} from '../lib/api.js';
  import {need, projectRows, submit, ui} from '../lib/store.svelte.js';
  import {redactText} from '../lib/format.js';
  import {PLATFORMS, PREFERENCES, STATES, pairCommand, userForm, userOptions, userSettings} from '../lib/messagingGateway.js';

  let rows = $state(null), error = $state(''), absent = $state(false), stale = $state(''), serial = 0, reading = false;
  let tab = $state(''), project = $state(''), role = $state('viewer'), recipient = $state('');
  // bases holds the stored settings that each draft started from.
  let drafts = $state({}), bases = {}, conflicts = $state({}), pair = $state(null), actionError = $state(null);
  // A pairing command, unsaved user drafts and the test recipient belong to one account and its access.
  function forget() { pair = null; drafts = {}; recipient = ''; actionError = null; }
  const msgDraft = {scope: 'view', label: 'messaging user settings', dirty: () => Object.keys(drafts).length > 0, discard: () => { drafts = {}; }};
  onMount(() => registerDraft(msgDraft));
  // SettingsView remounts the whole panel when the account or its access changes.
  let accessGeneration = 0;
  const restriction = $derived(need('GET', '/messaging'));
  const active = $derived(rows?.find(row => row.platform === tab));
  const path = $derived(`/messaging/${enc(tab)}`);
  const projects = $derived.by(() => {
    const list = projectRows();
    return list.source === 'controller' ? list.rows.map(row => ({value: row.id, label: redactText(row.name)})) : [];
  });
  const disabled = $derived(!!restriction || ui.busy);
  const targets = $derived(userOptions(active?.paired_users ?? []).map(option => ({...option, label: redactText(option.label)})));

  onMount(() => {
    if (!restriction) load();
    // 3.09: a hidden tab does not poll. When the tab is visible again, one read brings the rows up to date at once.
    const poll = () => { if (!document.hidden && !restriction && !ui.busy && !reading) load(); };
    const timer = setInterval(poll, 5000);
    const shown = () => { if (!document.hidden) poll(); };
    document.addEventListener('visibilitychange', shown);
    return () => { serial++; accessGeneration++; clearInterval(timer); document.removeEventListener('visibilitychange', shown); };
  });
  function select(value) {
    if (value !== tab && !allowDiscard(msgDraft)) return;
    tab = value; pair = null; actionError = null; recipient = ''; role = 'viewer'; drafts = {};
    project = rows?.find(row => row.platform === value)?.config?.project_id ?? '';
  }
  async function load() {
    const token = ++serial;
    reading = true;
    try {
      const snapshot = await api('/messaging');
      if (token !== serial) return;
      rows = snapshot.platforms;
      error = ''; absent = false; stale = '';
      if (!rows.some(row => row.platform === tab)) select(rows[0]?.platform ?? '');
      return true;
    } catch (e) {
      if (token !== serial) return false;
      // A refused or expired session, or a missing gateway, replaces the panel and drops what belongs to the account.
      // Any other failure (a 5xx, a timeout, no connection) keeps the shown rows and open editors, marked as possibly out of date.
      if (rows && ![401, 403, 404].includes(e.status)) { stale = 'Could not refresh messaging settings. The values below can be out of date.'; return false; }
      if ([401, 403, 404].includes(e.status)) { accessGeneration++; forget(); rows = null; }
      error = 'Could not read messaging settings.'; absent = e.status === 404; stale = '';
      return false;
    } finally {
      if (token === serial) reading = false;
    }
  }
  async function write(fn, message, target = 'platform', refresh = true) {
    const platform = tab;
    actionError = null;
    const ok = await submit(fn, message, PLATFORMS[platform]);
    if (tab !== platform) return;
    if (!ok) { if (ui.failure) actionError = {target, text: ui.failure}; }
    else if (refresh) await load();
  }
  const USER_LABELS = {role: 'Account role', allowed: 'Allow this account', ...PREFERENCES};
  function edit(user, change) {
    if (!drafts[user.id]) { bases[user.id] = userSettings(user); conflicts[user.id] = null; }
    const next = {...(drafts[user.id] ?? userSettings(user)), ...change};
    if (JSON.stringify(userForm(next)) === JSON.stringify(userForm(bases[user.id]))) {
      const rest = {...drafts}; delete rest[user.id]; drafts = rest;
    } else drafts[user.id] = next;
  }
  async function saveUser(user) {
    const settings = $state.snapshot(drafts[user.id]), platform = tab, url = `${path}/users/${enc(user.id)}`;
    await write(async () => {
      try {
        await saveOver({what: 'paired user', form: userForm(settings), original: userForm($state.snapshot(bases[user.id])), write: () => put(url, settings), read: async () => {
          const row = (await api('/messaging')).platforms.find(p => p.platform === platform)?.paired_users.find(u => u.id === user.id);
          return row ? {form: userForm(userSettings(row)), row} : null;
        }});
      } catch (e) {
        if (e.newer) {
          const {role, allowed, ...preferences} = e.newer.form;
          bases[user.id] = userSettings(e.newer.row); drafts[user.id] = {role, allowed, preferences}; conflicts[user.id] = conflictRows(e.newer.changes, USER_LABELS);
        }
        throw e;
      }
      delete drafts[user.id]; conflicts[user.id] = null;
    },
      'Paired user settings saved.', user.id);
  }
</script>

<section class="panel" aria-labelledby="messaging-title" data-messaging>
  <header><span class="cluster"><h2 id="messaging-title">Messaging</h2>
    <InfoNote topic="messaging">A platform connects to one project. Messages and answers come from private, paired accounts on the allowlist.</InfoNote>
  </span>{#if !restriction}<button class="btn small" disabled={ui.busy} onclick={load}>Refresh</button>{/if}</header>
  <div class="body stack">
    {#if restriction === 'unknown'}
      <p class="note warn" role="status">This controller did not report access to messaging.</p>
    {:else if restriction}
      <p class="note info" role="status">Messaging needs the {restriction} role.<RoleNeed need={restriction} what="Manage messaging" /></p>
    {:else if error}
      <p class="note {absent ? 'warn' : 'bad'}" role={absent ? 'status' : 'alert'}>{absent ? 'This controller does not have a messaging gateway.' : error}</p>
      <button class="btn small" onclick={load}>Retry</button>
    {:else if !rows}
      <p class="hint" role="status">Loading messaging settings.</p>
    {:else if !rows.length}
      <div class="empty left"><h3>No platforms available</h3><p>The controller did not return any messaging platforms.</p></div>
    {:else if active}
      {#if stale}
        <div class="note warn slim between" role="status" data-messaging-stale><span>{stale}</span>
          <button class="btn small" disabled={ui.busy} onclick={load}>Retry</button></div>
      {/if}
      <div class="toolbar">
        <Tabs tabs={rows.map(row => ({id: row.platform, label: PLATFORMS[row.platform] ?? row.platform}))}
          value={tab} onchange={select} label="Messaging platforms" idPrefix="messaging" />
      </div>
      <div class="stack" role="tabpanel" id="messaging-panel" aria-labelledby={`messaging-${tab}`} data-messaging-body data-stale={stale ? '' : undefined}>
        <div class="between">
          <h3>{PLATFORMS[tab]}</h3>
          <span class="badge" data-tone={active.state === 'connected' ? 'ok' : active.state === 'disconnected' ? 'unknown' : 'warn'}
            data-platform-status><span class="shape" aria-hidden="true"></span>{STATES[active.state] ?? 'Unknown'}</span>
        </div>
        {#if active.retry_at}
          <p class="note warn slim" role="status">The platform limited delivery. Queued messages will retry after {new Date(active.retry_at * 1000).toLocaleTimeString()}.</p>
        {/if}
        {#if active.failed_deliveries > 0}
          <p class="note bad slim" role="status" data-failed-deliveries>Rejected deliveries: {active.failed_deliveries}. The platform refused these messages.</p>
        {/if}
        {#if active.unknown_deliveries > 0}
          <p class="note warn slim" role="status" data-unknown-deliveries>Delivery of {active.unknown_deliveries} message(s) is unknown. The platform may have accepted them. Check the conversation on the platform. The controller never resends them automatically.</p>
        {/if}
        {#key JSON.stringify([tab, ui.auth.principal?.id, ui.auth.principal?.role, ui.auth.required, active.config === null])}
          <MessagingCredentials platform={active} refresh={load} />
        {/key}
        {#snippet disconnect()}
          <ConfirmButton label="Disconnect" confirmLabel="Confirm disconnect" danger
            disabled={disabled} onconfirm={() => write(async () => { await del(path); pair = null; }, 'Platform disconnected. Pair again when you reconnect.')} />
        {/snippet}
        {#if !active.config || active.state === 'reconnect_required'}
          {@const connectBlock = !projects.some(row => row.value === project) ? 'Choose the messaging project.'
            : !active.credentials?.length ? 'The controller did not report the credentials of this platform.'
            : active.credentials.some(field => field.stored !== true) ? 'Store every credential above first.' : ''}
          <div class="connect-row">
            <div class="connect-project"><Combo label="Messaging project" bind:value={project} options={projects} placeholder="Search projects"
              loading={ui.projects === null && !ui.projectsError} error={ui.projectsError} empty="Create a project first." /></div>
            <div class="cluster connect-acts">
              <button class="btn primary" disabled={disabled || !!connectBlock} aria-describedby={connectBlock ? `connect-why-${tab}` : undefined}
                onclick={() => write(() => put(path, {project_id: project}), 'Connection requested.')}>Connect</button>
              {#if active.config}{@render disconnect()}{/if}
            </div>
          </div>
          {#if connectBlock}<p class="hint" id="connect-why-{tab}" data-connect-why>Not ready: {connectBlock}</p>{/if}
        {:else}
          <div class="cluster">
            <p class="hint wrap-any">Project: {projects.find(row => row.value === active.config.project_id)?.label ?? 'Unavailable'}</p>
            {@render disconnect()}
          </div>
          <div class="cluster">
            <label class="field"><span>Role for new account</span><select bind:value={role} disabled={disabled}><option value="viewer">Viewer</option><option value="operator">Operator</option></select></label>
            <button class="btn" disabled={disabled} onclick={() => write(async () => {
              const platform = tab, generation = accessGeneration;
              const result = await post(`${path}/pair`, {role});
              if (generation === accessGeneration && tab === platform) pair = result;
            }, 'Pairing code created.', 'platform', false)}>Create pairing code</button>
          </div>
          {#if pair}
            <div class="note warn wrap-any" role="status" data-pair-code>
              <p>{tab === 'email' ? 'Send this command on the first line of an email to the bot, from the address you want to pair.' : 'Send this command from the account you want to pair in a private conversation with the bot.'} The code expires in 10 minutes.</p>
              <p><code>{pairCommand(pair)}</code></p>
              {#if pair.mail_proof}<p>Keep the email key private. Start each new email to the bot with <code>/key {pair.mail_proof}</code> on its own line. The panel does not show the key again.</p>{/if}
              <button class="btn small" onclick={() => { pair = null; }}>Hide command</button>
            </div>
          {/if}
        {/if}
        {#if actionError?.target === 'platform'}<p class="note bad" role="alert" data-row-error>{actionError.text}</p>{/if}
        <h3>Paired users</h3>
        {#if !active.paired_users.length}
          <div class="empty left"><h3>No paired users</h3><p>Connect the platform and create a pairing code.</p></div>
        {:else}
          <ul class="plain stack tight">
            {#each active.paired_users as user (user.id)}
              {@const settings = drafts[user.id] ?? user}
              <li class="item-card" data-messaging-user>
                <div class="between"><b class="wrap-any">{redactText(user.user)}</b><span class="badge plain">{user.allowed ? 'Allowed' : 'Not allowed'}</span></div>
                <div class="cluster">
                  <label class="check"><input type="checkbox" checked={settings.allowed} disabled={disabled}
                    onchange={e => edit(user, {allowed: e.currentTarget.checked})} /> Allow this account</label>
                  <label class="field"><span>Account role</span><select value={settings.role} disabled={disabled}
                    onchange={e => edit(user, {role: e.currentTarget.value})}><option value="viewer">Viewer</option><option value="operator">Operator</option></select></label>
                </div>
                <fieldset class="field"><legend>Notifications</legend>
                  {#each Object.entries(PREFERENCES) as [key, label] (key)}
                    <label class="check"><input type="checkbox" checked={!!settings.preferences[key]} disabled={disabled || (['requests', 'chat'].includes(key) && settings.role !== 'operator')}
                      onchange={e => edit(user, {preferences: {...settings.preferences, [key]: e.currentTarget.checked}})} /> {label}</label>
                  {/each}
                </fieldset>
                {#if conflicts[user.id] && drafts[user.id]}{#key conflicts[user.id]}<EditConflict what="paired user" save="Save user settings" rows={conflicts[user.id]} {disabled} onuse={() => { if (allowDiscard({label: 'messaging user settings', dirty: () => true, discard: () => {}})) { delete drafts[user.id]; load(); } }} />{/key}{/if}
                <button class="btn small" disabled={disabled || !drafts[user.id]} onclick={() => saveUser(user)}>Save user settings</button>
                {#if actionError?.target === user.id}<p class="note bad" role="alert" data-row-error>{actionError.text}</p>{/if}
              </li>
            {/each}
          </ul>
        {/if}
        {#if active.config}
          <div class="cluster">
            <Combo label="Test message recipient" bind:value={recipient} options={targets} placeholder="Search allowed users" empty="Allow a paired user first." />
            <button class="btn" disabled={disabled || !targets.some(row => row.value === recipient)}
              onclick={() => write(() => post(`${path}/test`, {user: recipient}), 'Test message queued.', 'test', false)}>Send test message</button>
          </div>
          {#if actionError?.target === 'test'}<p class="note bad" role="alert" data-row-error>{actionError.text}</p>{/if}
        {/if}
      </div>
    {/if}
  </div>
</section>

<style>
  /* CC-16: the project search takes the free width, and Connect sits on the field's baseline, not between label and field. */
  .connect-row { display: flex; flex-wrap: wrap; align-items: flex-end; gap: var(--s-2) var(--s-3); }
  .connect-project { flex: 1 1 18rem; min-width: 0; }
  .connect-acts { flex: 0 0 auto; }
</style>
