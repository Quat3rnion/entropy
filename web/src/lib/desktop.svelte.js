import {bridgeOf, maximizedOf, titleBarOf, titlebarPointer, STATE_EVENT} from './desktop.js';

// The desktop bridge is read once: the desktop app injects it before the panel scripts run. In a browser it is null.
export const bridge = typeof window !== 'undefined' ? bridgeOf(window) : null;
// titleBar is true only after the desktop app confirms that it turned the OS title bar off for this page. Until then (and again after
// the app turns it back on) the panel draws no caption buttons, drag region or resize bands.
export const desktop = $state({maximized: !!bridge?.maximized, titleBar: !!bridge?.titleBar});

if (bridge) {
  window.addEventListener(STATE_EVENT, e => {
    const m = maximizedOf(e), t = titleBarOf(e);
    if (m !== null) desktop.maximized = m;
    if (t !== null) desktop.titleBar = t;
    if (desktop.titleBar) document.documentElement.dataset.desktop = ''; else delete document.documentElement.dataset.desktop;
  });
  // This panel draws a working title bar: ask the app to remove the OS one. An older panel never asks, so it keeps the OS title bar.
  if (typeof bridge.setTitleBar === 'function') bridge.setTitleBar(true);
}

/** Svelte action: the element becomes a title bar drag region (empty space only) while the panel owns the title bar. */
export function titlebar(node) {
  if (!bridge) return;
  const p = titlebarPointer(bridge);
  const down = e => { if (desktop.titleBar) p.down(e); };
  node.addEventListener('mousedown', down);
  window.addEventListener('mousemove', p.move);
  window.addEventListener('mouseup', p.up);
  return {destroy() { node.removeEventListener('mousedown', down); window.removeEventListener('mousemove', p.move); window.removeEventListener('mouseup', p.up); }};
}
