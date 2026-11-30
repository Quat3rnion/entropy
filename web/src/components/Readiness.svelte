<script>
  // "Get started" checklist from GET /api/readiness. The controller decides which steps are done; this page only shows them and links each one to the place that does it.
  // variant "card" is the dismissible card in the sidebar, shown until the required steps are done; "inline" is the full list on an empty Board or Chat.
  import {ui, goTo, dismissReadiness} from '../lib/store.svelte.js';
  import {readinessView, readinessTarget} from '../lib/catalog.js';
  let {variant = 'inline', why = '', compact = false} = $props();
  const v = $derived(readinessView(ui.readiness));
  const openIds = $derived(v.steps.filter(s => !s.done && !s.optional).map(s => s.id));
  const hidden = $derived(variant === 'card' && ui.readyDismissed === [...openIds].sort().join(','));
  const show = $derived(v.known && !v.ready && !hidden);
</script>

{#if show}
  <section class="gs gs-{variant}" aria-labelledby="rd-{variant}" data-readiness={variant}>
    <header class="between"><h2 id="rd-{variant}" class="eyebrow">Get started <span class="count" data-ready-count>{v.done} of {v.steps.length}</span></h2>
      {#if variant === 'card'}<button class="btn small ghost" onclick={() => dismissReadiness(openIds)} aria-label="Dismiss the Get started card">Dismiss</button>{/if}</header>
    {#if why}<p class="hint xs" data-ready-why>{why}</p>{/if}
    {#if compact && v.next}<p class="ready-next xs" data-ready-next><span>Next: <b>{v.next.title}</b>.</span> {#if readinessTarget(v.next.view)}<button class="btn small" onclick={() => goTo(v.next.view)} aria-label="{v.next.title}: open {readinessTarget(v.next.view).label}">Open {readinessTarget(v.next.view).label}</button>{/if}</p>{/if}
    {#if compact}<details class="disclosure"><summary>All steps</summary><div class="dbody">{@render steps()}</div></details>{:else}{@render steps()}{/if}
  </section>
{/if}

{#snippet steps()}
    <ol class="plain ready-steps">
      {#each v.steps as s (s.id)}
        {@const t = readinessTarget(s.view)}
        <li data-ready-step={s.id} data-done={String(s.done)} title={variant === 'card' ? s.detail : undefined}>
          <span class="badge" data-tone={s.done ? 'ok' : s.optional ? 'unknown' : 'warn'}><span class="shape" aria-hidden="true"></span>{s.done ? 'done' : s.optional ? 'optional' : 'to do'}</span>
          <span class="gs-t"><b>{s.title}</b>{#if variant !== 'card'}<span class="faint xs block">{s.detail}</span>{/if}</span>
          {#if !s.done && t}<button class="btn small" onclick={() => goTo(s.view)} aria-label="{s.title}: open {t.label}">Open {t.label}</button>{/if}
        </li>
      {/each}
    </ol>
{/snippet}
