<script>
  import {ui, dispatchTick, openProject, projectRows, projectLabel} from '../lib/store.svelte.js';
  import Combo from './Combo.svelte';
  import {connection, projectOptions} from '../lib/format.js';
  import {NAV} from '../lib/nav.js';
  const plist = $derived(projectRows());
  const conn = $derived(connection(ui.health, ui.now));
  function go(e, i) {
    const d = {ArrowRight: 1, ArrowLeft: -1}[e.key]; if (!d) return;
    e.preventDefault(); const next = NAV[(i + d + NAV.length) % NAV.length][0];
    ui.view = next; queueMicrotask(() => document.getElementById('view-' + next)?.focus());
  }
</script>

<header class="topbar">
  <button class="btn icon menu" aria-label="Open navigation" aria-expanded={ui.rail} onclick={() => (ui.rail = !ui.rail)}>Menu</button>
  <span class="brand">
    <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true" focusable="false"><rect x="1" y="1" width="20" height="20" rx="5" fill="var(--accent-soft)" stroke="var(--accent)" stroke-width="1.4"/><rect x="5" y="5" width="12" height="2.6" rx="1.3" fill="var(--accent)"/><rect x="5" y="9.7" width="8" height="2.6" rx="1.3" fill="var(--accent)" opacity=".8"/><rect x="5" y="14.4" width="4" height="2.6" rx="1.3" fill="var(--accent)" opacity=".55"/></svg>
    <span class="hide-s">Entropy</span> <span class="muted hide-s">operator</span>
  </span>
  <div class="picker">
    <Combo label="Project" hideLabel sheet options={projectOptions(plist.rows)} value={ui.project} fallback={ui.project ? projectLabel(ui.project) : ''}
      placeholder={ui.project ? projectLabel(ui.project) : 'Select a project'}
      error={plist.source === 'browser' ? ui.projectsError : ''} empty="The controller has no projects yet. Create one from the rail."
      loading={ui.projects === null && !ui.projectsError}
      onchange={id => { if (id && id !== ui.project) openProject(id, plist.rows.find(r => r.id === id)?.name); }} />
  </div>
  <div class="seg scroll nav" role="tablist" aria-label="Views">
    {#each NAV as [id, label], i (id)}
      <button role="tab" id="view-{id}" aria-selected={ui.view === id} aria-controls="view-panel" tabindex={ui.view === id ? 0 : -1} class:on={ui.view === id}
        onclick={() => (ui.view = id)} onkeydown={e => go(e, i)}>{label}</button>
    {/each}
  </div>
  <span class="grow"></span>
  <span class="conn hide-s" data-tone={conn.tone} title={ui.health?.error ? ui.health.error : 'Measured by this browser: GET /api/health'}>
    <span class="shape" aria-hidden="true"></span><span>{conn.text}</span>{#if ui.health?.ms != null && !ui.health.error}<span class="faint num hide-s">{ui.health.ms} ms</span>{/if}
  </span>
  <div class="seg hide-s" role="group" aria-label="Theme">
    <button aria-pressed={ui.theme === 'dark'} onclick={() => (ui.theme = 'dark')}>Dark</button>
    <button aria-pressed={ui.theme === 'light'} onclick={() => (ui.theme = 'light')}>Light</button>
  </div>
  <button class="btn hide-s" onclick={() => (ui.palette = true)} aria-label="Open command palette" aria-keyshortcuts="Control+K"><kbd>Ctrl K</kbd></button>
  <button class="btn primary" disabled={ui.busy || !ui.project} onclick={dispatchTick} title="Ask the controller to reserve work for ready cards in this project">Dispatch</button>
</header>
