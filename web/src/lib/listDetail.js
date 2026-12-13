// 2.02: list and detail views on a narrow screen. When the detail stacks under (or over) a long list, opening a row moves focus to
// the detail heading and scrolls the detail into view. Back (or Close) returns focus to the row that opened it and restores the
// scroll positions (the page and every scrolling box around the row) that were in place before the reveal. A side-by-side layout
// is left alone: the detail is already visible next to the list, so focus stays on the row.
//
// The layout is measured after the detail renders, not guessed from a breakpoint, so media queries, container queries and a narrow
// card drawer all behave the same.
//
// Usage in a component (the selection itself, and any unsaved-draft guard, stays in the view):
//   const nav = listDetail();
//   let revealed = $state(false), listEl = $state(), detailEl = $state();
//   async function open(row, opener) {
//     selected = row;
//     revealed = await nav.reveal({list: listEl, detail: () => detailEl, opener, selector: `[data-row="${CSS.escape(row.id)}"] button`, show: tick});
//   }
//   function back() { revealed = false; nav.back(); }                  // a Back button, rendered only while `revealed`
//   function close() { selected = null; revealed = false; nav.back(); } // Close returns to the row too

const rect = el => (el && typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null);

// True when the two boxes share a column: they overlap horizontally, so one is above the other.
export function stacked(list, detail) {
  const a = rect(list), b = rect(detail);
  if (!a || !b || !a.width || !b.width) return false;
  return b.left < a.right - 1 && a.left < b.right - 1;
}

// The heading that names the detail: the element itself when it is a heading, else its first h2, h3 or h4.
export function headingOf(detail) {
  if (!detail) return null;
  if (/^H[1-6]$/.test(detail.tagName ?? '')) return detail;
  return detail.querySelector?.('h2, h3, h4') ?? null;
}

// Every element around `el` that scrolls vertically, nearest first, with its current offset.
export function scrollers(el, win = globalThis.window) {
  const out = [];
  for (let p = el?.parentElement; p; p = p.parentElement) {
    if (p.scrollHeight > p.clientHeight + 1 && /(auto|scroll|overlay)/.test(win?.getComputedStyle?.(p).overflowY ?? '')) out.push([p, p.scrollTop]);
  }
  return out;
}

export function listDetail({win = globalThis.window, doc = globalThis.document} = {}) {
  let opener = null, selector = '', saved = null, seq = 0;
  const find = () => (opener?.isConnected ? opener : selector ? doc?.querySelector(selector) ?? null : null);
  return {
    // Remember the opener, run `show` (render the detail), then reveal the detail when it stacks with the list.
    // `detail` is the element or a function that returns it after `show`. Returns true when focus moved to the detail heading.
    async reveal({list, detail, heading = null, opener: el = null, selector: sel = '', show = null}) {
      const my = ++seq;
      opener = el ?? null; selector = sel; saved = null;
      const page = {x: win?.scrollX ?? 0, y: win?.scrollY ?? 0}, inner = scrollers(find(), win);
      if (show) await show();
      if (my !== seq) return false;
      const box = typeof detail === 'function' ? detail() : detail;
      if (!box?.isConnected || !stacked(typeof list === 'function' ? list() : list, box)) return false;
      const h = heading ?? headingOf(box);
      if (!h?.isConnected) return false;
      saved = {page, inner};
      if (!h.hasAttribute('tabindex')) h.setAttribute('tabindex', '-1');
      h.focus({preventScroll: true});
      box.scrollIntoView({block: 'start'});
      return true;
    },
    get revealed() { return saved !== null; },
    // Return focus to the opener. After a reveal, restore the list and page scroll positions first.
    back() {
      const s = saved, el = find();
      seq++; opener = null; selector = ''; saved = null;
      if (s) {
        for (const [box, top] of s.inner) if (box.isConnected) box.scrollTop = top;
        win?.scrollTo?.(s.page.x, s.page.y);
      }
      if (!el) return false;
      el.focus({preventScroll: true});
      el.scrollIntoView?.({block: 'nearest'});
      return true;
    },
    // Forget the opener without moving focus (a deselect from the list itself, a project change).
    reset() { seq++; opener = null; selector = ''; saved = null; }
  };
}
