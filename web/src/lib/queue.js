// Provider queues (M7.22): GET /api/queue -> [{provider_id, depth}], POST /api/queue/drain -> {ran, failed}, DELETE /api/queue/:id -> {id, removed}.
// GET reports depths only, not the queued items, so this page cannot offer per-item removal: it has no item id to choose.

/** Rows with a provider name from the loaded provider list. An id the list does not have is shown as the id. */
export function queueRows(depths, providers) {
  const names = new Map((Array.isArray(providers) ? providers : []).map(p => [p.id, p.name || p.id]));
  return (Array.isArray(depths) ? depths : []).filter(r => Number(r?.depth) > 0)
    .map(r => ({provider_id: r.provider_id, name: names.get(r.provider_id) ?? r.provider_id, known: names.has(r.provider_id), depth: Number(r.depth)}));
}

/** One sentence for the drain answer. */
// The controller counts an item as "ran" when it was taken from the queue and handled without an error. A scheduled prompt that finds
// its provider busy again is deferred and queued again, and still counts there, so the text says "processed", not "ran".
export function drainText(r) {
  const ran = r?.ran, failed = r?.failed;
  if (!Number.isFinite(ran) || !Number.isFinite(failed)) return 'The controller did not report what it processed.';
  if (!ran && !failed) return 'Nothing was processed: no queued item had a free slot, or the queues were empty.';
  return `${ran} ${ran === 1 ? 'item' : 'items'} processed, ${failed} failed${failed ? ` and went back to the end of ${failed === 1 ? 'its queue' : 'their queues'}` : ''}. A processed scheduled prompt can be queued again if its provider is still busy.`;
}
