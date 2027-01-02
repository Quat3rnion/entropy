<script>
  import {untrack} from 'svelte';
  import {api, enc, post} from '../lib/api.js';
  import {hostInput, probeInput, toneOf} from '../lib/hosts.js';
  import {redactText} from '../lib/format.js';
  import {goTo, need, refreshBoard, submit, isBusy, ui} from '../lib/store.svelte.js';
  import Combo from './Combo.svelte';
  import ConfirmButton from './ConfirmButton.svelte';
  import HostRuns from './HostRuns.svelte';
  import InfoNote from './InfoNote.svelte';
  import NoProject from './NoProject.svelte';
  import RoleNeed from './RoleNeed.svelte';

  const blankHost = () => ({name: '', address: '', user: '', port: 22, key: '', tags: '', hypervisor: '', runbooks: [], age: 30});
  const blankProbe = () => ({name: '', type: 'tcp', scheme: 'http', port: 80, path: '/', unit: '', container: '', seconds: 300});
  let hosts = $state(null), catalog = $state(null), keys = $state(null);
  let error = $state(''), catalogError = $state(''), keyError = $state(''), absent = $state(false), actionError = $state('');
  let hostId = $state(''), recipe = $state(''), addingHost = $state(false), addingProbe = $state(false);
  let form = $state(blankHost()), probe = $state(blankProbe());
  let token = 0;
  const role = $derived(ui.auth.required ? need('POST', '/hosts') : 'operator');
  const host = $derived(hosts?.find(item => item.id === hostId));
  import {pageSummary} from '../lib/pageSummary.svelte.js';
  pageSummary('hosts', () => ({hosts: hosts?.length, host: host?.name}));
  const hostChoices = $derived((hosts ?? []).map(item => ({value: item.id, label: item.name, sub: item.address})));
  const bookChoices = $derived((catalog ?? []).map(item => ({value: item.name, label: item.name, sub: item.description})));
  const installed = $derived((keys ?? []).map(key => ({value: key, label: key})));
  const formState = $derived(hostInput(ui.project, form, {
    keys: installed.map(choice => choice.value), hosts: hostChoices.map(choice => choice.value), recipes: bookChoices.map(choice => choice.value)
  }));
  const probeState = $derived(probeInput(probe));
  // The existing validator reports one problem at a time. Link only the controls it names.
  function validation(problem, field, id) {
    return problem.toLowerCase().includes(field)
      ? {'aria-invalid':'true', 'aria-describedby':id} : {};
  }
  const hostField = field => validation(formState.problem, field, 'host-problem');
  const probeField = field => validation(probeState.problem, field, 'probe-problem');
  const runnable = $derived(bookChoices.filter(choice => host?.runbooks.includes(choice.value)));

  async function load(project) {
    const seq = ++token;
    const current = () => seq === token && project === ui.project;
    error = ''; catalogError = ''; keyError = ''; absent = false;
    await Promise.all([
      api('/hosts').then(data => {
        if (!current()) return;
        hosts = data.filter(item => item.project_id === project);
        if (!hosts.some(item => item.id === hostId)) hostId = hosts[0]?.id ?? '';
      }).catch(e => { if (current()) { error = e.message; absent = e.status === 404; } }),
      api(`/projects/${enc(project)}/runbooks`).then(data => { if (current()) catalog = data; })
        .catch(e => { if (current()) catalogError = e.message; }),
      ...(!role ? [api('/hosts/keys').then(data => { if (current()) keys = data; })
        .catch(e => { if (current()) keyError = e.message; })] : []),
    ]);
  }

  $effect(() => {
    const project = ui.project;
    role;
    untrack(() => {
      hosts = null; catalog = null; keys = null; hostId = ''; recipe = ''; actionError = '';
      addingHost = false; addingProbe = false;
      if (project) load(project);
    });
    return () => { ++token; };
  });

  $effect(() => {
    const project = ui.project;
    if (!project) return;
    const timer = setInterval(() => {
      if (hosts && !addingHost && !addingProbe && !document.hidden) load(project);
    }, 5000);
    return () => clearInterval(timer);
  });

  function choose(id) {
    hostId = id; recipe = ''; actionError = ''; addingProbe = false; probe = blankProbe();
  }

  // 1.06: scoped keys. A write on one host holds `host:<id>` and adding a host holds this project's add key, so a slow key scan,
  // probe or dry run does not block the board, other hosts or the polls, and a second press on the same host starts nothing.
  const hostKey = id => `host:${id}`, addKey = project => `hosts:add:${project}`;
  const hostBusy = $derived(!!host && isBusy(hostKey(host.id)));
  const adding = $derived(isBusy(addKey(ui.project)));
  async function write(key, label, path, payload, message, onresult = () => {}) {
    const project = ui.project, target = host?.name ?? 'Hosts', selected = hostId;
    if (isBusy(key)) return;
    actionError = '';
    let failure = 'This host already has an action in progress. Wait for it to finish.';
    const result = await submit(async () => {
      failure = '';
      let response;
      try { response = await post(path, payload, 480000); } catch (e) { failure = e.message; throw e; }
      if (project === ui.project) {
        if (hostId === selected) await onresult(response);
        await load(project);
      }
      return response;
    }, message, target, {key, label});
    if (!result && project === ui.project && hostId === selected) actionError = failure;
  }

  function saveHost() {
    if (!formState.payload) return;
    const name = form.name.trim();
    write(addKey(ui.project), `Adding host ${redactText(name)}`, '/hosts', formState.payload, 'Host added. Confirm its host key before use.', response => {
      choose(response.id); addingHost = false; form = blankHost();
    });
  }
  function saveProbe() {
    if (!host || !probeState.payload) return;
    write(hostKey(host.id), `Scheduling probe on ${redactText(host.name)}`, `/hosts/${enc(host.id)}/probes`, probeState.payload, 'Probe scheduled.', () => {
      addingProbe = false; probe = blankProbe();
    });
  }
  function start() {
    if (!host || !runnable.some(r => r.value === recipe)) return;
    write(hostKey(host.id), `Dry run of ${recipe} on ${redactText(host.name)}`, '/runbooks/dry-run', {project_id: ui.project, host_id: host.id, recipe}, response =>
      response.state === 'awaiting_approval' ? 'Dry run ready for review.' : 'Dry run did not finish successfully.', refreshBoard);
  }
  const stamp = value => value ? new Date(value).toLocaleString() : 'Not run';
