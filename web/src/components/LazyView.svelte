<script>
  // 3.08: renders a page that loads on demand (lib/lazyView.js). While the code downloads it shows the panel skeleton. When the download
  // fails it says so and offers Try again and Reload panel. Neither repeats an earlier action: Try again only fetches the page code, and
  // Reload panel asks before it discards unsaved edits, then opens the same address (view, project and card are in the URL).
  import {tick} from 'svelte';
  import PanelSkeleton from './PanelSkeleton.svelte';
  import {cachedView, loadView, chunkProblem} from '../lib/lazyView.js';
  import {leaveDrafts} from '../lib/unsaved.js';
  let {load, label, ...rest} = $props();
  let Page = $state(cachedView(load)), failed = $state(''), loading = $state(false), box = $state();
  let attempt = 0;
  async function start() {
    // The error stays in place while a retry runs, so the focused Try again button is not removed under the pointer or keyboard.
    const mine = ++attempt, hadFocus = !!box?.contains(document.activeElement);
    loading = true;
    try {
      const component = await loadView(load);
      if (mine !== attempt) return;
      Page = component; failed = '';
      // The retry button is gone now; give focus to the page region instead of dropping it on <body>.
      if (hadFocus) tick().then(() => document.getElementById('main')?.focus());
    } catch {
      if (mine === attempt) failed = chunkProblem(typeof navigator === 'undefined' || navigator.onLine !== false);
    } finally { if (mine === attempt) loading = false; }
  }
  if (!Page) start();
  function reload() { if (leaveDrafts()) location.reload(); }
</script>

{#if Page}<Page {...rest} />
{:else if failed}
  <div class="note bad chunk-fail" role="alert" data-chunk-error bind:this={box}>
    <p><b>{label} did not load.</b> {failed} No action was sent again. Check the connection to the controller, then try again.</p>
    <span class="cluster">
      <!-- aria-disabled, not disabled: a disabled button drops the keyboard focus while the retry runs. -->
      <button class="btn small primary" onclick={() => { if (!loading) start(); }} aria-disabled={loading} data-chunk-retry>{loading ? 'Trying again…' : 'Try again'}</button>
      <button class="btn small" onclick={reload} data-chunk-reload>Reload panel</button>
      {#if rest.mini}<button class="btn small" onclick={rest.oncollapse}>Collapse chat</button>{/if}
    </span>
  </div>
{:else}<PanelSkeleton label="Loading {label}…" />{/if}

<style>
  .chunk-fail { display: grid; gap: var(--s-2); }
  .chunk-fail p { margin: 0; overflow-wrap: anywhere; }
</style>
