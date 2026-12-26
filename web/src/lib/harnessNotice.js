import {PLUGIN_EVENTS} from './catalog.js';

// Only controller-defined facts reach the transcript. In particular a plugin's
// reason, output, and payload are not notice text, even in Source view.
const events = new Set([...PLUGIN_EVENTS.observer, ...PLUGIN_EVENTS.control]);
const tokens = n => Number.isSafeInteger(n) && n >= 0;
const count = new Intl.NumberFormat('en');

export function harnessNotice(value) {
  if (typeof value === 'string') {
    if (value.length > 4096) return null;
    try { value = JSON.parse(value); } catch { return null; }
  }
  if (!value || typeof value.id !== 'string' || value.id.length > 128 || !value.id.trim()) return null;
  const {id, kind, before_tokens: before, after_tokens: after, outcome, event} = value;
  if (kind === 'compaction' && tokens(before) && tokens(after)) {
    return {id, kind, before_tokens: before, after_tokens: after, tone: 'info', summary: `Context compacted from ${count.format(before)} to ${count.format(after)} tokens (estimated).`};
  }
  if (kind === 'plugin' && events.has(event) && ['blocked', 'failed'].includes(outcome)) {
    const label = event === 'permission_evaluate' ? 'permission check' : event.replace('_', ' ');
    return {id, tone: 'warn', summary: outcome === 'blocked' ? `Plugin blocked the ${label}.` : `Plugin hook failed during the ${label}.`};
  }
  return null;
}
