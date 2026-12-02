// Pure helpers for chat attachments and composer keys (M7.11). No network, no DOM.
import {attachmentId} from './images.js';
// Rules taken from OpenChamber's chat input documentation (https://docs.openchamber.dev/chat-input/): attachments are inline chips at the cursor, only chips
// still in the text are sent, a removed chip can be put back, Enter sends, Shift+Enter adds a line, Ctrl or Cmd+Enter sends, Up and Down recall earlier
// messages, pickers use Ctrl+N and Ctrl+P, Enter or Tab select and Esc closes, and Office documents get an explicit choice between the original and text.

// The controller refuses larger uploads (10 MB). The page refuses first so a large file is not read and encoded for nothing.
export const MAX_BYTES = 10 * 1024 * 1024;
export const MAX_LABEL = '10 MB';

export function fileProblem(file) {
  if (!file || typeof file.size !== 'number') return 'That is not a file.';
  if (file.size === 0) return `${file.name || 'The file'} is empty. The controller refuses an empty file.`;
  if (file.size > MAX_BYTES) return `${file.name || 'The file'} is ${(file.size / 1048576).toFixed(1)} MB. The limit is ${MAX_LABEL}.`;
  // The controller rejects names with a path separator or "..", and names that start with a dot. Say so before the upload.
  const n = String(file.name ?? '');
  if (/[\\/]/.test(n) || n.includes('..')) return `${n} has a path separator or ".." in its name. The controller refuses that. Rename the file first.`;
  if (n.startsWith('.')) return `${n} starts with a dot. The controller refuses hidden file names. Rename the file first.`;
  return '';
}

const OFFICE = {
  doc: 'Word document', docx: 'Word document', odt: 'OpenDocument text', rtf: 'Rich text document',
  xls: 'Excel workbook', xlsx: 'Excel workbook', ods: 'OpenDocument spreadsheet',
  ppt: 'PowerPoint presentation', pptx: 'PowerPoint presentation', odp: 'OpenDocument presentation',
  pdf: 'PDF document'
};
// Office documents and PDFs cannot be turned into text by this page or by the controller, so the operator is asked what to attach.
export function officeKind(name, mime = '') {
  const ext = String(name ?? '').toLowerCase().split('.').pop();
  if (OFFICE[ext] && ext !== String(name ?? '').toLowerCase()) return {ext, label: OFFICE[ext]};
  if (/officedocument|msword|ms-excel|ms-powerpoint|opendocument|application\/pdf|rtf/i.test(mime)) return {ext: ext || '', label: 'Office or PDF document'};
  return null;
}

export const imageFileName = (mime, when = new Date()) => {
  const ext = ({'image/png': 'png', 'image/jpeg': 'jpg', 'image/gif': 'gif', 'image/webp': 'webp', 'image/bmp': 'bmp', 'image/svg+xml': 'svg'})[mime] ?? 'img';
  const p = n => String(n).padStart(2, '0');
  return `pasted-image-${when.getFullYear()}${p(when.getMonth() + 1)}${p(when.getDate())}-${p(when.getHours())}${p(when.getMinutes())}${p(when.getSeconds())}.${ext}`;
};

export const isImage = mime => /^image\/(png|jpe?g|gif|webp|bmp)$/i.test(String(mime ?? ''));

// ---- chips: an inline token in the text per attachment ----
// The token is plain text, so the caret, undo and copy work in a normal textarea. It is replaced by the absolute path when the message is sent.
export function tokenFor(name, taken = []) {
  const base = String(name ?? 'file').replace(/[\[\]\r\n]/g, ' ').replace(/\s+/g, ' ').trim() || 'file';
  let token = `[file: ${base}]`, n = 2;
  while (taken.includes(token)) token = `[file: ${base} (${n++})]`;
  return token;
}

export const chipsInText = (text, chips) => (chips ?? []).filter(c => String(text ?? '').includes(c.token));

// Remove a chip from the text and remember where it was, so it can be put back.
export function removeToken(text, token) {
  const s = String(text ?? ''), at = s.indexOf(token);
  if (at < 0) return {text: s, at: -1};
  let end = at + token.length; if (s[end] === ' ' && (at === 0 || s[at - 1] === ' ' || s[at - 1] === '\n')) end++;
  return {text: s.slice(0, at) + s.slice(end), at};
}
export function insertToken(text, token, at) {
  const s = String(text ?? ''), i = at < 0 || at > s.length ? s.length : at, before = s.slice(0, i), after = s.slice(i);
  const lead = before && !/\s$/.test(before) ? ' ' : '', tail = after && !/^\s/.test(after) ? ' ' : (after ? '' : ' ');
  const head = before + lead + token + tail;
  return {text: head + after, caret: head.length};
}

