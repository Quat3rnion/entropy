// Pill tab rows (t_6310847e). WebKitGTK draws overlay scrollbars on top of the content (GitHub issue #3), so a tab row that really
// scrolls keeps room under its labels. A row whose tabs fit must not keep that room: the reserved space would show as a dead gap
// along the bottom and push the pills above center. This action keeps the .overflowing class honest, set only while the content is
// wider than the box, on mount, on child changes and on resize. It cannot feed back: the room the class drives is vertical padding,
// so scrollWidth and clientWidth never change with it.
export function overflowing(node) {
  const check = () => node.classList.toggle('overflowing', node.scrollWidth > node.clientWidth);
  check();
  const ro = new ResizeObserver(check);
  ro.observe(node);
  const mo = new MutationObserver(check);
  mo.observe(node, {childList: true});
  return {destroy() { ro.disconnect(); mo.disconnect(); }};
}