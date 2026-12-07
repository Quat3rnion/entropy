// SemVer numbers are unbounded. Compare digit strings by length before their ASCII order.
const digits = /^\d+$/;
const order = (a, b) => a < b ? -1 : a > b ? 1 : 0;
function identifier(a, b) {
  const an = digits.test(a), bn = digits.test(b);
  if (an !== bn) return an ? -1 : 1;
  return (an && order(a.length, b.length)) || order(a, b);
}
function parse(version) {
  if (typeof version !== 'string') return null;
  const m = /^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/.exec(version);
  if (!m) return null;
  const core = m.slice(1, 4), pre = m[4]?.split('.') ?? [];
  return [...core, ...pre].some(n => /^0\d+$/.test(n)) ? null : {core, pre};
}
export function compareVersions(left, right) {
  const a = parse(left), b = parse(right);
  if (!a || !b) return null;
  for (let i = 0; i < 3; i++) {
    const cmp = identifier(a.core[i], b.core[i]);
    if (cmp) return cmp;
  }
  if (!a.pre.length || !b.pre.length) return order(!a.pre.length, !b.pre.length);
  for (let i = 0; i < Math.min(a.pre.length, b.pre.length); i++) {
    const cmp = identifier(a.pre[i], b.pre[i]);
    if (cmp) return cmp;
  }
  return order(a.pre.length, b.pre.length);
}

// t_c5c14e97 review: when to check again after a failed update check. A 401 waits for a new sign-in (the old desktop strip did the same);
// a missing endpoint (404) is final; anything else is retried once per interval, not on every poll.
export const RETRY_MS = 5 * 60 * 1000;
export function retryPlan(error, now) {
  if (error?.status === 404) return null;
  if (error?.status === 401) return {afterSignIn: true, at: 0};
  return {afterSignIn: false, at: now + RETRY_MS};
}

// An answered check can still fail: status 'unavailable' means the controller could not reach the release source. Retry it like a failure.
export function resultRetry(result, now) {
  return result?.status === 'unavailable' ? {afterSignIn: false, at: now + RETRY_MS} : null;
}

export function releaseNotes({version, tag, url} = {}) {
  if (!parse(version) || (tag !== version && tag !== 'v' + version)) return '';
  const base = 'https://github.com/Quat3rnion/entropy/releases/tag/';
  return url === base + tag || url === base + encodeURIComponent(tag) ? url : '';
}
