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
    write: value => stored('readwrite', store => value ? store.put(value, base) : store.delete(base))
  };
}
