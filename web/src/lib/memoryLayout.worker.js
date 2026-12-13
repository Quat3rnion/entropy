// Web Worker for lib/memoryLayout.js: lays out one memory map off the main thread. Input and output are plain data; it has no network or DOM access.
import {layoutGraph} from './memory.js';

self.onmessage = e => {
  const {id, nodes, edges} = e.data ?? {};
  try { self.postMessage({id, layout: layoutGraph(nodes, edges)}); }
  catch (err) { self.postMessage({id, error: String(err?.message ?? err)}); }
};
