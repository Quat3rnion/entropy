import {safeUrl} from './forge.js';

function itemUrl(value) {
  const url = safeUrl(value);
  if (!url) return null;
  let parsed;
  try { parsed = new URL(url); } catch { return null; }
  parsed.hash = ''; parsed.search = '';
  parsed.pathname = parsed.pathname.replace(/\/$/, '');
  if (parsed.hostname === 'github.com') parsed.pathname = parsed.pathname.toLowerCase();
  return parsed.href;
}

export function feedGroups(links, events) {
  const groups = new Map();
  for (const link of links ?? []) {
    const url = itemUrl(link.web_url);
    if (url) groups.set(url, {url, title: link.title || 'Forge item', events: [], unread: 0});
  }
  for (const event of events ?? []) {
    const url = itemUrl(event.item_url);
    if (!groups.has(url)) groups.set(url, {url, title: 'Forge item', events: [], unread: 0});
    const group = groups.get(url);
    group.events.push(event);
    if (!event.read) group.unread++;
  }
  return [...groups.values()];
}

export const pollIntervalValid = seconds => Number.isInteger(seconds) && seconds >= 15 && seconds <= 3600;
