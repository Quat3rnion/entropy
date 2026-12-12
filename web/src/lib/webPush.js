import {apiBase} from './api.js';
import {pushClient, trusted} from './push.js';
import {firebase, installation, pin, vapidKey} from './pushStore.js';
import workerURL from './pushWorker.js?worker&url';

const env = installation(apiBase(import.meta.url));
const workerScript = new URL(workerURL.split('/').at(-1), import.meta.url);
const scope = new URL('./entropy-push/', workerScript).href;
let registration;
const client = pushClient({
  ...env,
  async token() {
    const [{initializeApp}, {getMessaging, getToken, isSupported}] = await Promise.all([
      import('@firebase/app'), import('@firebase/messaging')
    ]);
    if (!await isSupported()) throw new Error('Unsupported Web Push.');
    registration = await navigator.serviceWorker.register(workerScript, {scope});
    const worker = registration.installing ?? registration.waiting ?? registration.active;
    if (worker.state !== 'activated') await new Promise((resolve, reject) => {
      const timer = setTimeout(reject, 15000);
      worker.addEventListener('statechange', () => {
        if (worker.state === 'activated') { clearTimeout(timer); resolve(); }
        if (worker.state === 'redundant') { clearTimeout(timer); reject(); }
      });
    });
    return getToken(getMessaging(initializeApp(firebase)), {serviceWorkerRegistration:registration, vapidKey});
  },
  listen(receive) {
    const handler = event => {
      if (event.origin === location.origin && event.source === registration.active) receive(event.data);
    };
    navigator.serviceWorker.addEventListener('message', handler);
    return () => navigator.serviceWorker.removeEventListener('message', handler);
  }
});

export function pushReason(principal) {
  if (window.entropyDesktop?.desktop && window.entropyDesktop.platform === 'linux')
    return 'This desktop app does not support Web Push. Open the panel in a browser instead.';
  if (!isSecureContext) return 'Open the panel over HTTPS to use push.';
  if (!navigator.serviceWorker || !globalThis.PushManager || !globalThis.Notification ||
      !globalThis.indexedDB || !navigator.locks || !globalThis.PushSubscription ||
      !ServiceWorkerRegistration.prototype.showNotification || !navigator.cookieEnabled)
    return 'This browser or desktop app does not support Web Push.';
  if (!trusted(pin) || !vapidKey || !Object.values(firebase).every(Boolean))
    return 'This build has no trusted push relay or Firebase configuration.';
  if (!principal) return 'Sign in to enable push on this device.';
  if (Notification.permission === 'denied') return 'Allow notifications in site settings to use push.';
  return '';
}

// Serialize enrollment, logout and project edits across tabs.
const exclusive = job => navigator.locks.request('entropy-push', job);
export async function enablePush() {
  if (await Notification.requestPermission() !== 'granted') throw new Error('Permission required.');
  return exclusive(async () => {
    try { return await client.enable(); }
    catch (error) {
      if (registration && !await env.read()) await unsubscribe();
      throw error;
    }
  });
}
export const readPush = () => client.status();
export const mutePush = projects => exclusive(() => client.mute(projects));
// Boolean only: the panel offers a cleanup retry without disclosing installation details.
export const pendingPush = () => client.pending().catch(() => false);
// A replacement may have enrolled in another tab since the panel loaded.
export const retryPendingPush = () => exclusive(() => client.retryPending());
async function unsubscribe() {
  const reg = await navigator.serviceWorker?.getRegistration(scope);
  if (reg?.scope === scope) {
    await (await reg.pushManager.getSubscription())?.unsubscribe();
    await reg.unregister();
  }
  registration = null;
}

export async function disablePush() {
  if (!globalThis.indexedDB || !navigator.locks) return;
  await exclusive(async () => {
    if (!await env.read() && !(await env.readPending()).length) return;
    try { await client.disable(); }
    finally { await unsubscribe(); }
  });
}

// A remote outage must not prevent sign-out. The controller invalidates the
// session and the local record goes at once; a removal that failed offline
// stays queued (per panel base) until a later attempt has both remotes confirm.
export const clearPush = () => disablePush().catch(() => {});
