import {enc} from './api.js';
import {profilesPath} from './profiles.js';

export const eventPath = (project, profile) => profile
  ? `${profilesPath(project)}/${enc(profile)}/event-memory`
  : `/projects/${enc(project)}/event-memory`;

// The controller masks credentials in the text of a fact, so the text of a complete save can differ from the sent text. Use it only after a write.
export function storedFactText(stored, sent) {
  const parts = stored.split(/\[redacted\]/i), first = parts.shift(), last = parts.pop();
  if (last === undefined || !sent.startsWith(first) || !sent.endsWith(last)) return stored;
  // One forward scan. Each mask stands for one character or more.
  let end = first.length;
  for (const part of parts) {
    const at = sent.indexOf(part, end + 1);
    if (at < 0) return stored;
    end = at + part.length;
  }
  return sent.length - last.length > end ? sent : stored;
}
/** A fact form as the controller stores it: the citations are sorted. */
export const factNormal = form => ({text: form.text.trim(), citations: [...form.citations].sort((a, b) => a - b)});
export const eventCost = cost => typeof cost === 'number' && Number.isFinite(cost)
  ? `$${cost.toFixed(cost > 0 && cost < 0.01 ? 5 : 2)}`
  : 'Unknown';

export function citationOptions(rows, existing = []) {
  const options = new Map(existing.map(seq => [seq, {value: String(seq), label: `#${seq}`, sub: ''}]));
  for (const row of rows) {
    if (row.kind === 'purged') options.delete(row.seq);
    else if (row.kind !== 'episode') options.set(row.seq, {
      value: String(row.seq), label: `#${row.seq} · ${row.kind}`,
      sub: row.snippet ?? row.body?.text ?? ''
    });
  }
  return [...options.values()];
}
