// In-flight chat streams keyed by the chat store key they fold into. The registry outlives the ChatView
// instance: navigating away and back must not drop a turn the controller is still answering, and a reopened
// view must be able to adopt it (streaming state, Stop) instead of losing the turn or replaying it.
// The session id of a stream lives in its own reactive map: a session the controller records late
// (session_started after the view already reopened) must reach the adopting view, so Stop and the next
// message use it instead of forking a new session.
import {SvelteMap} from 'svelte/reactivity';
const live = new SvelteMap();
const sids = new SvelteMap();
export function liveStream(key) { return live.get(key) ?? null; }
export function liveSid(key) { return sids.get(key) ?? ''; }
export function trackStream(key, entry) { live.set(key, entry); sids.set(key, typeof entry.sid === 'string' ? entry.sid : ''); }
export function noteStreamSession(key, sid) { const e = live.get(key); if (e && typeof sid === 'string' && sid && e.sid !== sid) { e.sid = sid; sids.set(key, sid); } }
// Release only the caller's own entry: a reader that lost the key to a replacement must not delete the new one.
export function releaseStream(key, entry) { const cur = live.get(key); if (cur && (!entry || cur === entry)) { live.delete(key); sids.delete(key); } }