</script>

<div class="stack" data-hosts>
  <div class="view-head"><h2 style="font-size:var(--fs-lg)">Hosts</h2><InfoNote topic="hosts">Check service health and run approved maintenance on trusted SSH hosts.</InfoNote></div>
  {#if !ui.project}<NoProject text="Choose a project to see its hosts." />
  {:else}
    <section class="panel"><header><h2>Project hosts</h2><div class="cluster">
      <button class="btn small" onclick={() => load(ui.project)}>Refresh hosts</button>
      <button class="btn small primary" disabled={adding || !!role || absent} onclick={() => addingHost = !addingHost}>{addingHost ? 'Close form' : 'Add host'}</button>
    </div></header><div class="body stack">
      {#if ui.auth.required}<RoleNeed need={role} what="managing hosts and runbooks" />{/if}
      {#if !ui.auth.required && !absent}
        <p class="note warn" data-signin-needed>Add host is off because sign-in is off. Turn on sign-in before you manage hosts.
          <button class="btn small" onclick={() => goTo('settings:access')}>Open Access</button></p>
      {/if}
      {#if error}<p class="note" class:warn={absent} class:bad={!absent} role={absent ? 'status' : 'alert'}>{absent ? 'This controller does not expose the Hosts API.' : error}</p>
      {:else if hosts === null}<p class="hint" role="status">Loading hosts…</p>
      {:else if !hosts.length}<p class="hint">No hosts in this project.{ui.auth.required && !role ? ' Add an SSH host to start.' : ''}</p>
      {:else}
        <Combo label="Host" options={hostChoices} value={hostId} onchange={choose} placeholder="Search hosts" />
        <ul class="plain cluster host-pills" aria-label="Host overview">
          {#each hosts as h (h.id)}
            <li><button type="button" class="btn small" class:primary={h.id === hostId} aria-pressed={h.id === hostId} onclick={() => choose(h.id)}>
              <span>{redactText(h.name)}</span>
              <span class="badge xs" data-tone={toneOf(h.status)}>{h.status?.replaceAll('_', ' ') ?? 'unknown'}</span>
            </button></li>
          {/each}
        </ul>
      {/if}
      {#if addingHost}
        <form class="stack" aria-label="Add host" aria-describedby={formState.problem ? 'host-problem' : undefined} onsubmit={e => { e.preventDefault(); saveHost(); }}>
          <div class="split">
            <label class="field"><span>Host name</span><input bind:value={form.name} maxlength="80" {...hostField('host name')} /></label>
            <label class="field"><span>SSH address</span><input bind:value={form.address} maxlength="253" autocorrect="off" autocapitalize="none" spellcheck="false" {...hostField('ssh address')} /></label>
            <label class="field"><span>SSH user</span><input bind:value={form.user} maxlength="64" autocorrect="off" autocapitalize="none" spellcheck="false" {...hostField('ssh address')} /></label>
            <label class="field"><span>SSH port</span><input type="number" min="1" max="65535" bind:value={form.port} {...hostField('ssh address')} /></label>
            <label class="field"><span>Tags (comma separated)</span><input bind:value={form.tags} placeholder="vm, docker" {...hostField('tags')} /></label>
            <label class="field"><span>Dry-run age limit (minutes)</span><input type="number" min="1" max="1440" bind:value={form.age} {...hostField('dry-run age')} /></label>
          </div>
          <p class="note warn">Install the key file in <code>ssh-keys/</code> in the controller state directory, with mode 0600. Do not upload its contents.</p>
          <Combo label="SSH key" options={installed} bind:value={form.key} loading={keys === null && !keyError} error={keyError} hint={hostField('ssh key')['aria-invalid'] ? formState.problem : ''} empty="No SSH key files are installed." />
          <Combo label="Hypervisor host (optional)" options={hostChoices} bind:value={form.hypervisor} clearable empty="No hypervisor hosts in this project." />
          <Combo label="Allowed runbooks" options={bookChoices} bind:values={form.runbooks} multiple loading={catalog === null && !catalogError} error={catalogError} empty="No controller runbooks." />
          {#if formState.problem}<p class="hint bad-t" id="host-problem" role="status" data-problem>{formState.problem}</p>{/if}
          <div class="cluster"><button class="btn primary" disabled={adding || !!role || !!formState.problem}>{adding ? 'Saving...' : 'Save host'}</button></div>
        </form>
      {/if}
      {#if actionError}<p class="note bad wrap-any" role="alert" data-row-error>{actionError}</p>{/if}
    </div></section>

    {#if host}
      <section class="panel"><header><h2 class="wrap-any">{redactText(host.name)}</h2><span class="badge" data-tone={toneOf(host.status)}>{host.status?.replaceAll('_', ' ') ?? 'unknown'}</span></header>
        <div class="body stack">
          <dl class="kv small-kv">
            <dt>SSH target</dt><dd class="wrap-any">{redactText(`${host.user}@${host.address}:${host.port}`)}</dd>
            <dt>Tags</dt><dd class="wrap-any">{host.tags.length ? host.tags.join(', ') : 'None'}</dd>
            {#if host.hypervisor_id}<dt>Hypervisor</dt><dd class="wrap-any">{redactText(hosts.find(item => item.id === host.hypervisor_id)?.name ?? 'Unknown host')}</dd>{/if}
            <dt>Last probe</dt><dd>{stamp(host.last_probe)}</dd>
            <dt>SSH host key</dt><dd class="wrap-any"><code>{host.key_fingerprint ?? 'Not pinned'}</code></dd>
          </dl>
          {#if !host.key_fingerprint}
            <p class="note warn">Compare the scanned fingerprint with the host through a trusted channel. The controller will not use SSH until you confirm the match.</p>
            <div class="cluster"><button class="btn small" disabled={hostBusy || !!role} onclick={() => write(hostKey(host.id), `Scanning host key of ${redactText(host.name)}`, `/hosts/${enc(host.id)}/scan-key`, {}, 'Host fingerprint scanned. Verify it before you confirm.')}>Scan host key</button></div>
            {#if host.candidate_fingerprint}
              <p class="wrap-any">Scanned fingerprint: <code>{host.candidate_fingerprint}</code></p>
              <div class="cluster"><ConfirmButton small label="Trust host key" confirmLabel="Confirm host key" disabled={hostBusy || !!role}
                onconfirm={() => write(hostKey(host.id), `Pinning host key of ${redactText(host.name)}`, `/hosts/${enc(host.id)}/confirm-key`, {fingerprint: host.candidate_fingerprint}, 'Host key pinned.')} /></div>
            {/if}
          {/if}
        </div>
      </section>

      <section class="panel"><header><h2>Health probes</h2><button class="btn small" disabled={hostBusy || !!role} onclick={() => addingProbe = !addingProbe}>{addingProbe ? 'Close form' : 'Schedule probe'}</button></header>
        <div class="body stack">
          {#if addingProbe}
            <form class="stack" aria-label="Schedule probe" aria-describedby={probeState.problem ? 'probe-problem' : undefined} onsubmit={e => { e.preventDefault(); saveProbe(); }}>
              <div class="split">
                <label class="field"><span>Probe name</span><input bind:value={probe.name} maxlength="80" {...probeField('probe name')} /></label>
                <label class="field"><span>Probe type</span><select bind:value={probe.type}><option value="tcp">TCP</option><option value="http">HTTP</option><option value="systemd">Systemd unit</option><option value="container">Container health</option></select></label>
                <label class="field"><span>Interval (seconds)</span><input type="number" min="1" bind:value={probe.seconds} {...probeField('interval')} /></label>
                {#if ['tcp', 'http'].includes(probe.type)}<label class="field"><span>Probe port</span><input type="number" min="1" max="65535" bind:value={probe.port} {...probeField('probe port')} /></label>{/if}
                {#if probe.type === 'http'}
                  <label class="field"><span>Scheme</span><select bind:value={probe.scheme}><option value="http">HTTP</option><option value="https">HTTPS</option></select></label>
                  <label class="field"><span>Path</span><input bind:value={probe.path} maxlength="512" {...probeField('path')} /></label>
                {:else if probe.type === 'systemd'}<label class="field"><span>Unit</span><input bind:value={probe.unit} placeholder="ssh.service" {...probeField('service unit')} /></label>
                {:else if probe.type === 'container'}<label class="field"><span>Container name</span><input bind:value={probe.container} {...probeField('container name')} /></label>{/if}
              </div>
              {#if probeState.problem}<p class="hint bad-t" id="probe-problem" role="status" data-problem>{probeState.problem}</p>{/if}
              <div class="cluster"><button class="btn primary" disabled={hostBusy || !!role || !!probeState.problem}>Save probe schedule</button></div>
            </form>
          {/if}
          {#if !host.probes.length}<p class="hint">No scheduled health probes.</p>{:else}
            <ul class="plain stack tight">
              {#each host.probes as item (item.id)}
                {@const state = item.last ? (item.last.ok ? 'healthy' : 'unhealthy') : 'not_run'}
                <li class="item-card" data-host-probe>
                  <div class="between"><b class="wrap-any">{redactText(item.name)}</b><span class="badge" data-tone={toneOf(state)}>{state.replaceAll('_', ' ')}</span></div>
                  <p class="hint">{stamp(item.last?.at)}</p>
                  {#if item.last?.detail}<p class="wrap-any" class:bad-t={item.last.ok === false}>{redactText(item.last.detail)}</p>{/if}
                  <button class="btn small" disabled={hostBusy || !!role} onclick={() => write(hostKey(host.id), `Running probe ${redactText(item.name)}`, `/hosts/${enc(host.id)}/probes/${enc(item.id)}/run`, {}, r => r.ok ? 'Health probe passed.' : r.detail)}>Run probe now</button>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </section>

      <section class="panel"><header><h2>New dry run</h2></header><div class="body stack tight">
        {#if !host.key_fingerprint}<p class="note warn">Confirm the host key before you start a dry run.</p>{/if}
        <Combo label="Runbook" options={runnable} bind:value={recipe} disabled={!!role || hostBusy || !host.key_fingerprint}
          loading={catalog === null && !catalogError} error={catalogError} empty="No runbooks are allowed for this host." />
        <div class="cluster">
          <button class="btn primary" disabled={hostBusy || !!role || !host.key_fingerprint || !runnable.some(r => r.value === recipe)} onclick={start}>Start dry run</button>
          <button class="btn" onclick={() => goTo('recipes')}>Open Recipes</button>
        </div>
      </div></section>

      {#key host.id}<HostRuns {host} {role} reload={() => load(ui.project)} />{/key}
    {/if}
  {/if}
</div>
