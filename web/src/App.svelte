<script>
  import {onMount, tick, untrack} from 'svelte';
  import Rail from './components/Rail.svelte';
  import PanelSkeleton from './components/PanelSkeleton.svelte';
  import Header from './components/Header.svelte';
  import JobStrip from './components/JobStrip.svelte';
  // 3.08: pages and the inspector load on demand; see lib/lazyView.js.
  import LazyView from './components/LazyView.svelte';
  import ChatDock from './components/ChatDock.svelte';
  import {VIEW_LOADERS, loadInspector} from './lib/lazyView.js';
  import HealthFooter from './components/HealthFooter.svelte';
  import Palette from './components/Palette.svelte';
  import Lightbox from './components/Lightbox.svelte';
  import FiremanEgg from './components/FiremanEgg.svelte';
  import Fireworks from './components/Fireworks.svelte';
  import {lightbox} from './lib/lightbox.svelte.js';
  import SignIn from './components/SignIn.svelte';
  import ErrorDetails from './components/ErrorDetails.svelte';
  import {errorDetail, outcomeUnknown} from './lib/api.js';
  import {ui, startPolling, selectCard, focusProjects, projectLabel, loadAuth} from './lib/store.svelte.js';
  import {viewLabel, pageTitle} from './lib/nav.js';
  import {gateOf} from './lib/auth.js';
  import {panelUpdate, startUpdateCheck, showUpdates} from './lib/updates.svelte.js';
  import {desktop, titlebar} from './lib/desktop.svelte.js';
  import WindowControls from './components/WindowControls.svelte';
  import ResizeBands from './components/ResizeBands.svelte';
  import {chatScope} from './lib/chatView.js';
  import {leaveDrafts} from './lib/unsaved.js';
  import {phone} from './lib/phone.svelte.js';
  const loadExperiment = () => import('./components/Experiment.svelte');
  let comparison = $state(new URLSearchParams(location.search).get('experiment'));
  const comparing = $derived(!!comparison && comparison === ui.selected && ui.view === 'board' && !!ui.project);
  function closeComparison() {
    if (!leaveDrafts('card')) return;
    comparison = null;
    const url = new URL(location.href);
    url.searchParams.delete('experiment');
    history.replaceState(null, '', url);
    tick().then(() => drawerEl?.focus());
  }
  $effect(() => {
    if (comparison && !comparing) closeComparison();
  });
  const viewName = $derived(viewLabel(ui.view));

  // M7.30: read the sign-in state first. While sign-in is on and nobody is signed in, the sign-in screen replaces the app and nothing
  // polls. A 401 later (expired or revoked session) brings the screen back; the view and project stay, so sign-in returns there.
  const gate = $derived(gateOf(ui.auth));
  onMount(() => { loadAuth(); });
  // 2.14: tell tabs apart in the tab strip and window list. Nothing is named before sign-in.
  $effect(() => { document.title = pageTitle({gate, auth: ui.auth, view: ui.view, project: ui.project ? projectLabel(ui.project) : ''}); });
  $effect(() => { if (gate === 'app') return untrack(() => startPolling()); });
  $effect(() => { if (gate === 'app') startUpdateCheck(); });
  const update = $derived(panelUpdate());
  let updateDismissed = $state('');
  // The inspector shows a card of the open project only. Without a project it does not open (SH-2).
  let planLink = $state.raw(null);
  const planDrawer = $derived(ui.view === 'plans' && planLink?.project === ui.project && !!ui.selected);
  const drawerOpen = $derived(!comparing && !!ui.selected && !!ui.project && (planDrawer || ['board', 'queue', 'activity'].includes(ui.view)));
  async function inspectGeneratedCard(id, opener) {
    if (selectCard(id, 'overview') === false) return;
    planLink = {project: ui.project, opener};
    await tick();
    drawerEl?.focus();
  }
  $effect(() => {
    if (!planLink || planDrawer) return;
    const {opener, project} = planLink;
    planLink = null;
    if (ui.view === 'plans' && project === ui.project) tick().then(() => opener.isConnected && opener.focus());
  });
  // At 760px and narrower the rail and the inspector are full-height sheets over the page. While one is open it is modal: the rest of the
  // page is inert (no focus, hidden from assistive technology), so Tab stays in the sheet (SH-6, SH-7). The inspector sheet takes focus when it opens and gives it back when it closes.
  const NARROW = '(max-width: 760px)';
  let narrow = $state(typeof matchMedia !== 'undefined' && matchMedia(NARROW).matches);
  $effect(() => { const mq = matchMedia(NARROW), set = () => (narrow = mq.matches); set(); mq.addEventListener('change', set); return () => mq.removeEventListener('change', set); });
  const railSheet = $derived(narrow && ui.rail);
  const cardSheet = $derived(narrow && drawerOpen && !ui.rail);
  let drawerEl = $state(), sheetOpener = null;
  let viewport = $state(window.innerWidth), inspectorWide = $state(false);
  const minWidth = 380;
  const maxWidth = $derived(Math.max(minWidth, Math.floor(viewport * (inspectorWide ? 0.68 : 0.55))));
  const width = $derived(inspectorWide ? maxWidth : Math.min(maxWidth, Math.max(minWidth, ui.inspectorWidth || 500)));
  function resizeInspector(value) {
    inspectorWide = false;
    ui.inspectorWidth = Math.max(minWidth, Math.min(value, maxWidth));
  }
  function toggleInspectorWide() { inspectorWide = !inspectorWide; }
  function sizeKey(e) {
    const sizes = {ArrowLeft: width + 24, ArrowRight: width - 24, Home: minWidth, End: maxWidth};
    if (Object.hasOwn(sizes, e.key)) { e.preventDefault(); resizeInspector(sizes[e.key]); }
  }
  $effect(() => {
    if (!cardSheet) return;
    untrack(() => {
      sheetOpener = drawerEl?.contains(document.activeElement) ? sheetOpener : document.activeElement;
      // The sheet itself takes focus: the inspector re-renders its content while the card loads, so a button inside could lose it again.
      tick().then(() => { if (drawerEl && !drawerEl.contains(document.activeElement)) drawerEl.focus(); });
    });
    return () => {
      const back = sheetOpener; sheetOpener = null;
      tick().then(() => { if (back?.isConnected && back.offsetParent !== null && !drawerEl?.contains(document.activeElement)) back.focus(); });
    };
  });
  $effect(() => { if (footEl) footEl.inert = railSheet || cardSheet; });
  $effect(() => { ui.view; ui.notice = ''; });
  // A success toast goes away after 10 seconds, but not while the pointer or the focus is on it.
  let hold = $state(false);
  $effect(() => { if (!ui.notice || hold) return; const t = setTimeout(() => (ui.notice = ''), 10000); return () => clearTimeout(t); });
  // Header and footer heights feed sticky offsets. clientHeight rounds to whole pixels, which left the
  // rail 1px under the footer when the real height was fractional, so measure the border box instead.
  let chromeEl = $state(), footEl = $state();
  $effect(() => {
    const root = document.documentElement.style;
    const watch = (el, name) => { if (!el) return () => {}; const set = () => root.setProperty(name, el.getBoundingClientRect().height + 'px'); set(); const ro = new ResizeObserver(set); ro.observe(el); return () => ro.disconnect(); };
    const stops = [watch(chromeEl, '--chrome-h'), watch(footEl, '--foot-h')];
    return () => stops.forEach(f => f());
  });

  const otherModal = () => [...document.querySelectorAll('dialog[open], [role=dialog][aria-modal=true]')].some(d => !d.matches('.palette'));
  function typing(t) { return t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT' || t.isContentEditable); }
  function keydown(e) {
    if (gate !== 'app') return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      // A modal dialog makes the rest of the page inert: the palette would open behind it, out of reach (SH-4). Close the dialog first.
      if (!ui.palette && otherModal()) return;
      ui.palette = !ui.palette; return;
    }
    if (e.key === 'Escape' && !ui.palette) {
      if (document.querySelector('[role=dialog]:not([hidden])')) return; // the open dialog owns Escape
      if (ui.rail) { ui.rail = false; return; }
      if (drawerOpen && !typing(e.target)) selectCard('');
      return;
    }
    if (e.key === '/' && !typing(e.target) && !e.ctrlKey && !e.metaKey && !e.altKey && !ui.palette && !otherModal()) {
      const s = document.getElementById('search') ?? document.querySelector('[data-page-search], main input[type="search"]');
      if (s && s.offsetParent !== null) { e.preventDefault(); s.focus(); }
    }
  }
