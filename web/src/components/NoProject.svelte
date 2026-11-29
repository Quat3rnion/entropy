<script>
  import {focusProjects} from '../lib/store.svelte.js';
  let {text = ''} = $props();
</script>

<section class="panel" aria-labelledby="np-h"><div class="empty">
  <h2 id="np-h">No project open</h2>
  <p>{text} Choose a project in the Projects list in the left sidebar, or create, enroll or clone one there.</p>
  <button class="btn small primary" onclick={focusProjects}>Go to the project list</button>
</div></section>
