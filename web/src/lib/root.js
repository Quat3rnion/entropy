// Requests for root rights: an agent asks to run one exact script as root. Pure helpers: no DOM, no fetch.

const enc = encodeURIComponent;
/** The paths of the operator actions: approve ('') and view, decline, stop, forget. */
export const rootPath = (id, action = '') => `/root-requests/${enc(id)}${action ? `/${action}` : ''}`;

// Controls, format and direction characters, spaces that are not the plain space, and characters that draw nothing.
const HIDDEN = /(?![\n\t ])[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Zs}\p{Default_Ignorable_Code_Point}\u2800]/gu;

/** Text as parts [{text, hidden}], so that an invisible character shows as its escaped code point. */
export function visibleParts(value) {
  const text = typeof value === 'string' ? value : '';
  const parts = [];
  let from = 0;
  for (const match of text.matchAll(HIDDEN)) {
    if (match.index > from) parts.push({text: text.slice(from, match.index), hidden: false});
    const c = match[0].codePointAt(0);
    parts.push({text: c === 13 ? '\\r' : `\\u{${c.toString(16).toUpperCase().padStart(4, '0')}}`, hidden: true});
    from = match.index + match[0].length;
  }
  if (from < text.length) parts.push({text: text.slice(from), hidden: false});
  return parts;
}

/** "14:32" in the time zone of the browser. */
export function heldTime(iso) {
  const t = new Date(iso);
  return Number.isNaN(t.getTime()) ? '' : t.toLocaleTimeString([], {hour: '2-digit', minute: '2-digit', hour12: false});
}

const LONG_LINE = 500, MANY_EMPTY = 3;

/** "3 lines, 42 bytes" of a text. A final line break ends the last line; it does not start one. */
export function textSize(value) {
  const text = typeof value === 'string' ? value : '';
  const lines = text ? text.replace(/\n$/, '').split('\n').length : 0;
  const bytes = new TextEncoder().encode(text).length;
  return `${lines} ${lines === 1 ? 'line' : 'lines'}, ${bytes} ${bytes === 1 ? 'byte' : 'bytes'}`;
}

/** What can hide a part of a text from a reader: long lines and long runs of empty lines. Line numbers start at 1. */
export function textWarnings(value) {
  const lines = (typeof value === 'string' ? value : '').replace(/\n$/, '').split('\n');
  const found = [];
  let empty = 0;
  lines.forEach((line, i) => {
    if (line.length > LONG_LINE) found.push({line: i + 1, to: i + 1, text: `Line ${i + 1} has ${line.length} characters.`});
    if (line.trim()) {
      if (empty > MANY_EMPTY) found.push({line: i - empty + 1, to: i, text: `Lines ${i - empty + 1} to ${i} are empty.`});
      empty = 0;
    } else empty += 1;
  });
  if (empty > MANY_EMPTY) found.push({line: lines.length - empty + 1, to: lines.length, text: `Lines ${lines.length - empty + 1} to ${lines.length} are empty.`});
  return found.sort((a, b) => a.line - b.line);
}

/** A file that opens by default: the reader sees it without a click. */
export const isShort = value => typeof value === 'string' && value.length <= 4000 && value.split('\n').length <= 40;
