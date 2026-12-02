// Hidden fun: triggers for the dancing fireman. Pure: no DOM, no timers. The caller passes event-like objects and times in ms.

export const KONAMI = ['arrowup', 'arrowup', 'arrowdown', 'arrowdown', 'arrowleft', 'arrowright', 'arrowleft', 'arrowright', 'b', 'a'];
const MODIFIERS = new Set(['shift', 'control', 'alt', 'meta', 'altgraph', 'capslock']);

/** True for a place where the operator types text: inputs, textareas, selects and editable content. */
export function isTextEntry(target) {
  const tag = String(target?.tagName ?? '').toUpperCase();
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target?.isContentEditable === true;
}

/**
 * Konami code matcher. key(event, at) returns true once when the last keys typed are the full sequence. Keys typed into text
 * entries, keys with Ctrl, Meta or Alt, and a pause longer than timeoutMs reset the progress. Lone modifier keys are ignored.
 */
export function konami({timeoutMs = 2000} = {}) {
  let buf = [], last = -Infinity;
  return {
    key(e, at) {
      const k = String(e?.key ?? '').toLowerCase();
      if (MODIFIERS.has(k)) return false;
      if (isTextEntry(e?.target) || e?.ctrlKey || e?.metaKey || e?.altKey || !k) { buf = []; return false; }
      if (at - last > timeoutMs) buf = [];
      last = at;
      buf.push(k);
      if (buf.length > KONAMI.length) buf.shift();
      if (buf.length === KONAMI.length && buf.every((x, i) => x === KONAMI[i])) { buf = []; return true; }
      return false;
    },
    reset() { buf = []; last = -Infinity; }
  };
}

/** Counts clicks. click(at) returns true once when `count` clicks fall inside `windowMs`. */
export function clickCounter({count = 7, windowMs = 3000} = {}) {
  let times = [];
  return {
    click(at) {
      times = times.filter(t => at - t < windowMs);
      times.push(at);
      if (times.length >= count) { times = []; return true; }
      return false;
    },
    reset() { times = []; }
  };
}
