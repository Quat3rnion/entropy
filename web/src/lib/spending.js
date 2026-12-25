const currency = new Intl.NumberFormat('en-US', {
  style: 'currency', currency: 'USD', minimumFractionDigits: 2, maximumFractionDigits: 8
});
const lowerBoundCurrency = new Intl.NumberFormat('en-US', {
  style: 'currency', currency: 'USD', minimumFractionDigits: 2, maximumFractionDigits: 8, roundingMode: 'trunc'
});
const ZERO = lowerBoundCurrency.format(0);
export const usd = n => currency.format(n);
export function meterSpendingPath(project, session) {
  if (session) return `/sessions/${encodeURIComponent(session)}/spending`;
  if (project) return `/projects/${encodeURIComponent(project)}/spending/chat`;
  return '';
}

export function childEditWarning(row, once) {
  if (row?.unsaved_child_edits) return "This child's unsaved edits will be discarded.";
  if (once) return '';
  const n = row?.paused_children_with_edits ?? 0;
  if (n === 1) return "This child's unsaved edits will be discarded if the new limit releases it.";
  return n > 1 ? `Unsaved edits from ${n} paused children will be discarded if the new limit releases them.` : '';
}

export function spendingEditWarning(row, once) {
  const child = childEditWarning(row, once);
  const n = row?.paused_attempts_with_edits ?? 0;
  const attempts = n === 1 ? "This attempt's unsaved edits will be discarded."
    : n > 1 ? `Unsaved edits from ${n} paused attempts will be discarded.` : '';
  return [child, attempts].filter(Boolean).join(' ');
}

export function spendLabel(spend) {
  if (!spend || !Number.isFinite(spend.known_usd)) return '';
  const known = spend.known_usd > 0 && spend.known_usd < 0.00000001
    ? 'less than $0.00000001' : usd(spend.known_usd);
  const n = spend.unpriced_calls;
  if (n > 0) {
    const missing = `${n} ${n === 1 ? 'call' : 'calls'} unpriced`, floor = lowerBoundCurrency.format(spend.known_usd);
    // A lower bound of zero says nothing about the cost, so only the count of calls without a price is shown.
    return floor === ZERO ? missing : `at least ${floor}, ${missing}`;
  }
  return spend.priced_calls > 0 ? known : '';
}

/** One sentence about the recorded cost, for the detail behind a short label. */
export function spendDetail(spend) {
  const label = spendLabel(spend), n = spend?.unpriced_calls;
  if (!label) return '';
  if (!(n > 0)) return `The recorded cost is ${label}.`;
  const missing = `${n} ${n === 1 ? 'call has' : 'calls have'} no price.`;
  return label.startsWith('at least') ? `The recorded cost is at least ${lowerBoundCurrency.format(spend.known_usd)}: ${missing}` : `The cost is unknown: ${missing}`;
}

export function limitProblem(text, cap = null) {
  text = String(text ?? '').trim();
  if (!text) return '';
  const n = Number(text);
  if (!/^(?:\d+(?:\.\d*)?|\.\d+)(?:e[+-]?\d+)?$/i.test(text) || !Number.isFinite(n)) {
    return 'Enter a nonnegative USD amount, or leave the limit blank.';
  }
  if (cap != null && n > cap) return `Enter an amount no greater than the parent’s remaining budget (${usd(cap)}).`;
  return '';
}

const amount = s => String(s ?? '').trim() === '' ? null : Number(s);
export function limitPayload(total, daily, block) {
  return daily === undefined ? {limit_usd: amount(total)}
    : {limit_usd: amount(total), daily_limit_usd: amount(daily), block_unpriced: block};
}
