// M7.38: celebrate cards that this browser sees move to done. Pure: no DOM, no timers. The caller passes the board cards and the time in ms.

export const DONE = 'done';
/** The board polls every 5 s. A longer pause between two good reads (a hidden tab, a failed read) means the old state is unknown. */
export const MAX_GAP_MS = 30000;
export const MAX_BURSTS = 8;
export const MAX_LINKS = 3;

/**
 * Transition detector. observe(project, cards, at) returns the cards that moved to done since the previous good read of the same project.
 * The first read of a project, a read after a project switch, a read after a failed read (cards is not an array) and a read after a gap
 * longer than maxGapMs only set the baseline and return []. A card that was not in the previous read is unknown, so it never counts.
 */
export function doneWatcher({maxGapMs = MAX_GAP_MS} = {}) {
  let project = null, known = null, last = -Infinity;
  return {
    observe(proj, cards, at) {
      if (!Array.isArray(cards)) { known = null; return []; }
      const next = new Map();
      for (const c of cards) if (c && typeof c.id === 'string' && c.id) next.set(c.id, String(c.status ?? ''));
      const fresh = known !== null && proj === project && at - last <= maxGapMs && at >= last;
      const out = [];
      if (fresh) {
        for (const c of cards) {
          if (!c || next.get(c.id) !== DONE) continue;
          const before = known.get(c.id);
          if (before !== undefined && before !== DONE) out.push({id: c.id, title: typeof c.title === 'string' && c.title.trim() ? c.title.trim() : c.id});
        }
      }
      project = proj; known = next; last = at;
      return out;
    },
    /** Forget the baseline: the next read only sets it again. */
    reset() { project = null; known = null; last = -Infinity; }
  };
}

/** One show for a set of cards done together: more cards give more bursts, capped. */
export function burstsFor(count) {
  const n = Math.max(0, Math.floor(Number(count) || 0));
  return n === 0 ? 0 : Math.min(MAX_BURSTS, 2 + n);
}

/** Toast text: "Card done: <title>" for one card, "N cards done" for more. */
export function toastText(cards) {
  const list = Array.isArray(cards) ? cards : [];
  if (list.length === 0) return '';
  if (list.length === 1) return `Card done: ${list[0].title}`;
  return `${list.length} cards done`;
}

/** The cards the toast links to (the first few), and how many more there are. */
export function toastLinks(cards, max = MAX_LINKS) {
  const list = Array.isArray(cards) ? cards : [];
  return {links: list.slice(0, max), more: Math.max(0, list.length - max)};
}

/** What a celebration does under the operator's settings: nothing, the toast only, or the toast and the canvas. */
export function celebrationMode({enabled, reducedMotion, hidden}) {
  if (!enabled) return 'none';
  if (reducedMotion || hidden) return 'toast';
  return 'full';
}
