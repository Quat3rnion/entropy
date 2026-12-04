import {enc} from './api.js';
import {profilesPath} from './profiles.js';

export const eventPath = (project, profile) => profile
  ? `${profilesPath(project)}/${enc(profile)}/event-memory`
  : `/projects/${enc(project)}/event-memory`;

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
