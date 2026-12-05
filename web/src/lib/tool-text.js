// Display only. Keep in sync with the harness tool-output policy; do not
// use this for arguments, clipboard records, link destinations or replay.
const controls = /[\x00-\x08\x0b-\x1f\x7f-\x9f\u00ad\u061c\u180e\u200b\u200e-\u200f\u202a-\u202e\u2060-\u2064\u2066-\u206f\ufeff]/gu;
const escape = c => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0');
const text = s => String(s ?? '');

export const toolProse = s => text(s).replace(controls, '');

// Excerpts can start or end inside a JSON string. Leave existing
// backslashes alone even when the excerpt is not a complete document.
export const toolJsonFragment = s => text(s).replace(controls, c => c === '\r' ? '' : escape(c));

export function toolExact(value) {
  const s = text(value);
  if (s.search(controls) < 0) return s;
  // In a changed field, distinguish literal backslashes from our escapes.
  return s.replaceAll('\\', '\\\\').replace(controls, escape);
}

export function toolRecord(value) {
  const s = text(value);
  if (s.search(controls) < 0) return s;
  try { JSON.parse(s); } catch { return toolExact(s); }
  // Do not reserialize JSON: preserve duplicate keys, number spelling and
  // existing escapes. Raw CR in valid JSON is always outside string tokens.
  return toolJsonFragment(s);
}
