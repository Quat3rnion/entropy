import {receivePush} from './push.js';
import {installation} from './pushStore.js';
import {clickTarget} from './pushInbox.js';

// FCM delivers data-only Web Push JSON. Handle foreground and background
// together, without SDK auto-display or following links from the payload.
const env = installation(new URL('../api', self.location.href).href);
self.addEventListener('install', event => event.waitUntil(self.skipWaiting()));
self.addEventListener('push', event => event.waitUntil(handle(event).catch(() => {})));
// 4.06: a click opens this controller's inbox — an open app window when there is one, else the deep link.
// The payload never steers navigation.
self.addEventListener('notificationclick', event => {
  event.notification.close();
  event.waitUntil(openInbox().catch(() => {}));
});
async function openInbox() {
  const target = clickTarget(await self.clients.matchAll({type: 'window', includeUncontrolled: true}), self.location.href);
  if (target.action === 'focus') {
    await target.client.focus();
    target.client.postMessage({kind: 'open-inbox'});
    return;
  }
  await self.clients.openWindow(target.url);
}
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
      body:'Open the Notifications inbox to see unread updates.', tag:`entropy-${message.data.binding_id}`
    });
  }
}
