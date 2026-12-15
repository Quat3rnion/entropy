// Row sizes include spacing. A Fenwick tree keeps measurement and offset
// lookups logarithmic; only a change of the ordered keys rebuilds the tree.
export class VirtualRows {
  keys = [];
  indices = new Map();
  sizes = new Map();
  tree = new Float64Array(1);

  reset(keys, estimate) {
    this.keys = keys;
    this.estimate = estimate;
    this.indices = new Map();
    this.tree = new Float64Array(keys.length + 1);
    keys.forEach((key, index) => {
      this.indices.set(key, index);
      const i = index + 1, parent = i + (i & -i);
      this.tree[i] += this.sizes.get(key) ?? estimate;
      if (parent <= keys.length) this.tree[parent] += this.tree[i];
    });
    for (const key of this.sizes.keys()) if (!this.indices.has(key)) this.sizes.delete(key);
  }

  offset(index) {
    let sum = 0;
    for (let i = index; i > 0; i -= i & -i) sum += this.tree[i];
    return sum;
  }

  // Number of rows ending at or before y.
  countBefore(y) {
    let count = 0;
    for (let step = 2 ** Math.floor(Math.log2(this.keys.length)); step >= 1; step /= 2) {
      const next = count + step;
      if (next <= this.keys.length && this.tree[next] <= y) {
        y -= this.tree[next];
        count = next;
      }
    }
    return count;
  }

  measure(key, size) {
    const index = this.indices.get(key);
    const delta = size - (this.sizes.get(key) ?? this.estimate);
    if (index === undefined || !delta || size <= 0) return false;
    this.sizes.set(key, size);
    for (let i = index + 1; i < this.tree.length; i += i & -i) this.tree[i] += delta;
    return true;
  }

  anchor(top) {
    if (top <= 0 || !this.keys.length) return null;
    const index = Math.min(this.keys.length - 1, this.countBefore(top));
    return {key: this.keys[index], index, inset: top - this.offset(index)};
  }

  restore(anchor) {
    if (!anchor || !this.keys.length) return 0;
    const index = this.indices.get(anchor.key) ?? Math.min(anchor.index, this.keys.length - 1);
    return Math.min(this.offset(index) + anchor.inset, this.offset(index + 1) - 1);
  }

  window(top, height, overscan = 4, pins = []) {
    const first = Math.max(0, this.countBefore(top) - overscan);
    const bottom = top + height, end = this.countBefore(bottom);
    const stop = Math.min(this.keys.length, end + (this.offset(end) < bottom ? 1 : 0) + overscan);
    const indices = new Set();
    if (height > 0) for (let i = first; i < stop; i++) indices.add(i);
    for (const key of pins) if (this.indices.has(key)) indices.add(this.indices.get(key));
    let cursor = 0;
    const items = [...indices].sort((a, b) => a - b).map(index => {
      const before = cursor === index ? 0 : this.offset(index) - this.offset(cursor);
      cursor = index + 1;
      return {index, key: this.keys[index], before};
    });
    return {items, after: this.offset(this.keys.length) - this.offset(cursor)};
  }
}
