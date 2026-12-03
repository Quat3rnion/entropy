// Provider queues (M7.22, items M7.29): GET /api/queue -> [{provider_id, depth, items}], POST /api/queue/drain -> {ran, failed},
// DELETE /api/queue/:id -> {id, removed}. items (controller 82cfdfa or later) are [{id, provider_id, kind, target_id, project_id, enqueued_at}],
// oldest first, which is the drain order. An older controller sends depths only: then items is null and no single item can be cancelled.
import {targetOf} from './settings.js';

const short = id => (id ? String(id).replace(/^(prj|card|sch|ses)-/, '').slice(0, 8) : '');
const excerpt = (s, max = 60) => { const t = String(s ?? '').replace(/\s+/g, ' ').trim(); return t.length > max ? t.slice(0, max - 1) + '\u2026' : t; };

/** Rows with a provider name from the loaded provider list. An id the list does not have is shown as the id. items is null when not sent. */
export function queueRows(depths, providers) {
  const names = new Map((Array.isArray(providers) ? providers : []).map(p => [p.id, p.name || p.id]));
  return (Array.isArray(depths) ? depths : []).filter(r => Number(r?.depth) > 0 || (Array.isArray(r?.items) && r.items.length))
    .map(r => ({provider_id: r.provider_id, name: names.get(r.provider_id) ?? r.provider_id, known: names.has(r.provider_id), depth: Number(r.depth) || 0,
      items: Array.isArray(r.items) ? r.items.filter(i => i && typeof i.id === 'string' && i.id) : null}));
}

/** Projects whose card lists the item names need: card items, and schedules that run a card (the schedule's project). */
export function cardProjects(rows, schedules) {
  const out = new Set(), sched = Array.isArray(schedules) ? schedules : [];
  for (const i of (Array.isArray(rows) ? rows : []).flatMap(r => r.items ?? [])) {
    if (i.kind === 'card' && i.project_id) out.add(i.project_id);
    else if (i.kind === 'schedule') { const s = sched.find(x => x?.id === i.target_id); if (s && targetOf(s)?.type === 'card') out.add(s.project_id || i.project_id); }
  }
  return [...out].filter(Boolean);
}

/**
 * One queued item as the page shows it. ctx: {schedules: array or null (null: not loaded), cards: Map card id -> title, projectName(id)}.
 * name is never a raw id: when the title is not known, it says what is missing and the id goes to ref.
 */
export function queueItem(item, ctx = {}) {
  const kind = String(item?.kind ?? ''), id = String(item?.target_id ?? '');
  const cards = ctx.cards instanceof Map ? ctx.cards : new Map();
  const cardName = cid => cards.get(cid) || 'A card whose title is not loaded';
  let kindLabel = kind || 'item', name, ref = id, missing = false;
  if (kind === 'schedule') {
    const s = Array.isArray(ctx.schedules) ? ctx.schedules.find(x => x?.id === id) : undefined;
    const tgt = s ? targetOf(s) : null;
    if (tgt?.type === 'prompt') { kindLabel = 'scheduled prompt'; name = `\u201c${excerpt(tgt.text) || 'empty prompt'}\u201d`; }
    else if (tgt?.type === 'card') { kindLabel = 'scheduled card'; name = cardName(tgt.id); ref = tgt.id; missing = !cards.has(tgt.id); }
    else { kindLabel = 'schedule'; missing = true; name = ctx.schedules === null || ctx.schedules === undefined ? 'A schedule (the schedule list is not loaded)' : s ? 'A schedule with no target' : 'A schedule that no longer exists'; }
  } else if (kind === 'card' || kind === 'card_phase') {
    if (kind === 'card_phase') kindLabel = 'card phase';
    name = cardName(id); missing = !cards.has(id);
  }
  else { name = kind ? `A ${kind} item` : 'A queued item of unknown kind'; missing = true; }
  const pid = String(item?.project_id ?? '');
  return {id: item.id, kind, kindLabel, name, ref: short(ref), refFull: ref, missing, projectId: pid, project: pid ? (ctx.projectName?.(pid) || short(pid)) : 'no project', at: item?.enqueued_at ?? null};
}

/** Cards loaded per project (GET /api/projects/:id/cards) as one Map id -> title. */
export function cardTitles(lists) {
  const m = new Map();
  for (const l of Array.isArray(lists) ? lists : []) for (const c of Array.isArray(l) ? l : []) if (c?.id && c.title) m.set(c.id, c.title);
  return m;
}

/** The outcome of DELETE /api/queue/:id. */
export const cancelText = (r, name) => (r?.removed === false ? `${name} was no longer queued: it had already run or been removed.` : `Cancelled ${name}.`);

/** One sentence for the drain answer. */
// The controller counts an item as "ran" when it was taken from the queue and handled without an error. A scheduled prompt that finds
// its provider busy again is deferred and queued again, and still counts there, so the text says "processed", not "ran".
export function drainText(r) {
  const ran = r?.ran, failed = r?.failed;
  if (!Number.isFinite(ran) || !Number.isFinite(failed)) return 'The controller did not report what it processed.';
  if (!ran && !failed) return 'Nothing was processed: no queued item had a free slot, or the queues were empty.';
  return `${ran} ${ran === 1 ? 'item' : 'items'} processed, ${failed} failed${failed ? ` and went back to the end of ${failed === 1 ? 'its queue' : 'their queues'}` : ''}. A processed scheduled prompt can be queued again if its provider is still busy.`;
}
