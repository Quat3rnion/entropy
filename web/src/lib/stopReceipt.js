// Receipt text for a committed stop. A failed resource cleanup stays a
// warning: the stop is committed, the request is never repeated, and ticket
// cancellation is an Admin action under Resources.
export function stopCleanupWarning(receipt) {
  const cleanup = receipt?.cleanup;
  if (!cleanup || cleanup.state !== 'failed') return '';
  const reason = typeof cleanup.error === 'string' && cleanup.error ? `: ${cleanup.error}` : '';
  return `Resource cleanup failed${reason}. Inspect Resources in Control Center; cancelling a ticket needs an Admin.`;
}

export function stopReceiptMessage(receipt, success) {
  const warning = stopCleanupWarning(receipt);
  return warning ? `${success} ${warning}` : success;
}