// Images in the chat (M7.32). Pure helpers: no DOM, no network.
// Only two kinds of image address are loaded by the page: a controller attachment (/api/attachments/<id>/content, or attachment:<id> in
// Markdown) and a browser screenshot (/api/screenshots/shot-<uuid>). Every other image address (http, https, data, a relative name) is
// never loaded, so an answer cannot track the operator or pull in remote content; it is shown as a muted line with the address.
import {toolExact, toolProse} from './tool-text.js';
import {apiUrl, apiPathOf} from './api.js';

/** A browser screenshot ID: shot-<uuid> (the same rule as toolfmt.js shotId; kept here so the two modules do not import each other). */
export const shotId = v => (typeof v === 'string' && /^shot-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(v) ? v : '');

/** An attachment ID the controller made. Letters, digits, "-" and "_" only, 1 to 128 characters: no dot, slash, percent or space,
 *  so an ID can never change the path it is put into. Returns the ID or ''. */
export const attachmentId = v => (typeof v === 'string' && /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/.test(v) ? v : '');

export const attachmentSrc = id => (attachmentId(id) ? apiUrl(`/attachments/${id}/content`) : '');
export const attachmentRecordPath = id => (attachmentId(id) ? `/attachments/${id}` : '');
export const screenshotSrc = id => (shotId(id) ? apiUrl(`/screenshots/${shotId(id)}`) : '');

/** The image types the controller serves inline. Other files download. */
export const isInlineImage = mime => /^image\/(png|jpe?g|webp|gif)$/i.test(String(mime ?? '').trim());

/**
 * Classify the address of a Markdown image.
 *  {kind: 'attachment', id, src} for attachment:<id>, /api/attachments/<id>/content and the same address under the panel's path prefix;
 *  {kind: 'screenshot', id, src} for /api/screenshots/shot-<uuid> and the prefixed form;
 *  {kind: 'external', url} for anything else that is not empty (never loaded).
 */
