// 2.01: Work → Plans lists agent-drafted plan artifacts; Knowledge → Plans lists handwritten review documents.
// Each list links to the other. The link changes the view through ui.view, so unsaved drafts still ask first (1.07).
// When the change happens, the list that opens takes focus on its heading.
import {ui} from './store.svelte.js';

let pending = '';

export function openPlanList(view) {
  ui.view = view;
  if (ui.view !== view) return false; // an unsaved draft kept the current view
  pending = view;
  return true;
}

export function takePlanListFocus(view) {
  if (pending !== view) return false;
  pending = '';
  return true;
}