// The text that is sent (M7.32). Chips that are still in the text are removed from it and their attachment IDs are sent as attachment_ids; the
// controller adds the references for the model itself, so no file path goes into the message. A chip whose record is not in the loaded list is
// reported in missing, not guessed. Returns {input, ids, missing, sent} (sent: the records, in the order of their chips).
export function serializeInput(text, chips, records) {
  let out = String(text ?? ''); const missing = [], sent = [];
  for (const c of chips ?? []) {
    if (!out.includes(c.token)) continue;
    const rec = (records ?? []).find(r => r.id === c.id);
    if (!rec || !attachmentId(rec.id)) { missing.push(c); continue; }
    out = dropToken(out, c.token); if (!sent.some(r => r.id === rec.id)) sent.push(rec);
  }
  return {input: out.trim(), ids: sent.map(r => r.id), missing, sent};
}
// Remove every copy of a token with one space next to it, so "a [file: x] b" reads "a b"; other spacing (indented code) stays as typed.
function dropToken(s, token) {
  let at;
  while ((at = s.indexOf(token)) >= 0) {
    let a = at, b = at + token.length;
    if (s[b] === ' ' && (a === 0 || s[a - 1] === ' ' || s[a - 1] === '\n')) b++;
    else if (s[a - 1] === ' ' && (b === s.length || s[b] === '\n')) a--;
    s = s.slice(0, a) + s.slice(b);
  }
  return s;
}

// ---- keys ----
export const isSendKey = e => e.key === 'Enter' && !e.isComposing && (!e.shiftKey || e.ctrlKey || e.metaKey) && !e.altKey;
export const isCtrlSend = e => e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !e.isComposing;
// A picker moves with the arrows or Ctrl+N and Ctrl+P. Returns 1, -1 or 0.
export const pickerStep = e => (e.key === 'ArrowDown' || (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && e.key.toLowerCase() === 'n') ? 1
  : e.key === 'ArrowUp' || (e.ctrlKey && !e.shiftKey && !e.altKey && !e.metaKey && e.key.toLowerCase() === 'p') ? -1 : 0);
export const pickerAccept = e => (e.key === 'Enter' || e.key === 'Tab') && !e.shiftKey && !e.ctrlKey && !e.metaKey;

// ---- history (Up and Down in the composer) ----
export function pushHistory(list, text, max = 50) {
  const t = String(text ?? '').trim(); if (!t) return list ?? [];
  const l = list ?? []; return l[l.length - 1] === t ? l : [...l, t].slice(-max);
}
// Up recalls when the caret is at the very start of an unselected text, Down when it is at the very end, so the arrows still move inside a multi-line draft.
// While a recalled message is shown on one line, Up and Down keep stepping, because the caret sits at the end after a recall.
export function historyKey(e, ta, state) {
  if (e.shiftKey || e.ctrlKey || e.metaKey || e.altKey || e.isComposing) return 0;
  if (ta.selectionStart !== ta.selectionEnd) return 0;
  const recalling = state.index !== null && state.index !== undefined, before = ta.value.slice(0, ta.selectionStart), after = ta.value.slice(ta.selectionStart);
  if (e.key === 'ArrowUp' && (ta.selectionStart === 0 || (recalling && !before.includes('\n')))) return -1;
  if (e.key === 'ArrowDown' && recalling && (ta.selectionStart === ta.value.length || !after.includes('\n'))) return 1;
  return 0;
}
// state: {index: null | number, draft: string}. Returns the next state and the text to show.
export function recall(history, state, dir, current) {
  const h = history ?? [];
  if (!h.length) return {state, text: current};
  if (dir < 0) { const i = state.index === null ? h.length - 1 : Math.max(0, state.index - 1); return {state: {index: i, draft: state.index === null ? String(current ?? '') : state.draft}, text: h[i]}; }
  if (state.index === null) return {state, text: current};
  const i = state.index + 1; return i >= h.length ? {state: {index: null, draft: ''}, text: state.draft} : {state: {index: i, draft: state.draft}, text: h[i]};
}

// ---- project references from loaded data ----
export const joinAbs = (dir, rel) => `${String(dir ?? '').replace(/\/+$/, '')}/${String(rel ?? '').replace(/^\/+/, '')}`;
export const isAbs = p => typeof p === 'string' && p.startsWith('/') && !p.includes('\0');

export const cardRef = c => `[card: ${String(c.title ?? '').replace(/[\[\]\r\n]/g, ' ').replace(/\s+/g, ' ').trim()} (${String(c.id ?? '').replace(/^card-/, '').slice(0, 8)})]`;
