// Safe Markdown for agent output. Two layers:
//   1. marked parses with a custom renderer that never passes raw HTML through (it is escaped and shown as text),
//      loads only controller images (M7.32: attachment:<id>, /api/attachments/<id>/content, /api/screenshots/shot-<uuid>), writes only the tags listed here and allows only http(s), same-origin paths and #anchors.
//   2. DOMPurify cleans the result again with a tag, attribute and URL allow-list (defence in depth).
// A failure at any step returns ok:false. The caller then shows the original text as plain text, so the text is never lost.
import {Marked} from 'marked';
import DOMPurify from 'dompurify';
import {imageTarget, loadableSrc} from './images.js';
import {toolExact} from './tool-text.js';

export const MAX_RENDER_CHARS = 200_000;

const esc = s => String(s ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');

// CommonMark decodes HTML entities in a link destination (&amp; in a query string means &). marked leaves them, so decode here, once.
const NAMED = {amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0'};
export function decodeEntities(text) {
  return String(text ?? '').replace(/&(?:#(\d{1,7})|#[xX]([0-9a-fA-F]{1,6})|([A-Za-z]{2,6}));/g, (m, dec, hex, name) => {
    if (name) return NAMED[name] ?? m;
    const cp = dec ? Number(dec) : parseInt(hex, 16);
    return cp > 0 && cp <= 0x10ffff && !(cp >= 0xd800 && cp <= 0xdfff) ? String.fromCodePoint(cp) : m;
  });
}

// Classify a link target. External: http or https. Internal: a path on this origin or an anchor. Anything else is blocked
// (javascript:, data:, vbscript:, file:, mailto:, protocol-relative //host, relative file names). Spaces and other path characters
// are NOT removed: the address is validated as written, so [r](<https://ci.example/Run notes.txt>) keeps its space.
export function linkKind(href) {
  const h = String(href ?? '').trim();
  if (!h || /[\u0000-\u001f\u007f-\u009f\u2028\u2029]/.test(h)) return null; // control characters hide schemes ("java\nscript:")
  if (h.startsWith('#')) return 'internal';
  if (h.startsWith('/') && !h.startsWith('//') && !h.startsWith('/\\') && !h.includes('\\')) return 'internal';
  try { const u = new URL(h); if ((u.protocol === 'http:' || u.protocol === 'https:') && u.host && !h.includes('\\')) return 'external'; } catch { /* not absolute */ }
  return null;
}

// The attribute value for a link, or null when it must not be linked.
export function cleanHref(raw) {
  const h = decodeEntities(raw).trim();
  return linkKind(h) ? h : null;
}

const lang = l => { const w = String(l ?? '').trim().split(/\s+/)[0]; return /^[\w+#.-]{1,24}$/.test(w) ? w : ''; };

const marked = new Marked({gfm: true, breaks: false, async: false, pedantic: false});
marked.use({
  renderer: {
    html: ({text}) => esc(text),
    code: ({text, lang: l}) => { const name = lang(l); return `<figure class="md-code">${name ? `<figcaption>${esc(name)}</figcaption>` : ''}<pre tabindex="0"><code${name ? ` class="language-${esc(name)}"` : ''}>${esc(text)}</code></pre></figure>`; },
    heading(token) { const level = Math.min(6, token.depth + 2); return `<h${level} class="md-h md-h${token.depth}">${this.parser.parseInline(token.tokens)}</h${level}>`; },
    link(token) {
      const inner = this.parser.parseInline(token.tokens), href = cleanHref(token.href);
      if (!href) return `<span class="md-badlink" title="Link blocked: only http, https and same-origin addresses are linked">${inner}</span>`;
      return `<a href="${esc(href)}"${token.title ? ` title="${esc(token.title)}"` : ''}>${inner}</a>`;
    },
    // M7.32: a controller image becomes <img> (Markdown.svelte turns it into a ChatImage with loading, error and lightbox). Any other address is
    // never loaded (no tracking, no remote content): a muted line names it, with the address as a link when it is http or https.
    image: ({text, href}) => {
      const t = imageTarget(decodeEntities(href)), alt = String(text ?? '').trim();
      if (t.kind !== 'external') return `<img class="md-img" src="${esc(t.src)}" alt="${esc(alt)}" loading="lazy" decoding="async">`;
      const link = cleanHref(t.url), shown = t.url.length > 80 ? t.url.slice(0, 77) + '...' : t.url;
      return `<span class="md-img-ext">External image not loaded${alt ? `: ${esc(alt)}` : ''}${t.url ? ` ${link && linkKind(link) === 'external' ? `<a href="${esc(link)}">${esc(shown)}</a>` : `<code>${esc(shown)}</code>`}` : ''}</span>`;
    },
    checkbox: ({checked}) => `<span class="md-box" aria-hidden="true">${checked ? 'x' : ' '}</span><span class="sr">${checked ? 'done' : 'open'}: </span>`
  }
});

// Stage 1 only (no DOM needed). Exported for tests.
export function markdownToHtml(text, toolPreview = false) {
  // HTML parsing drops NUL before the DOM hooks run. Escape code-token text
  // before rendering; never change the Markdown input or link destinations.
  const options = {async: false};
  if (toolPreview) options.walkTokens = token => {
    if (token.type === 'code' || token.type === 'codespan') token.text = toolExact(token.text);
  };
  const html = marked.parse(String(text ?? ''), options);
  if (typeof html !== 'string') throw new Error('the parser returned no text');
  return html;
}

export const PURIFY = {
  ALLOWED_TAGS: ['h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'p', 'br', 'hr', 'ul', 'ol', 'li', 'blockquote', 'pre', 'code', 'figure', 'figcaption', 'em', 'strong', 'del', 'a', 'span', 'img',
    'table', 'thead', 'tbody', 'tr', 'th', 'td'],
  ALLOWED_ATTR: ['href', 'title', 'class', 'align', 'start', 'tabindex', 'aria-hidden', 'src', 'alt', 'loading', 'decoding'],
  ALLOW_DATA_ATTR: false, ALLOW_ARIA_ATTR: false, ALLOW_UNKNOWN_PROTOCOLS: false,
  ALLOWED_URI_REGEXP: /^(?:https?:|\/(?![/\\])|#)/i,
  RETURN_DOM: false, RETURN_DOM_FRAGMENT: false, RETURN_TRUSTED_TYPE: false
};

let hooked = false;
function purifier() {
  if (typeof window === 'undefined' || !DOMPurify.isSupported) return null;
  if (!hooked) {
    hooked = true;
    // For tool Markdown, clean only the visible text after entity decoding.
    // Never rewrite a link or image destination.
    DOMPurify.addHook('uponSanitizeElement', (node, _, config) => {
      if (config.TOOL_PREVIEW && node.nodeType === 3) node.data = toolExact(node.data);
    });
    DOMPurify.addHook('afterSanitizeAttributes', (node, _, config) => {
      if (config.TOOL_PREVIEW) for (const key of ['title', 'alt']) {
        if (node.hasAttribute(key)) node.setAttribute(key, toolExact(node.getAttribute(key)));
      }
      if (node.tagName === 'A') {
        const href = node.getAttribute('href') ?? '';
        if (/^https?:/i.test(href)) { node.setAttribute('target', '_blank'); node.setAttribute('rel', 'noopener noreferrer'); node.setAttribute('class', 'md-ext'); }
        else { node.removeAttribute('target'); node.removeAttribute('rel'); }
      }
      // M7.32: an image keeps its address only when it is a controller image; anything else loses src, so it never loads.
      if (node.tagName === 'IMG') {
        if (!loadableSrc(node.getAttribute('src') ?? '')) node.removeAttribute('src');
        node.setAttribute('loading', 'lazy'); node.setAttribute('decoding', 'async'); node.setAttribute('class', 'md-img');
      } else { node.removeAttribute('src'); node.removeAttribute('alt'); node.removeAttribute('loading'); node.removeAttribute('decoding'); }
      if (node.hasAttribute?.('tabindex') && node.tagName !== 'PRE') node.removeAttribute('tabindex');
      if (node.hasAttribute?.('aria-hidden') && !(node.tagName === 'SPAN' && node.classList.contains('md-box'))) node.removeAttribute('aria-hidden');
    });
  }
  return DOMPurify;
}

const cache = new Map();
// Returns {ok, html, error}. ok:false means "show the original text as plain text".
export function renderMarkdown(text, {purify = purifier(), toolPreview = false} = {}) {
  const source = String(text ?? '');
  if (source.length > MAX_RENDER_CHARS) return {ok: false, html: '', error: `the text is ${source.length} characters, over the ${MAX_RENDER_CHARS} limit`};
  const key = (toolPreview ? 'tool:' : 'text:') + source;
  const hit = purify && cache.get(key); if (hit) return hit;
  let out;
  try {
    if (!purify) throw new Error('no HTML sanitiser is available in this browser');
    const clean = purify.sanitize(markdownToHtml(source, toolPreview), toolPreview ? {...PURIFY, TOOL_PREVIEW: true} : PURIFY);
    if (typeof clean !== 'string') throw new Error('the sanitiser returned no text');
    out = {ok: true, html: clean, error: ''};
  } catch (e) { return {ok: false, html: '', error: String(e?.message ?? e)}; }
  if (cache.size > 300) cache.delete(cache.keys().next().value);
  cache.set(key, out);
  return out;
}
