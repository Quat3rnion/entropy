<script>
  // Assistant answer text (M7.31): Markdown, with each closed ```openui-lang fence drawn as an interface block in place. A fence that is
  // still streaming stays Markdown until it closes. onaction sends a Button's message (chat only); elsewhere the block is display only.
  // answered: the operator's next recorded message; a block that it answers takes no more actions.
  // asked: the controller asked the agent to correct this reply, so a failed block needs only a short line.
  import Markdown from './Markdown.svelte';
  import OpenUI from './OpenUI.svelte';
  import {splitOpenUI} from '../lib/openui.js';
  let {text = '', label = 'assistant message', copy = false, compact = false, onaction = null, disabled = false, answered = '', asked = false} = $props();
  const parts = $derived(splitOpenUI(text));
  const plain = $derived(!parts.some(p => p.kind === 'openui'));
</script>

{#if plain}<Markdown {text} {label} {copy} {compact} />
{:else}
  <div class="answer-parts">
    {#each parts as p, i (i)}
      {#if p.kind === 'md'}<Markdown text={p.text} {label} {copy} {compact} />
      {:else}<OpenUI source={p.source} {onaction} {disabled} {answered} {asked} label="Interface block {i + 1} of the {label}" />{/if}
    {/each}
  </div>
{/if}
