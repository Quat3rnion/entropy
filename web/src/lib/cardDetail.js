// 3.04: the card inspector reads its evidence by need. The card and its attempts are read on every refresh, because
// they identify the evidence. The other resources are read only for the inspector tab that shows them.
//
// Each detail has a key: the account generation, the card status and the attempts (id and finished_at). Evidence read
// under one key is never shown under another key. When the key changes, the store reads the evidence of the open tab
// again before it shows the new detail, and it drops the other cached evidence (undefined: not loaded). A failed read
// keeps the last good value only while the key stays the same. After a change it is null (unavailable).

// Resources besides the card and its attempts, read only by need.
export const LAZY = ['checks', 'events', 'workspace', 'budget', 'patch', 'children'];

const NEEDS = {
  // Overview also reads the small checks list, so Workflow (Specify from a triage result) opens without a wait.
  overview: ['events', 'children', 'checks'], links: [], attempts: [], workflow: ['events', 'checks'],
  workspace: ['workspace', 'budget'], files: [], patch: ['patch'], review: ['events', 'checks'], checks: ['checks', 'events'],
  publish: ['checks', 'events'], activity: ['events'], conversations: [], knowledge: []
};
// An unknown tab reads everything, so a new tab cannot show a section as unavailable because nobody read it.
export const needsOf = tab => NEEDS[tab] ?? LAZY;

// A cached value older than this is read again when its tab opens. The 5 s poll keeps the open tab current.
export const FRESH_MS = 5000;

// The attempt part of the key, or null when it is unknown (the card or the attempts could not be read).
export function attemptPart(card, attempts) {
  if (!card || !Array.isArray(attempts)) return null;
  return JSON.stringify([card.id, card.status, attempts.map(a => [a?.id ?? null, a?.finished_at ?? null])]);
}

// The lazy resources that one refresh reads for the open tab.
export const toRead = (prev, tab) => needsOf(tab);

// Whether opening this tab needs a read now: a needed resource is not loaded, or it is older than FRESH_MS.
export function stale(prev, tab, now) {
  if (!prev) return false; // the first read of the card is in progress
  return needsOf(tab).some(r => prev[r] === undefined || now - (prev.at?.[r] ?? 0) >= FRESH_MS);
}

// Whether the open tab still has a resource that is not loaded.
export const missing = (detail, tab) => !!detail && needsOf(tab).some(r => detail[r] === undefined);

// Merge one round of reads into the previous detail. `next` has the results of the reads made (a failed read is null,
// a resource that was not read is absent). `read` lists the lazy resources requested in this round.
export function mergeDetail(prev, next, read, generation, now) {
  const sameAccount = !!prev && prev.generation === generation;
  const card = next.card ?? (sameAccount ? prev.card : null) ?? null;
  // A card can return to the same status after another attempt. An unavailable
  // identity must never validate a previous pass, even on consecutive failures.
  const attempts = next.attempts ?? null;
  const part = attemptPart(next.card, attempts);
  const key = JSON.stringify([generation, part]);
  const same = sameAccount && part !== null && prev.key === key;
  const out = {card, attempts, key, attemptPart: part, generation, errors: next.errors ?? [], at: {}};
  for (const r of LAZY) {
    const old = same ? prev[r] : undefined;
    if (read.includes(r) && next[r] != null) { out[r] = next[r]; out.at[r] = now; }
    else if (read.includes(r)) { out[r] = old === undefined ? null : old; out.at[r] = same ? prev.at?.[r] ?? 0 : 0; }
    else { out[r] = old; if (same && prev.at?.[r] !== undefined) out.at[r] = prev.at[r]; }
  }
  out.childrenError = out.children != null ? ''
    : read.includes('children') ? next.childrenError ?? '' : same ? prev.childrenError ?? '' : '';
  return out;
}

// The detail with only the card and its attempts: the base for the second round after a key change.
export function withoutEvidence(detail) {
  const out = {...detail, at: {}, childrenError: ''};
  for (const r of LAZY) out[r] = undefined;
  return out;
}

// Review text belongs to one candidate: an attempt and its verified revision. A poll sends the same candidate in a new object, so compare
// the values. A revision that is not known yet does not make another candidate.
export const sameCandidate = (a, b) => !a || (a.attempt === b.attempt && (!a.revision || !b.revision || a.revision === b.revision));

// The banner over review text that was written for an earlier candidate.
export function candidateChange(from, to, attempts = []) {
  const name = id => { const n = attempts.find(a => a.id === id)?.number; return n ? `attempt ${n}` : 'an earlier attempt'; };
  if (from.attempt !== to.attempt) {
    const next = attempts.find(a => a.id === to.attempt)?.number;
    return {title: 'A new attempt is ready for review.', from: name(from.attempt), to: next ? `attempt ${next}` : 'the new attempt'};
  }
  return {title: 'The candidate changed.', from: `revision ${String(from.revision).slice(0, 8)}`, to: `revision ${String(to.revision).slice(0, 8)}`};
}

// What Provision does for this card. Removing a worktree keeps the card's branch, and a later provision checks that branch out again.
// exists: true or false when the branch list was read, null when it is unknown.
export function provisionChoice(exists, branch) {
  const where = 'in a new directory on the controller host.';
  if (exists) return {label: 'Provision from the existing branch', text: `Provisioning checks out the existing branch ${branch}, with its commits, ${where} The base branch below is not used.`};
  if (exists === false) return {label: 'Provision worktree', text: `Provisioning creates the branch from the base branch below and checks it out ${where}`};
  return {label: 'Provision worktree', text: `Provisioning checks out the branch ${branch} ${where} If the branch does not exist, it is created from the base branch below.`};
}
