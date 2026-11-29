// Safe Markdown for agent output. Two layers:
//   1. marked parses with a custom renderer that never passes raw HTML through (it is escaped and shown as text),
//      never loads images, writes only the tags listed here and allows only http(s), same-origin paths and #anchors.
//   2. DOMPurify cleans the result again with a tag, attribute and URL allow-list (defence in depth).
// A failure at any step returns ok:false. The caller then shows the original text as plain text, so the text is never lost.
import {Marked} from 'marked';
import DOMPurify from 'dompurify';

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
    image: ({text, href}) => `<span class="md-image" title="${esc(href)}">[image: ${esc(text || 'no description')}]</span>`,
    checkbox: ({checked}) => `<span class="md-box" aria-hidden="true">${checked ? 'x' : ' '}</span><span class="sr">${checked ? 'done' : 'open'}: </span>`
  }
});

// Stage 1 only (no DOM needed). Exported for tests.
export function markdownToHtml(text) {
  const html = marked.parse(String(text ?? ''), {async: false});
  if (typeof html !== 'string') throw new Error('the parser returned no text');
  return html;
}

export const PURIFY = {
  ALLOWED_TAGS: ['h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'p', 'br', 'hr', 'ul', 'ol', 'li', 'blockquote', 'pre', 'code', 'figure', 'figcaption', 'em', 'strong', 'del', 'a', 'span',
    'table', 'thead', 'tbody', 'tr', 'th', 'td'],
  ALLOWED_ATTR: ['href', 'title', 'class', 'align', 'start', 'tabindex', 'aria-hidden'],
  ALLOW_DATA_ATTR: false, ALLOW_ARIA_ATTR: false, ALLOW_UNKNOWN_PROTOCOLS: false,
  ALLOWED_URI_REGEXP: /^(?:https?:|\/(?![/\\])|#)/i,
  RETURN_DOM: false, RETURN_DOM_FRAGMENT: false, RETURN_TRUSTED_TYPE: false
};

let hooked = false;
function purifier() {
  if (typeof window === 'undefined' || !DOMPurify.isSupported) return null;
  if (!hooked) {
    hooked = true;
    DOMPurify.addHook('afterSanitizeAttributes', node => {
      if (node.tagName === 'A') {
        const href = node.getAttribute('href') ?? '';
        if (/^https?:/i.test(href)) { node.setAttribute('target', '_blank'); node.setAttribute('rel', 'noopener noreferrer'); node.setAttribute('class', 'md-ext'); }
        else { node.removeAttribute('target'); node.removeAttribute('rel'); }
      }
      if (node.hasAttribute?.('tabindex') && node.tagName !== 'PRE') node.removeAttribute('tabindex');
      if (node.hasAttribute?.('aria-hidden') && !(node.tagName === 'SPAN' && node.classList.contains('md-box'))) node.removeAttribute('aria-hidden');
    });
  }
  return DOMPurify;
}

const cache = new Map();
// Returns {ok, html, error}. ok:false means "show the original text as plain text".
export function renderMarkdown(text, {purify = purifier()} = {}) {
  const source = String(text ?? '');
  if (source.length > MAX_RENDER_CHARS) return {ok: false, html: '', error: `the text is ${source.length} characters, over the ${MAX_RENDER_CHARS} limit`};
  const hit = purify && cache.get(source); if (hit) return hit;
  let out;
  try {
    if (!purify) throw new Error('no HTML sanitiser is available in this browser');
    const clean = purify.sanitize(markdownToHtml(source), PURIFY); // target and rel are added by the hook, never accepted from the input
    if (typeof clean !== 'string') throw new Error('the sanitiser returned no text');
    out = {ok: true, html: clean, error: ''};
  } catch (e) { return {ok: false, html: '', error: String(e?.message ?? e)}; }
  if (cache.size > 300) cache.delete(cache.keys().next().value);
  cache.set(source, out);
  return out;
}
