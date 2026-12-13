// 2.10 and 3.06: the Sessions detail. Pure rules for which detail reads poll, when a finished session is read again,
// and how many transcript entries arrived below the reader. SessionsView owns the timers, the scroller and the requests.
import {liveSession} from './format.js';

// Detail reads that poll on the shared 3-second tick. Only a live session polls, and only for the panels on screen:
// the transcript while its tab shows, the injections while the Sessions tab shows. A hidden page polls nothing.
export function detailPolls({session, view, tab, hidden = false} = {}) {
  const shown = !hidden && view === 'sessions' && liveSession(session);
  return {transcript: !!(shown && tab === 'transcript'), injections: !!shown};
}

// True when the list summary of the same session changed in a way the detail polls do not cover: the session ended (terminal
// reconciliation), was resumed or reconciled (status change), or a finished session was written to (updated_at moved).
// A live session whose updated_at moves is already polled.
export function detailChanged(prev, next) {
  if (!prev || !next || prev.id !== next.id) return false;
  if (prev.status !== next.status) return true;
  return prev.updated_at !== next.updated_at && !liveSession(next);
}

// Entries that arrived since the reader last saw the end of the transcript.
export const unreadCount = (length, seen) => Math.max(0, (Number(length) || 0) - (Number(seen) || 0));
export const newEntriesText = n => `${n} new ${n === 1 ? 'entry' : 'entries'}`;

// A poll that returns the same entries must not replace them: a re-render resets open disclosures and can move the reader.
export const sameEntries = (a, b) => Array.isArray(a) && Array.isArray(b) && a.length === b.length && JSON.stringify(a) === JSON.stringify(b);
