// View helpers for the dependency graph (GraphView). Pure functions, so node tests cover them.
// Coordinates: a layout point p is drawn at view.x + p * view.k in the graph box.

// The smallest zoom that the graph opens at. Node subtitles are 11px at 100%, so this keeps them at 10 CSS px.
export const GRAPH_READABLE_K = 10 / 11;

// The first view of a graph. A graph that fits the box at a readable zoom is fitted and centred. A larger graph
// opens at the readable floor instead of shrinking to tiny text: it starts with the first layers (left edge) and the
// top rows, and `partial` says that part of it is outside the box.
export function startView(graph, size, floor = GRAPH_READABLE_K) {
  const fitK = Math.min(1, size.width / graph.width, size.height / graph.height);
  const k = fitK >= floor ? fitK : floor;
  const w = graph.width * k, h = graph.height * k;
  const x = w <= size.width ? (size.width - w) / 2 : 0, y = h <= size.height ? (size.height - h) / 2 : 0;
  return {k, x, y, partial: fitK < floor};
}

// Pan the least distance that brings node `n` inside the box with `margin` px clear on each side. A node larger than
// the box aligns its start. When no pan is needed, the same view object is returned.
export function revealView(view, n, size, margin = 12) {
  const axis = (off, pos, len, box) => {
    const s = off + pos * view.k, l = len * view.k;
    if (l > box - 2 * margin || s < margin) return off + (margin - s);
    if (s + l > box - margin) return off - (s + l - (box - margin));
    return off;
  };
  const x = axis(view.x, n.x, n.w, size.width), y = axis(view.y, n.y, n.h, size.height);
  return x === view.x && y === view.y ? view : {...view, x, y};
}

// For each node id: the ids it waits for (its parents) and the ids it blocks (its children), in edge order.
export function relations(graph) {
  const m = new Map(graph.nodes.map(n => [n.id, {waits: [], blocks: []}]));
  for (const e of graph.edges) { m.get(e.to)?.waits.push(e.from); m.get(e.from)?.blocks.push(e.to); }
  return m;
}
