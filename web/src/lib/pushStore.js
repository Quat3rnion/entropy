import {openDB} from 'idb';

// The window and worker share a record per panel base. These are public build
// settings, never controller-provided or service account credentials.
export const firebase = {
  apiKey:import.meta.env.VITE_FIREBASE_API_KEY,
  projectId:import.meta.env.VITE_FIREBASE_PROJECT_ID,
  appId:import.meta.env.VITE_FIREBASE_APP_ID,
  messagingSenderId:import.meta.env.VITE_FIREBASE_MESSAGING_SENDER_ID
};
export const vapidKey = import.meta.env.VITE_FIREBASE_VAPID_KEY;
export const pin = import.meta.env.VITE_ENTROPY_PUSH_RELAY_ORIGIN;

export function installation(base) {
  const sender = firebase.messagingSenderId;
  const db = () => openDB('entropy-push', 1, {upgrade: db => db.createObjectStore('installs')});
  const pendingKey = `${base}#pending`;
  const same = (a, b) => a?.registration_id === b.registration_id && a?.binding_id === b.binding_id;
  async function stored(mode, operation) {
    const connection = await db();
    try {
      const tx = connection.transaction('installs', mode);
      const result = await operation(tx.store);
      await tx.done;
      return result;
    } finally { connection.close(); }
  }
  return {
    base, pin, sender, request:(url, init) => fetch(url, init),
    read: () => stored('readonly', store => store.get(base)),
    write: value => stored('readwrite', store => value ? store.put(value, base) : store.delete(base)),
    // Removals that failed while offline stay queued under this base until every remote confirms.
    readPending: () => stored('readonly', async store => (await store.get(pendingKey)) ?? []),
    // Marking and dropping are single transactions: no read-modify-write window between separate calls.
    markPending: (entry, field) => stored('readwrite', async store => {
      const list = (await store.get(pendingKey)) ?? [];
      await store.put(list.map(x => same(x, entry) ? {...x, [field]: true} : x), pendingKey);
    }),
    dropPending: entry => stored('readwrite', async store => {
      const list = (await store.get(pendingKey)) ?? [];
      const kept = list.filter(x => !same(x, entry));
      if (kept.length) await store.put(kept, pendingKey); else await store.delete(pendingKey);
    }),
    // The local deactivation and the pending-queue transition commit together; a primary another
    // installation replaced survives untouched.
    deactivate: row => stored('readwrite', async store => {
      const list = (await store.get(pendingKey)) ?? [];
      await store.put([...list.filter(x => !same(x, row)), row], pendingKey);
      const current = await store.get(base);
      if (!current || same(current, row)) await store.delete(base);
    })
  };
}
