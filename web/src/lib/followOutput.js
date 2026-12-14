import {tick} from 'svelte';
import {atBottom} from './chatstream.js';

// The second argument in the tuple invalidates the action on output changes,
// not on unrelated DOM changes such as opening a tool's details.
export function followOutput(node, [run]) {
  const disclosure = node.closest('details');
  let following = true;
  function follow() {
    if (following && node.clientHeight) node.scrollTop = node.scrollHeight;
  }
  function scroll() {
    if (node.clientHeight) following = atBottom(node, 2);
  }
  function toggle() {
    if (disclosure.open) { following = true; follow(); }
  }
  node.addEventListener('scroll', scroll);
  disclosure?.addEventListener('toggle', toggle);
  follow();
  return {
    update([next]) {
      if (run !== next) { run = next; following = true; }
      // Child components can still be rendering the new snapshot.
      tick().then(follow);
    },
    destroy() {
      node.removeEventListener('scroll', scroll);
      disclosure?.removeEventListener('toggle', toggle);
    }
  };
}
