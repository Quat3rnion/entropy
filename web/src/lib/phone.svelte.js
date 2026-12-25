// The phone layout of the panel: the breakpoint that style.css uses, and a phone with little height (an open keyboard).
import {MediaQuery} from 'svelte/reactivity';
const narrow = new MediaQuery('(max-width: 760px)'), low = new MediaQuery('(max-width: 760px) and (max-height: 600px)');
export const phone = {
  get narrow() { return narrow.current; },
  get low() { return low.current; }
};
