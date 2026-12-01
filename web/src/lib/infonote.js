// Placement of an InfoNote popup (M7.25). Pure: it takes rectangles and returns a position, so node tests cover the flip and clamp rules.
// The popup prefers the space below its trigger, flips above when below is too small and above is larger, and is clamped inside the
// viewport with a margin on both axes, so it never causes sideways overflow at 360px.

export const NOTE_MARGIN = 8;
export const NOTE_GAP = 6;
export const NOTE_MAX_W = 320;

/**
 * @param {{top:number,bottom:number,left:number,right:number}} trigger - trigger rectangle (viewport coordinates)
 * @param {{width:number,height:number}} panel - measured size of the popup
 * @param {{width:number,height:number,floor?:number}} view - viewport size; floor is the top of a sticky footer, if any
 * @returns {{top:number,left:number,side:'below'|'above',maxHeight:number}}
 */
export function placeNote(trigger, panel, view) {
  const m = NOTE_MARGIN, gap = NOTE_GAP;
  const floor = Math.min(view.height, view.floor ?? view.height);
  const width = Math.min(panel.width, view.width - 2 * m);
  const center = (trigger.left + trigger.right) / 2;
  const left = Math.max(m, Math.min(center - width / 2, view.width - width - m));
  const below = floor - trigger.bottom - gap - m;
  const above = trigger.top - gap - m;
  const side = panel.height <= below || below >= above ? 'below' : 'above';
  const room = Math.max(0, side === 'below' ? below : above);
  const height = Math.min(panel.height, room);
  const top = side === 'below' ? trigger.bottom + gap : trigger.top - gap - height;
  return {top: Math.round(Math.max(m, top)), left: Math.round(left), side, maxHeight: Math.round(Math.max(room, 64))};
}

/** Accessible name of the trigger. A topic is required, so every trigger says what it explains. */
export function noteLabel(topic) {
  const t = String(topic ?? '').trim();
  if (!t) throw new Error('InfoNote needs a topic');
  return /^about\b/i.test(t) ? t : `About ${t}`;
}
