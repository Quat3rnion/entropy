// Desktop title bar helpers (t_c5c14e97). The Linux desktop app has no OS title bar: it gives the panel a read-only
// `window.entropyDesktop` bridge with window commands only, and the header becomes the title bar. A normal browser has no bridge,
// so none of this runs there. The native side accepts the commands only from the configured controller origin.

export const EDGES = ['n', 'e', 's', 'w', 'ne', 'nw', 'se', 'sw'];
export const STATE_EVENT = 'entropy-desktop-state';
const COMMANDS = ['drag', 'minimize', 'toggleMaximize', 'close', 'resize'];

// Elements that keep their own pointer behaviour inside the title bar. Everything else in the header is a drag region.
const INTERACTIVE = 'button, a[href], input, select, textarea, label, summary, details, [role=button], [role=group], [role=menu], [role=menuitem], [role=tab], [role=tablist], [role=combobox], [role=listbox], [role=option], [contenteditable=""], [contenteditable=true], [tabindex]:not([tabindex="-1"]), [data-no-drag]';

/** The desktop bridge, or null in a normal browser or when the object does not have the expected shape. */
export function bridgeOf(win) {
  const b = win?.entropyDesktop;
  return b && b.desktop === true && COMMANDS.every(k => typeof b[k] === 'function') ? b : null;
}

/** True when a press on this element may move the window: empty header space, the brand and plain text, not a control. */
export function isDragTarget(target) {
  return !!target && typeof target.closest === 'function' && !target.closest(INTERACTIVE);
}

/** The title bar state from a native state event: true only after the desktop app turned its own title bar off. */
export function titleBarOf(event) {
  return typeof event?.detail?.titleBar === 'boolean' ? event.detail.titleBar : null;
}

/** True when a maximize state event has a usable payload. */
export function maximizedOf(event) {
  return typeof event?.detail?.maximized === 'boolean' ? event.detail.maximized : null;
}

// Pointer handling for a drag region. A double press toggles maximize. A single press only arms the drag: the move starts after the
// pointer travels a few pixels with the primary button held, so a double-click is not swallowed by the window manager's move grab.
export function titlebarPointer(bridge, threshold = 3) {
  let armed = null;
  return {
    down(e) {
      armed = null;
      if (e.button !== 0 || !isDragTarget(e.target)) return 'none';
      e.preventDefault?.();
      if (e.detail >= 2) { bridge.toggleMaximize(); return 'toggle'; }
      armed = {x: e.clientX, y: e.clientY};
      return 'armed';
    },
    move(e) {
      if (!armed) return 'none';
      if (!(e.buttons & 1)) { armed = null; return 'none'; }
      if (Math.abs(e.clientX - armed.x) + Math.abs(e.clientY - armed.y) < threshold) return 'armed';
      armed = null;
      bridge.drag();
      return 'drag';
    },
    up() { armed = null; },
  };
}

/** A press on a resize band starts a native edge resize. Bands are not active while the window is maximized. */
export function resizePress(bridge, edge, e, maximized) {
  if (e.button !== 0 || maximized || !EDGES.includes(edge)) return false;
  e.preventDefault?.();
  bridge.resize(edge);
  return true;
}
