import {safeUrl} from './forge.js';
import {mergeEdit} from './editConflict.js';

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

// Who can guide a run: queue text for a running agent, or return a card to Ready. The controller decides for each event.
export const FEED_MODES = [
  {id: 'collaborators', label: 'Accounts with write access', text: 'GitHub owners, members and collaborators, and GitLab members with Developer access or higher.'},
  {id: 'listed', label: 'Listed people', text: 'Only the people in the list below.'},
  {id: 'anyone', label: 'Anyone', text: 'Every account that can write on a linked item.'}
];
export const FEED_FORGES = 'Entropy reads this activity from GitHub and GitLab only.';
export const ANYONE_WARNING = 'A stranger can start paid runs. A comment or a review from any account can send text to an agent and return a card to Ready.';
export const feedForm = s => ({enabled: s.enabled, interval_seconds: s.interval_seconds, mode: s.mode ?? (s.allowlist_enabled ? 'listed' : 'collaborators'), people: s.people});
export const personId = person => `${person.host}:${person.username.toLowerCase()}`;
// The order of the people has no meaning, so forms are compared with the sorted ids.
const flat = form => ({...form, people: form.people.map(personId).sort()});
export const feedText = form => JSON.stringify(flat(form));

/**
 * Another person can save these settings while the form is open. form is what the user sees, original what it started from, newer the
 * stored settings as a form. Fields without an edit take the newer value. The people merge one by one, so a person who was removed
 * meanwhile stays removed. Returns the merged form and one text for each change in the stored settings.
 */
export function adoptFeed(form, original, newer) {
  const merged = mergeEdit(flat(form), flat(original), flat(newer));
  const ids = value => new Set(value.people.map(personId)), before = ids(original), mine = ids(form), now = ids(newer);
  const people = [...newer.people.filter(p => mine.has(personId(p)) || !before.has(personId(p))),
    ...form.people.filter(p => !before.has(personId(p)) && !now.has(personId(p)))];
  const names = (list, other) => list.filter(p => !other.has(personId(p))).map(p => p.username).join(', ');
  const added = names(newer.people, before), removed = names(original.people, now);
  const text = {
    enabled: value => [`polling ${value ? 'on' : 'off'}`],
    interval_seconds: value => [`polling interval ${value} seconds`],
    mode: value => [`who can guide runs: ${FEED_MODES.find(m => m.id === value)?.label ?? value}`],
    people: () => [added && `people added: ${added}`, removed && `people removed: ${removed}`].filter(Boolean)
  };
  return {form: {...merged.form, people}, changes: merged.changes.flatMap(c => text[c.field](c.value))};
}

/** The body of a save. The controller keeps the stored mode when the body has none, so a mode without an edit is left out. */
export function feedBody(form, original) {
  const {mode, ...rest} = form;
  return mode === original.mode ? rest : {...rest, mode};
}
// The mark on an event dates from when the event arrived; the mode can be different now.
export const guideReason = mode => (mode === 'listed' ? 'In this project only listed people can guide runs, and the author was not on the list.'
  : mode === 'anyone' ? 'This event arrived before the project let everyone guide runs.'
    : mode === 'collaborators' ? 'In this project only accounts with write access can guide runs. The forge did not state that the author has it.'
      : 'The author was not allowed to guide runs in this project.');

export const pollIntervalValid = seconds => Number.isInteger(seconds) && seconds >= 15 && seconds <= 3600;
