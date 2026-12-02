<script>
  import Readiness from './Readiness.svelte';
  import {ui, focusProjects} from '../lib/store.svelte.js';
  let {text = ''} = $props();
</script>

<Readiness variant="inline" why="Nothing is open yet. These steps get the controller ready." />
<section class="panel" aria-labelledby="np-h"><div class="empty">
  <h2 id="np-h">No project open</h2>
  <p>{text} Choose a project in the Projects list in the left sidebar, or create, enroll or clone one on the Projects page.</p>
  <div class="cluster" style="justify-content:center"><button class="btn small primary" onclick={focusProjects}>Go to the project list</button><button class="btn small" onclick={() => (ui.view = 'projects')}>Open the Projects page</button></div>
</div></section>
