<script>
  import {untrack} from 'svelte';
  import ViewIcon from './ViewIcon.svelte';
  import {ui} from '../lib/store.svelte.js';
  import {NAV_GROUPS, navMove, viewLabel, groupOf} from '../lib/nav.js';
  let {compact, narrow} = $props();
  const folded = id => !compact && ui.foldedGroups.includes(id);
  const toggle = (list, id) => list.includes(id) ? list.filter(x => x !== id) : [...list, id];
  const ids = $derived(NAV_GROUPS.filter(g => !folded(g.id)).flatMap(g => g.views.map(([id]) => id)));
  const stop = $derived(ids.includes(ui.view) ? ui.view : ids[0]);
  const recent = $derived(ui.recentViews.filter(id => id !== ui.view && !ui.favouriteViews.includes(id)).slice(0, 3));
  const favourite = $derived(ui.favouriteViews.includes(ui.view));
  $effect(() => {
    const id = ui.view;
    untrack(() => {
      ui.recentViews = [id, ...ui.recentViews.filter(x => x !== id)].slice(0, 5);
      ui.foldedGroups = ui.foldedGroups.filter(g => g !== groupOf(id));
    });
  });
  function go(id) { ui.view = id; ui.rail = false; }
  function key(e) {
    const i = ids.indexOf(e.target?.dataset?.view); if (i < 0) return;
    const to = navMove(e.key, i, ids.length); if (to < 0) return;
    e.preventDefault(); document.getElementById('view-' + ids[to])?.focus();
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<nav class="rail-nav" aria-label="Views" onkeydown={key} data-rail-nav>
  <div class="rail-controls">
    <button class="btn small ghost hide-s" aria-label="Icons only" aria-pressed={ui.iconsOnly} title={compact ? 'Show labels' : 'Icons only'} onclick={() => ui.iconsOnly = !ui.iconsOnly}>
      <ViewIcon name="sidebar" />
    </button>
    {#if !compact}
      <button class="btn small ghost favourite" aria-label="Favourite {viewLabel(ui.view)}" aria-pressed={favourite}
        onclick={() => ui.favouriteViews = toggle(ui.favouriteViews, ui.view)}>
        <ViewIcon name="star" filled={favourite} />{favourite ? 'Favourited' : 'Favourite'} {viewLabel(ui.view)}
      </button>
    {/if}
  </div>
  {#if !compact}
    {#each [['Favourites', 'Favourite', ui.favouriteViews], ['Recent', 'Recent', recent]] as [title, prefix, views] (title)}
      {#if views.length}
        <div class="shortcuts" role="group" aria-label={title}>
          <span class="eyebrow">{title}</span>
          {#each views as id (id)}
            <button class="btn small ghost" aria-label="{prefix}: {viewLabel(id)}" onclick={() => {
              go(id);
              if (!narrow) queueMicrotask(() => document.getElementById('view-' + id)?.focus());
            }}>{viewLabel(id)}</button>
          {/each}
        </div>
      {/if}
    {/each}
  {/if}
  {#each NAV_GROUPS as g (g.id)}
    <div class="rn-group" role="group" aria-label={g.label} data-nav-group={g.id}>
      {#if !compact}
        <button class="eyebrow rn-h" aria-expanded={!folded(g.id)} aria-controls="rn-{g.id}" onclick={() => ui.foldedGroups = toggle(ui.foldedGroups, g.id)}>
          {g.label}<svg aria-hidden="true" width="12" height="12" viewBox="0 0 12 12"><path d="m2 4 4 4 4-4" stroke="currentColor" stroke-width="1.5" fill="none" /></svg>
        </button>
      {/if}
      <ul class="plain" id="rn-{g.id}" hidden={folded(g.id)}>
        {#each g.views as [id, label] (id)}
          <li><button type="button" class="rn-item" id="view-{id}" data-view={id} aria-label={label} title={compact ? label : undefined} aria-current={ui.view === id ? 'page' : undefined} tabindex={stop === id ? 0 : -1} onclick={() => go(id)}><ViewIcon name={id} />{#if !compact}{label}{/if}</button></li>
        {/each}
      </ul>
    </div>
  {/each}
</nav>

<style>
  .rn-group ul[hidden] { display: none; }
  .rn-h, .rail-controls { display: flex; align-items: center; justify-content: space-between; }
  .rn-h { min-height: var(--ctl-sm); border: 0; background: none; color: var(--text-2); cursor: pointer; border-radius: var(--r-sm); }
  .rn-h:hover { background: var(--surface-2); color: var(--text); }
  .rn-h[aria-expanded=false] svg { transform: rotate(-90deg); }
  .rn-item { gap: var(--gap-in); }
  .rn-item[aria-current] :global(svg), .favourite[aria-pressed=true] { color: var(--accent); }
  .shortcuts { display: flex; align-items: center; flex-wrap: wrap; gap: var(--s-1); padding-inline: var(--s-2); }
  .shortcuts .eyebrow { color: var(--text-2); }
  .shortcuts button { background: var(--surface-2); }
  :global(.icons-only) .rn-item, :global(.icons-only) .rail-controls { justify-content: center; min-height: var(--ctl); padding: 0; }
  :global(.icons-only) .rn-group + .rn-group { border-top: 1px solid var(--line); padding-top: var(--s-2); }
  @media (max-width: 760px) {
    .rn-h, .rn-item, .rail-controls .btn, .shortcuts button { min-height: var(--ctl); }
  }
</style>
