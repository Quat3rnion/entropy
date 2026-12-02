// Attachment records for chat images and files (M7.32): GET /api/attachments/:id, read once per ID and shared by every message that names it.
// A 404 means the file is gone ("attachment no longer available"); any other failure keeps the controller's text and is tried again next time.
import {api} from './api.js';
import {attachmentId, attachmentRecordPath} from './images.js';

const cache = new Map(); // id -> Promise<{id, rec} | {id, missing: true} | {id, error}>

/** One record. Resolves to {id, rec}, {id, missing: true} (404 or an unsafe ID) or {id, error} with the controller's text. */
export function attachmentRecord(id) {
  const safe = attachmentId(id);
  if (!safe) return Promise.resolve({id: String(id ?? ''), missing: true});
  const hit = cache.get(safe); if (hit) return hit;
  const p = api(attachmentRecordPath(safe)).then(rec => ({id: safe, rec}), e => {
    if (e?.status === 404) return {id: safe, missing: true};
    cache.delete(safe); return {id: safe, error: e?.message ?? String(e)};
  });
  cache.set(safe, p);
  return p;
}

/** Several records at once (requests run together); results keep the order of ids. */
export const attachmentRecords = ids => Promise.all((Array.isArray(ids) ? ids : []).map(attachmentRecord));

/** Seed the cache with records this page already holds (an upload answer), so a sent message does not read them again. */
export function rememberRecords(recs) {
  for (const r of Array.isArray(recs) ? recs : []) { const id = attachmentId(r?.id); if (id && !cache.has(id)) cache.set(id, Promise.resolve({id, rec: r})); }
}
