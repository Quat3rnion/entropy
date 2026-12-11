<script module>
  import board from '../../../branding/art/board.svg?no-inline';
  import beacon from '../../../branding/art/beacon.svg?no-inline';
  import chat from '../../../branding/art/chat.svg?no-inline';
  import complete from '../../../branding/art/complete.svg?no-inline';
  import inbox from '../../../branding/art/inbox.svg?no-inline';
  import plans from '../../../branding/art/plans.svg?no-inline';
  import search from '../../../branding/art/search.svg?no-inline';
  import sessions from '../../../branding/art/sessions.svg?no-inline';

  const images = {board, beacon, chat, complete, inbox, plans, search, sessions};
</script>

<script>
  let {name} = $props();
</script>

<img src={images[name]} width="360" height="240" alt="" />

<style>
  img { display: block; width: min(100%, clamp(108px, 15vw, 156px)); height: auto; margin: 0 auto var(--gap-in); }
  :global(.empty.left) > img { margin-inline-start: 0; }
  :global(.chat-empty) > img { margin: 0; }
</style>
