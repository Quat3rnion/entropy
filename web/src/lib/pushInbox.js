// 4.06: where a notification click may go. The worker only knows its own location; a push payload never names a URL,
// and there is no top-level Notifications view — the inbox is a Control Center section.
import {CC_SECTIONS} from './settingsSections.js';

export const INBOX_SECTION = 'notifications';

// The sign-in-safe deep link for the inbox, built only from the worker's own location: same origin, known section id.
export function inboxLink(workerHref) {
  const url = new URL('../', workerHref);
  url.searchParams.set('view', 'settings');
  url.searchParams.set('cc', INBOX_SECTION);
  return url.href;
}

// A click uses an app window that is already open (focus it and ask it to show the inbox) or opens the deep link.
// Windows of other origins are never touched.
export function clickTarget(windows, workerHref) {
  const root = new URL('../', workerHref);
  const open = windows.find(client => {
    const url = new URL(client.url);
    return url.origin === root.origin && url.pathname === root.pathname;
  });
  return open ? {action: 'focus', client: open} : {action: 'open', url: inboxLink(workerHref)};
}

// The Control Center section a startup address asks for, or null when absent or unknown.
export function sectionFromSearch(search) {
  const cc = new URLSearchParams(search).get('cc');
  return CC_SECTIONS.some(s => s.id === cc) ? cc : null;
}
