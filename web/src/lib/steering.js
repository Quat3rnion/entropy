import {isSendKey} from './attachments.js';

export function composerAction(event, active) {
  if (!isSendKey(event)) return null;
  return !active ? 'send' : event.ctrlKey || event.metaKey ? 'steer' : 'queue';
}

export const pendingQueue = rows => (Array.isArray(rows) ? rows : []).filter(row => row.kind === 'queue' && row.state === 'pending');

export function moveQueue(rows, id, direction) {
  const from = rows.findIndex(row => row.id === id), to = from + direction;
  if (from < 0 || to < 0 || to >= rows.length) return null;
  return {before_id: rows[direction < 0 ? to : to + 1]?.id ?? null};
}

export const deliveredRole = injection => injection?.source === 'forge_event' ? 'forge_event' : injection?.kind === 'steer' ? 'steer' : 'queued';
