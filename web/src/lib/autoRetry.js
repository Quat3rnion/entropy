// Automatic retry of blocked cards (project setting auto_retry). No network, no DOM.

/** What one settings read says about automatic retry: 'loading', 'unavailable', 'unsupported' or 'ready'.
 * A controller that knows the setting always reports it, so a missing field is an older controller, never "off". */
export function autoRetryState(settings, readFailed = false) {
  if (!settings) return readFailed ? 'unavailable' : 'loading';
  if (settings.auto_retry === undefined) return 'unsupported';
  return typeof settings.auto_retry === 'boolean' ? 'ready' : 'unavailable';
}

/** The PATCH body. It names this setting only: auto_retry_mark belongs to the controller, which refuses it. */
export const autoRetryBody = on => ({auto_retry: on});