</script>

{#snippet progress()}
  {#if ui.busy}<p class="note info">Sending request...</p>
  {:else if ui.notice}<p class="note ok"><b>Accepted.</b> {ui.notice} <button class="btn ghost small" onclick={() => (ui.notice = '')}>Dismiss</button></p>{/if}
{/snippet}
{#snippet failed()}
  {@const unknown = outcomeUnknown(ui.failure)}
  {#if ui.failure}<div class="note {unknown ? 'warn' : 'bad'} fail-banner" role="alert"><p><b>{unknown ? 'Result not known.' : 'Request failed.'}</b> {ui.failure}</p><span class="cluster"><ErrorDetails detail={errorDetail(ui.failure)} label="Request details" /><button class="btn ghost small" onclick={() => (ui.failure = '')}>Dismiss</button></span></div>{/if}
{/snippet}
<!-- The card sheet covers the page and makes it inert, so the sheet shows the result of an action itself. -->
{#snippet sheetOutcome()}
  <div class="live" role="status" onpointerenter={() => (hold = true)} onpointerleave={() => (hold = false)} onfocusin={() => (hold = true)} onfocusout={() => (hold = false)}>{@render progress()}</div>
  {@render failed()}
{/snippet}

<svelte:window onkeydown={keydown} bind:innerWidth={viewport} />
{#if desktop.titleBar && gate !== 'app'}
  <!-- The desktop app has no OS title bar. Before the app shell loads, a plain bar keeps the window movable. -->
  <header class="topbar" data-titlebar use:titlebar><span class="brand">Entropy</span></header>
  <WindowControls base />
{/if}
{#if gate === 'signin'}<SignIn />
{:else if gate === 'loading'}<div class="boot-note" data-auth-loading><PanelSkeleton label="Connecting to the controller…" /></div>
{:else}
<a class="skip" href="#main" inert={railSheet || cardSheet}>Skip to content</a>
<a class="skip skip2" inert={railSheet || cardSheet} href="#workspace" onclick={e => { e.preventDefault(); focusProjects(); }}>Skip to projects</a>

<div class="chrome" bind:this={chromeEl} inert={railSheet || cardSheet}>
  <Header />
  <JobStrip quiet={ui.view === 'chat' && !!ui.project && phone.narrow && (ui.zen || phone.low)} />
</div>
<WindowControls base />

<div class="app" class:has-drawer={drawerOpen} class:icons-only={ui.iconsOnly && !narrow} style:--drawer-w="{width}px">
  <Rail {narrow} inert={cardSheet} />
  {#if ui.rail}<!-- svelte-ignore a11y_click_events_have_key_events -->
    <div class="scrim rail-scrim" role="presentation" onclick={() => (ui.rail = false)}></div>{/if}
  <main id="main" class="main" tabindex="-1" inert={railSheet || cardSheet}>
    <div class="live toast" class:in-flow={ui.view === 'chat' || drawerOpen || !!ui.failure} role="status" aria-live="polite" onpointerenter={() => (hold = true)} onpointerleave={() => (hold = false)} onfocusin={() => (hold = true)} onfocusout={() => (hold = false)}>
      {#if !cardSheet}{@render progress()}{/if}
    </div>
    <div class="stack" id="view-panel">
      {#if ui.view !== 'settings'}<h1 class="sr" id="page-title">{comparing ? 'Experiment comparison' : viewName}{ui.project ? `: ${projectLabel(ui.project)}` : ''}</h1>{/if}
      {#if !cardSheet}{@render failed()}{/if}
      {#if update.newer && updateDismissed !== update.release.version && !(ui.view === 'settings' && ui.cc === 'updates')}
        <div class="note info between"><span><b>Panel update available:</b> {update.release.version}{update.release.prerelease ? ' (pre-release)' : ''}</span>
          <span class="cluster"><button class="btn small" onclick={showUpdates}>View update</button><button class="btn ghost small" onclick={() => (updateDismissed = update.release.version)}>Dismiss</button></span></div>
      {/if}
      {#if comparing}
        <div class="between">
          <h2>Experiment comparison{ui.detail?.card?.id === comparison ? ` · ${ui.detail.card.title}` : ''}</h2>
          <button class="btn small" onclick={closeComparison}>Back to card</button>
        </div>
        {#if ui.auth.principal?.id}
          {#key JSON.stringify([ui.project, comparison, ui.auth.principal.id])}
            <LazyView load={loadExperiment} label="Experiment" project={ui.project} card={comparison} actor={ui.auth.principal.id}
              defaultBranch={ui.projects?.find(p => p.id === ui.project)?.default_branch} workspace />
          {/key}
        {:else}<p class="note warn">Sign in to use experiments.</p>{/if}
      {:else if ui.view === 'conversations'}<LazyView load={VIEW_LOADERS.conversations} label={viewName} page />
      {:else if ui.view === 'plans'}<LazyView load={VIEW_LOADERS.plans} label={viewName} {inspectGeneratedCard} />
      {:else if ui.view !== 'chat'}
        {#key ui.view}<LazyView load={VIEW_LOADERS[ui.view] ?? VIEW_LOADERS.settings} label={viewName} />{/key}
      {/if}
      {#key JSON.stringify([ui.project, chatScope(ui.auth, ui.project)])}
        <ChatDock {drawerOpen} />
      {/key}
    </div>
  </main>
  {#if drawerOpen}
    <aside id="inspector" class="drawer" aria-label="Card inspector" bind:this={drawerEl} inert={railSheet} tabindex="-1">
      {#if viewport > 900}
        <span class="sr" id="splitter-help">Use Left or Right to resize. Home sets the minimum width and End sets the maximum.</span>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
        <div class="inspector-splitter" role="separator" aria-orientation="vertical" aria-label="Inspector width"
          aria-controls="inspector" aria-describedby="splitter-help" aria-valuemin={minWidth} aria-valuemax={maxWidth} aria-valuenow={width} aria-valuetext="{width} pixels"
          tabindex="0" onkeydown={sizeKey} onpointerdown={e => e.currentTarget.setPointerCapture(e.pointerId)}
          onpointermove={e => { if (e.currentTarget.hasPointerCapture(e.pointerId)) resizeInspector(Math.round(drawerEl.getBoundingClientRect().right - e.clientX)); }}></div>
      {/if}
      <LazyView load={loadInspector} label="Card inspector" outcome={cardSheet ? sheetOutcome : null} wide={inspectorWide} onwide={!narrow ? toggleInspectorWide : null} />
    </aside>
  {/if}
</div>
<HealthFooter bind:el={footEl} />
<Fireworks />
<Palette />
{#if lightbox.open}<Lightbox />{/if}
<FiremanEgg />
{/if}
{#if desktop.titleBar}<ResizeBands />{/if}
