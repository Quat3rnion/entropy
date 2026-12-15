<script>
  import {tick, untrack} from 'svelte';
  import {VirtualRows} from '../lib/virtualRows.js';

  // The parent constrains the height. estimate includes row padding. Provide
  // a scrollRoot selector to suspend clipped lists in a horizontal scroller.
  let {items, children, empty, key = item => item.id, estimate = 80, overscan = 4,
    pin, scrollRoot, register, tableHead, columns, isGroup = () => false,
    class: className = '', ...attrs} = $props();
  const rows = new VirtualRows();
  const smallTable = $derived(tableHead && items.length <= 30);
  let list, observer;
  let view = $state.raw({items: [], after: 0});
  let visible = $state(false), focused = $state(), pending = $state();
  let height = 0, top = 0, correction = 0;

  function render() {
    const buffer = smallTable ? rows.keys.length : overscan;
    view = rows.window(top, visible ? height : 0, buffer, [pin, focused, pending]);
  }

  // Set scrollTop after Svelte installs the new spacers, not against the old
  // scroll extent. Ignore a stale correction if the user already scrolled.
  function restore(anchor) {
    top = Math.min(rows.restore(anchor), Math.max(0, rows.offset(rows.keys.length) - height));
    render();
    const current = ++correction;
    tick().then(() => {
      if (list && current === correction && Math.abs(list.scrollTop - top) >= 0.5) list.scrollTop = top;
    });
  }

  $effect.pre(() => {
    const keys = items.map(item => key(item)), size = estimate;
    untrack(() => {
      const anchor = rows.anchor(top);
      rows.reset(keys, size);
      if (!rows.indices.has(focused)) focused = undefined;
      restore(anchor);
    });
  });
  $effect.pre(() => { render(); });
  $effect(() => register?.(focusKey));

  function mount(node) {
    list = node;
    const head = node.querySelector('thead');
    function resize() {
      const inset = head?.offsetHeight ?? 0;
      height = Math.max(0, node.clientHeight - inset);
      if (head) node.style.scrollPaddingTop = `${inset}px`;
    }
    resize();
    const root = scrollRoot && node.closest(scrollRoot);
    const intersection = root && new IntersectionObserver(([entry]) => {
      visible = entry.isIntersecting;
    }, {root});
    if (intersection) intersection.observe(node);
    else visible = true;
    observer = new ResizeObserver(entries => {
      const anchor = rows.anchor(node.scrollTop);
      let changed = false;
      for (const {target, borderBoxSize} of entries) {
        if (target === node || target === head) {
          resize();
          changed = true;
        } else if (node.contains(target)) {
          const size = borderBoxSize?.[0]?.blockSize ?? target.getBoundingClientRect().height;
          if (rows.measure(rows.keys[Number(target.dataset.index)], size)) changed = true;
        }
      }
      if (changed) restore(anchor);
    });
    observer.observe(node);
    if (head) observer.observe(head);
    return () => { intersection?.disconnect(); observer.disconnect(); list = null; };
  }

  function measure(node) {
    observer.observe(node, {box: 'border-box'});
    return () => observer.unobserve(node);
  }

  async function focusKey(id) {
    const index = rows.indices.get(id);
    if (!list || index === undefined) return;
    pending = id;
    await tick();
    if (!list || pending !== id) return;
    const button = list.querySelector(`[data-index="${rows.indices.get(id)}"] button`);
    button?.focus({preventScroll: true});
    button?.scrollIntoView({block: 'nearest', inline: 'nearest'});
    pending = undefined;
  }

  function arrow(event, index) {
    if (event.defaultPrevented || !['ArrowUp', 'ArrowDown'].includes(event.key)) return;
    event.preventDefault();
    const step = event.key === 'ArrowDown' ? 1 : -1;
    let next = index + step;
    while (items[next] && isGroup(items[next])) next += step;
    if (items[next]) focusKey(rows.keys[next]);
  }
  function scroll(e) { correction++; top = e.currentTarget.scrollTop; render(); }
</script>

{#if tableHead}
  <div class="virtual-list {className}" class:windowed={!smallTable} {...attrs} {@attach mount} onscroll={scroll}
    onfocusin={event => focused = rows.keys[Number(event.target.closest('tr')?.dataset.index)]}
    onfocusout={() => focused = undefined}>
    <table class="data stackable" aria-rowcount={items.length + 1}>
      {@render tableHead()}
      <tbody>
        {#each view.items as row (row.key)}
          {#if row.before}{@render spacer(row.before)}{/if}
          {@render children(items[row.index], row.index, event => arrow(event, row.index), measure)}
        {/each}
        {#if view.after}{@render spacer(view.after)}{/if}
      </tbody>
    </table>
  </div>
{:else}
<!-- A suspended column needs a tab stop to bring its first visible row back into the keyboard sequence. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<ul class="virtual-list {className}" {...attrs} {@attach mount}
  onscroll={scroll}
  tabindex={!visible && items.length && !focused ? 0 : undefined}
  onfocus={e => { if (e.target === list && items.length) focusKey(rows.keys[rows.countBefore(top)]); }}>
  {#each view.items as row (row.key)}
    {#if row.before}<li class="spacer" aria-hidden="true" style:height="{row.before}px"></li>{/if}
    <li class="virtual-row" data-index={row.index} aria-posinset={row.index + 1} aria-setsize={items.length}
      onfocusin={() => focused = row.key} onfocusout={() => focused = undefined} {@attach measure}>
      {@render children(items[row.index], row.index, event => arrow(event, row.index))}
    </li>
  {/each}
  {#if view.after}<li class="spacer" aria-hidden="true" style:height="{view.after}px"></li>{/if}
  {#if !items.length}{@render empty?.()}{/if}
</ul>
{/if}

{#snippet spacer(size)}
  <tr class="spacer" aria-hidden="true"><td colspan={columns} style:height="{size}px"></td></tr>
{/snippet}

<style>
  .virtual-list { display: block; overflow-y: auto; overflow-anchor: none; scrollbar-width: thin; }
  .virtual-row { padding-bottom: var(--row-gap, 0); }
  .spacer { pointer-events: none; }
  table.data tr.spacer, table.data tr.spacer td { padding: 0; border: none; }
  @media (max-width: 640px) {
    .virtual-list.table-wrap.windowed { max-height: 68dvh; }
  }
</style>
