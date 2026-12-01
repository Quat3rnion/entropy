<script>
  // The view navigation, at the top of the left rail. One tab stop (the current view); Up, Down, Home and End move between views; Enter or
  // Space opens one. Below 761px the rail is a slide-over: opening a view closes it, and focus goes back to the Menu button.
  import {ui} from '../lib/store.svelte.js';
  import {NAV, NAV_GROUPS, navMove} from '../lib/nav.js';
  let el = $state();
  const ids = NAV.map(n => n[0]);
  function go(id) { ui.view = id; ui.rail = false; }
  function key(e) {
    const i = ids.indexOf(e.target?.dataset?.view); if (i < 0) return;
    const to = navMove(e.key, i, ids.length); if (to < 0) return;
    e.preventDefault(); document.getElementById('view-' + ids[to])?.focus();
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<nav class="rail-nav" aria-label="Views" bind:this={el} onkeydown={key} data-rail-nav>
  {#each NAV_GROUPS as g (g.id)}
    <div class="rn-group" role="group" aria-labelledby="rn-{g.id}" data-nav-group={g.id}>
      <span class="eyebrow rn-h" id="rn-{g.id}">{g.label}</span>
      <ul class="plain">
        {#each g.views as [id, label] (id)}
          <li><button type="button" class="rn-item" id="view-{id}" data-view={id} aria-current={ui.view === id ? 'page' : undefined} tabindex={ui.view === id ? 0 : -1} onclick={() => go(id)}>{label}</button></li>
        {/each}
      </ul>
    </div>
  {/each}
</nav>
