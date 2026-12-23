import {api, enc} from './api.js';

// One writer per tab/account/project/session. Never put prompt text in Web
// Storage, error strings, or a URL. A failed save stays in this tab's memory.
// Every write is conditional: a save carries the draft text this adapter last
// saw (`expected`), so the controller refuses it with 409 when a newer draft
// exists instead of letting a stale tab overwrite it. A discard is a marker
// resolved at send time against that same confirmed state, and it is never an
// unconditional DELETE while the initial read is unresolved. The caller defers
// send cleanup until the controller accepted the turn for good.
//
// Text typed before a session exists has no draft on the controller. It stays
// in this tab's memory for its chat scope (account and project) only.
const unrecorded = new Map();
export function unrecordedText(scope) {
  return scope ? {
    get text() { return unrecorded.get(scope) ?? ''; },
    set text(value) { if (value) unrecorded.set(scope, value); else unrecorded.delete(scope); },
  } : null;
}
/** A sign-in change: the next person at this tab must not see the text. */
export const forgetUnrecorded = () => unrecorded.clear();

export function createDrafts(request = api) {
  const sessions = new Map();
  return {forSession(scope, project, session, authorized = () => true) {
    if (!scope || !project || !session) return null;
    const key = JSON.stringify([scope, project, session]);
    if (sessions.has(key)) return sessions.get(key);
    const path = `/sessions/${enc(session)}/draft?project=${enc(project)}`;
    // `seen` is the draft text the controller last confirmed for this adapter:
    // what a read returned or what this adapter's own write stored. `null` means
    // no draft was confirmed. It is the version every conditional write carries.
    let text = '', present = false, seen = null, revision = 0, readId = 0, pending, afterSave,
      status = 'loading', timer, flight, discardAfterRead = false;
    // Texts of saves without a known result: the controller may hold one of them.
    const lost = new Set();
    const listeners = new Set();
    function notify(value) { status = value; for (const fn of listeners) fn(value); }
    function release() {
      if (!listeners.size && !pending && !flight && sessions.get(key) === draft) sessions.delete(key);
    }
    // True when the controller holds a text of this adapter whose answer was
    // lost. It is then the confirmed version, not a draft of another tab.
    async function foundLost() {
      const row = await request(path);
      if (!lost.delete(row?.text)) return false;
      seen = row.text;
      return true;
    }
    async function flush(keepalive = false) {
      clearTimeout(timer);
      if (flight) return flight;
      if (!pending || !authorized()) return;
      flight = (async () => {
        while (pending && authorized()) {
          const op = pending;
          // A discard travels as a marker: its comparison text is the state
          // confirmed when it reaches the wire, after any queued save landed.
          // With nothing confirmed there is nothing to discard, so it is a no-op.
          try {
            if (op.discard && seen === null && lost.size && !(await foundLost())) lost.clear();
          } catch {
            if (op !== pending) continue;
            notify('local'); break;
          }
          const wire = op.discard
            ? (seen === null ? null : {method: 'DELETE', body: JSON.stringify({text: seen})})
            : {method: 'PUT', body: JSON.stringify({text: op.text, expected: seen})};
          try {
            if (wire) await request(path, {...wire, keepalive: keepalive || wire.body.length <= 16000});
            // A newer local edit can replace pending while this request is
            // in flight. Its comparison must still include our accepted edit.
            seen = op.discard ? null : op.text;
            lost.clear();
            if (op === pending) {
              pending = afterSave; afterSave = null; if (!pending) notify('saved');
            }
          } catch (e) {
            if (!op.discard && !(e.status >= 400 && e.status < 500)) lost.add(op.text);
            if (op !== pending) continue;
            if (e.status === 409 && lost.size && await foundLost().catch(() => false)) continue;
            if (op !== pending) continue;
            if (afterSave) { pending = afterSave; afterSave = null; continue; }
            // The controller holds a different draft: this conditional write
            // lost. Drop it, read the controller state and show it. Any other
            // failure keeps the edit in this tab's memory.
            if (e.status === 409 && (op.method === 'PUT' || op.discard)) {
              pending = null;
              const rev = revision;
              await draft.load();
              if (rev === revision && status === 'saved') notify('restored');
              if (pending) continue;
            } else notify('local');
            break;
          }
        }
      })().finally(() => { flight = null; release(); });
      return flight;
    }
    function change(value, op) {
      text = value; present = op?.method === 'PUT'; revision++;
      // A delete compared against an edit must follow that edit, even while
      // an older PUT is in flight. Another edit can supersede both.
      if (op?.method === 'DELETE' && pending?.method === 'PUT') afterSave = op;
      else { pending = op; afterSave = null; }
      notify(op ? 'saving' : 'saved');
      clearTimeout(timer);
    }
    function performDiscard() {
      if (present) {
        change('', {method: 'DELETE', discard: true});
        void flush();
      } else if (status === 'loading') {
        // The initial read is unresolved: never DELETE blindly, or a draft
        // loaded in another tab would be destroyed sight unseen.
        discardAfterRead = true;
      } else {
        // No draft was ever confirmed here: clear this tab only.
        change('', null);
      }
    }
    const draft = {
      get text() { return text; },
      get present() { return present; },
      get revision() { return revision; },
      subscribe(fn) { listeners.add(fn); fn(status); return () => { listeners.delete(fn); release(); }; },
      async load() {
        if (pending) return text;
        const rev = revision, id = ++readId;
        notify('loading');
        try {
          const row = await request(path);
          if (!(row?.text === null || typeof row?.text === 'string')) throw new Error();
          if (rev === revision && id === readId) {
            present = row.text !== null; text = row.text ?? ''; seen = row.text ?? null;
            notify('saved');
            // A discard asked for while this read was in flight is decided now:
            // with the text the read returned, or nothing to discard at all.
            if (discardAfterRead) { discardAfterRead = false; performDiscard(); }
          }
        } catch (e) {
          if (rev === revision && id === readId) {
            if ([401, 403, 404].includes(e.status)) { text = ''; present = false; seen = null; }
            notify('local');
          }
        }
        return text;
      },
      edit(value) {
        change(value, {method: 'PUT', text: value});
        timer = setTimeout(flush, 320);
      },
      discard() { performDiscard(); },
      submitting(separate = false) {
        const rev = revision, cleanup = separate || !!pending;
        void flush();
        return () => {
          if (rev !== revision) return;
          change('', cleanup ? {method: 'DELETE', discard: true} : null);
          void flush();
        };
      },
      flush
    };
    sessions.set(key, draft);
    return draft;
  }};
}

export const chatDrafts = createDrafts();
