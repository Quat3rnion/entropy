// 5.03: a component that shows a refused write next to its own control takes the reason out of the global
// failure banner, so the controller's reason appears once. The receipt list still records the failure.
import {ui} from './store.svelte.js';

export function takeFailure() {
  const message = ui.failure;
  ui.failure = '';
  return message;
}