export function imageTarget(href) {
  const h = String(href ?? '').trim();
  if (!h) return {kind: 'external', url: ''};
  let m = /^attachment:([^\s]*)$/i.exec(h);
  if (m) { const id = attachmentId(m[1]); return id ? {kind: 'attachment', id, src: attachmentSrc(id)} : {kind: 'external', url: h}; }
  // The controller path of a root '/api/...' address or of the panel's own prefixed API base (5.16); '' for every other address.
  const p = apiPathOf(h);
  if (p) {
    m = /^\/attachments\/([^/?#]*)\/content$/.exec(p);
    if (m) { const id = attachmentId(m[1]); return id ? {kind: 'attachment', id, src: attachmentSrc(id)} : {kind: 'external', url: h}; }
    m = /^\/screenshots\/([^/?#]*)$/.exec(p);
    if (m && shotId(m[1])) return {kind: 'screenshot', id: m[1], src: screenshotSrc(m[1])};
  }
  return {kind: 'external', url: h};
}

/** True when the page may load this image address (the sanitiser checks every <img> with it). */
export const loadableSrc = src => { const t = imageTarget(src); return t.kind !== 'external' && t.src === String(src ?? ''); };

export const KIND_LABEL = {upload: 'uploaded', generated: 'generated', screenshot: 'screenshot', mcp: 'MCP image'};
export const kindLabel = k => KIND_LABEL[k] ?? '';

/** The attachment ID in a tool output: JSON {"attachment_id": ...} or a line "attachment_id: <id>". '' when none is valid. */
export function outputAttachmentId(output) {
  const s = String(output ?? '');
  const t = s.trim();
  if (t.startsWith('{')) { try { const j = JSON.parse(t); const id = attachmentId(j?.attachment_id); if (id) return id; } catch { /* not JSON */ } }
  const m = /^[ \t]*attachment_id:[ \t]*(\S+)[ \t]*$/m.exec(s);
  return m ? attachmentId(m[1]) : '';
}

/** The alt text of an "embed: ![alt](attachment:<id>)" line, or ''. */
export function embedAlt(output, id) {
  const m = /^[ \t]*embed:[ \t]*!\[([^\]\n]*)\]\(attachment:([^)\s]+)\)/m.exec(String(output ?? ''));
  return m && (!id || m[2] === id) ? m[1].trim() : '';
}

export const IMAGE_TOOLS = ['provider_image_generate', 'provider_image_edit'];

/**
 * The image a tool call produced: {id, src, kind, alt, shot} or null.
 *  provider_image_generate and provider_image_edit: the attachment in their output (kind 'generated').
 *  browser: the screenshot's attachment_id when the controller sent one, else the screenshot ID (kind 'screenshot').
 * An output that reports an error yields nothing.
 */
export function toolImage(name, output, args = null) {
  const s = String(output ?? '');
  if (/^\s*error:/i.test(s)) return null;
  if (IMAGE_TOOLS.includes(name)) {
    const id = outputAttachmentId(s); if (!id) return null;
    const prompt = typeof args?.prompt === 'string' ? args.prompt.trim().slice(0, 120) : '';
    return {id, src: attachmentSrc(id), kind: 'generated', alt: toolExact(embedAlt(s, id) || prompt || 'Generated image'), shot: ''};
  }
  if (name === 'browser') {
    let j = null; try { j = JSON.parse(s); } catch { return null; }
    if (!j || typeof j !== 'object' || Array.isArray(j)) return null;
    const title = typeof j.title === 'string' && j.title.trim() ? toolProse(j.title.trim()) || 'Screenshot of the page' : 'Screenshot of the page';
    const id = attachmentId(j.attachment_id), shot = shotId(j.id);
    if (id) return {id, src: attachmentSrc(id), kind: 'screenshot', alt: title, shot};
    if (shot) return {id: '', src: screenshotSrc(shot), kind: 'screenshot', alt: title, shot};
  }
  return null;
}

/** Images of a run of tool calls ({name, args, output}), in order, without repeats. */
export function callImages(calls) {
  const out = [], seen = new Set();
  for (const c of Array.isArray(calls) ? calls : []) {
    const img = toolImage(c?.name, c?.output, c?.args);
    if (img && !seen.has(img.src)) { seen.add(img.src); out.push(img); }
  }
  return out;
}

/** The IDs of a recorded "attachments" transcript entry (JSON {"ids": [...]}), or null when the text is not such an entry. */
export function parseAttachmentsEntry(text) {
  try {
    const j = JSON.parse(String(text ?? ''));
    if (!j || typeof j !== 'object' || !Array.isArray(j.ids)) return null;
    return [...new Set(j.ids.map(attachmentId).filter(Boolean))];
  } catch { return null; }
}

/**
 * Fold "attachments" entries into the user entry before them: a list of {role, text, ...} becomes the same list without those entries,
 * and the user entry gets attachments: [ids]. An entry that cannot be read, or that has no user entry before it, stays as it is.
 * set(e, ids) returns the user entry with the IDs.
 */
export function foldAttachments(list, set = (e, ids) => ({...e, attachments: ids})) {
  const out = [];
  for (const e of Array.isArray(list) ? list : []) {
    if (e?.role === 'attachments') {
      const ids = parseAttachmentsEntry(e.text), last = out.at(-1);
      if (ids && last?.role === 'user') { out[out.length - 1] = set(last, [...(last.attachments ?? []), ...ids.filter(i => !(last.attachments ?? []).includes(i))]); continue; }
    }
    out.push(e);
  }
  return out;
}

/** The status text of an image that did not load. */
export function unavailableReason(status) {
  if (status === 404) return 'The controller has no such file (HTTP 404). It may have been removed.';
  if (status === 401) return 'Sign in to see it (HTTP 401).';
  if (status === 403) return 'Your role may not read it (HTTP 403).';
  if (status === 415) return 'The file is not an image the browser can show (HTTP 415).';
  if (typeof status === 'number' && status >= 500) return `The controller failed to serve it (HTTP ${status}).`;
  if (typeof status === 'number' && status >= 200 && status < 300) return 'The browser could not decode the file as an image.';
  if (typeof status === 'number' && status > 0) return `HTTP ${status}.`;
  return '';
}

/** Lightbox items from a list of {src, ...}: repeats removed, order kept. The index of current (by src) or 0. */
export function gallery(items, currentSrc) {
  const out = [], seen = new Set();
  for (const it of Array.isArray(items) ? items : []) if (it?.src && !seen.has(it.src)) { seen.add(it.src); out.push(it); }
  return {items: out, index: Math.max(0, out.findIndex(x => x.src === currentSrc))};
}

/** Next index for a lightbox key: ArrowRight/ArrowDown +1, ArrowLeft/ArrowUp -1, Home, End. Wraps. null for other keys. */
export function galleryStep(key, index, count) {
  if (count < 1) return null;
  if (key === 'ArrowRight') return (index + 1) % count;
  if (key === 'ArrowLeft') return (index - 1 + count) % count;
  if (key === 'Home') return 0;
  if (key === 'End') return count - 1;
  return null;
}

/** The box to reserve for a thumbnail of natural size w x h at a maximum height and width. */
export function fitBox(w, h, maxH, maxW = Infinity) {
  if (!(w > 0 && h > 0)) return null;
  const s = Math.min(1, maxH / h, maxW / w);
  return {w: Math.round(w * s), h: Math.round(h * s)};
}
