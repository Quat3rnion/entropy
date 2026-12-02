// The chat image lightbox (M7.32): one dialog for the whole page, mounted in App.svelte. An image opens it with the other images of the same
// message, so the arrow keys move between them. The images are found in the DOM: every [data-chat-img] in the nearest message container.
import {gallery} from './images.js';

export const lightbox = $state({open: false, items: [], index: 0});

// The message around an image, nearest kind first: an explicit group, a chat message, a card transcript message, a transcript row, one Markdown text.
const GROUPS = ['[data-img-group]', '.msg', '.ctr-msg', 'li[data-role]', '.md-wrap'];

/** Item of one image element: {src, name, alt, kind, id}. */
const itemOf = el => ({src: el.dataset.src ?? '', name: el.dataset.name ?? '', alt: el.dataset.alt ?? '', kind: el.dataset.kind ?? '', id: el.dataset.id ?? ''});

/** Open the lightbox at the image element (a [data-chat-img] or a node inside one). */
export function openImage(node) {
  const el = node?.closest?.('[data-chat-img]'); if (!el) return;
  const root = GROUPS.map(g => el.closest(g)).find(Boolean) ?? document.body;
  const list = [...root.querySelectorAll('[data-chat-img]')].filter(n => n.dataset.state !== 'error' && n.dataset.lightbox !== 'false').map(itemOf);
  const g = gallery(list.length ? list : [itemOf(el)], el.dataset.src);
  lightbox.items = g.items; lightbox.index = g.index; lightbox.open = true;
}

export function closeLightbox() { lightbox.open = false; }
