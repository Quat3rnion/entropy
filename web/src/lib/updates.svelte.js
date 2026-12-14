import {version as panelVersion} from '../../package.json';
import {api} from './api.js';
import {bridge} from './desktop.svelte.js';
import {need, ui} from './store.svelte.js';
import {compareVersions, releaseNotes, retryPlan, resultRetry} from './updates.js';

export {panelVersion};
const check = $state({started: false, busy: false, result: null, error: '', retry: null});
export const connected = () => !!ui.health && !ui.health.error;

// Called by the shell, not a view or the five-second poll. If the session starts
// disconnected or signed out, wait for a healthy controller and a permitted GET.
// A failed check sets a retry plan: after a 401 the check runs again once the operator is signed in (the shell calls this again when the
// sign-in gate opens); after another failure it runs again on the next interval (ui.now ticks, so the shell effect re-evaluates).
export function startUpdateCheck() {
  const r = check.retry;
  const due = !check.started || (r && !r.afterSignIn && ui.now >= r.at) || (r?.afterSignIn && !!ui.auth.principal);
  if (due && connected() && (!ui.auth.error || ui.auth.absent) && !need('GET', '/updates')) void checkUpdates();
}

export async function checkUpdates(manual = false) {
  const method = manual ? 'POST' : 'GET', path = manual ? '/updates/check' : '/updates';
  if (check.busy || !connected() || need(method, path)) return;
  check.started = true;
  check.busy = true;
  check.error = '';
  check.retry = null;
  try {
    const data = await api(path, {method});
    if (!['ok', 'unavailable'].includes(data?.status)) throw new Error();
    check.result = data;
    check.retry = resultRetry(data, Date.now());
  } catch (e) {
    check.retry = retryPlan(e, Date.now());
    check.error = e?.status === 404 ? 'This controller does not support update checks.'
      : 'Could not read the update check from the controller.';
  } finally {
    check.busy = false;
  }
}

// The desktop app reports its own installed version through the window bridge. It is compared with the same controller check as
// the panel, so the header badge replaces the old native update strip without a second update client (t_c5c14e97).
export const desktopVersion = typeof bridge?.version === 'string' ? bridge.version : '';
export function desktopUpdate() { return desktopVersion ? panelUpdate(desktopVersion) : null; }

export function showUpdates() {
  ui.view = 'settings'; ui.cc = 'updates'; ui.rail = false;
  // Settings can load after the next tick. The desktop badge stays mounted while it loads.
  if (ui.view === 'settings') ui.ccFocus = {section: 'updates', opener: document.activeElement};
}

export function panelUpdate(installed = panelVersion) {
  const result = check.result, release = result?.release;
  const checked = typeof result?.checked_at === 'string' ? Date.parse(result.checked_at) : NaN;
  const notes = release ? releaseNotes(release) : '';
  const cmp = compareVersions(release?.version, installed);
  const offline = ui.health && !connected();
  const denied = need('GET', '/updates');
  const accessUnknown = !check.started && ui.auth.error && !ui.auth.absent;
  const failed = check.error || offline || denied || accessUnknown || result?.status === 'unavailable';
  const stale = !!result && (!Number.isFinite(checked) || ui.now - checked >= 86400000);
  const newer = !check.busy && !failed && !stale && cmp === 1 && !!notes;
  let status = 'Not checked', tone = 'unknown';
  if (check.busy) status = 'Checking…';
  else if (failed) { status = 'Check unavailable'; tone = 'warn'; }
  else if (stale) status = 'Last known result';
  else if (newer) { status = 'Update available'; tone = 'info'; }
  else if (cmp !== null && notes) { status = 'No newer release at last check'; tone = 'ok'; }
  else if (result) status = release ? 'Release not verified' : 'No release reported';
  const message = check.error || (offline ? 'The controller is offline.' : '') ||
    (accessUnknown ? 'Automatic check skipped because controller access could not be confirmed.' : '') ||
    (result?.status === 'unavailable' ? 'The controller could not check GitHub for a release.' : '');
  return {busy: check.busy, newer, status, tone, message, cached: !!failed || stale, checked, release: denied ? null : release, notes};
}
