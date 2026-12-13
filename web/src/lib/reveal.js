// 2.03: an editor that opens away from its trigger (below a long list, or above the row) is scrolled into view and gets the
// focus, and Cancel gives the focus back to the control that opened it. A searchable select opens its list on focus, so an
// editor whose first field is one focuses its heading instead (give the heading tabindex="-1").
import {tick} from 'svelte';

/** Text fields that can take the focus without side effects. Combo inputs (role=combobox) are left out on purpose. */
export const FIELDS = 'input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([role=combobox]):not(:disabled):not([readonly]), textarea:not(:disabled):not([readonly]), select:not(:disabled)';

const shown = el => !!el && el.isConnected && el.getClientRects().length > 0;

/** The control that the operator used: the event target when there is one (Safari does not focus a clicked button), else the focused element. */
export function opener(event) {
  const target = event?.currentTarget;
  if (target instanceof HTMLElement) return target;
  const active = typeof document === 'undefined' ? null : document.activeElement;
  return active instanceof HTMLElement && active !== document.body ? active : null;
}

/** After the next render, scroll the editor (an element or its id) to the top of the view and focus the first visible match of
 * the selectors, tried in order. The editor itself gets the focus when nothing matches. */
export async function revealEditor(target, selectors = [FIELDS]) {
  await tick();
  const el = typeof target === 'string' ? document.getElementById(target) : target;
  if (!shown(el)) return null;
  // block 'start' honours the scroll-padding of the page, so the sticky header does not cover the editor.
  el.scrollIntoView({block: 'start'});
  let field = null;
  for (const s of [selectors].flat()) { field = [...el.querySelectorAll(s)].find(shown); if (field) break; }
  (field ?? el).focus({preventScroll: true});
  return field ?? el;
}

/** After the editor closed, give the focus back to the trigger, or to the fallback (an element or a selector) when the trigger
 * is gone. Only a lost focus moves: when the operator already focused something else, it stays there. */
export async function returnFocus(trigger, fallback = null) {
  await tick();
  const active = document.activeElement;
  if (active && active !== document.body && active.isConnected) return null;
  const pick = [trigger, typeof fallback === 'string' ? document.querySelector(fallback) : fallback].find(el => shown(el) && !el.disabled);
  if (!pick) return null;
  pick.focus({preventScroll: true});
  pick.scrollIntoView({block: 'nearest'});
  return pick;
}
