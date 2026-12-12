import {receivePush} from './push.js';
import {installation} from './pushStore.js';

// FCM delivers data-only Web Push JSON. Handle foreground and background
// together, without SDK auto-display or following links from the payload.
const env = installation(new URL('../api', self.location.href).href);
self.addEventListener('install', event => event.waitUntil(self.skipWaiting()));
self.addEventListener('push', event => event.waitUntil(handle(event).catch(() => {})));
async function handle(event) {
  const message = event.data?.json();
  if (!env.sender || message?.from !== env.sender || message.notification) return;
  if (message.data?.kind === 'challenge') {
    const windows = await self.clients.matchAll({type:'window', includeUncontrolled:true});
    for (const client of windows) {
      if (client.url.startsWith(new URL('../', self.location.href).href)) client.postMessage(message.data);
    }
    return;
  }
  if (await receivePush(env, message)) {
    await self.registration.showNotification('Entropy', {
      body:'Open Notifications to see unread updates.', tag:`entropy-${message.data.binding_id}`
    });
  }
}
