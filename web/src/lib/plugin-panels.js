import {CSP} from './interactions.js';

const PROCESS = {label: 'Higher trust: separate process', process: true};
export function pluginTrust(plugin) {
  switch (plugin?.runtime) {
    case 'rust-process':
    case 'ts-process': return PROCESS;
    case 'rust-wasm':
    case 'ts-wasm': return {label: 'WebAssembly sandbox', process: false};
    default: return {label: 'Lua sandbox', process: false};
  }
}

const open = ['meta', 'config', 'log'];
const storage = ['storage.get', 'storage.set', 'storage.remove'];

export function panelRequest(event, frame, channel, grants) {
  const m = event.data;
  if (!frame || event.source !== frame || event.origin !== 'null' || m?.channel !== channel || !grants.includes('ui:panels')) return null;
  if (!Number.isSafeInteger(m.id) || m.id < 1 || !m.params || typeof m.params !== 'object' || Array.isArray(m.params)) return null;
  if (!open.includes(m.method) && !(grants.includes('storage') && storage.includes(m.method))) return null;
  try { return JSON.stringify(m).length <= 64 * 1024 ? m : null; } catch { return null; }
}

export function pluginPanelDocument(html, channel) {
  // channel is generated here by the parent, not supplied by the panel HTML.
  return `<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${CSP}; base-uri 'none'; object-src 'none'">
<script>(() => {
  const channel = ${JSON.stringify(channel)};
  let id = 0, pending = 0;
  Object.defineProperty(window, 'entropyPanel', {value: Object.freeze({
    call(method, params = {}) {
      return new Promise((resolve, reject) => {
        if (pending >= 8) { reject(new Error('Too many pending requests')); return; }
        const {port1, port2} = new MessageChannel();
        pending++;
        const done = (fn, value) => {
          pending--;
          clearTimeout(timer);
          port1.close();
          fn(value);
        };
        const timer = setTimeout(() => done(reject, new Error('Panel SDK request was not granted or timed out')), 5000);
        port1.onmessage = ({data}) => {
          if (typeof data.error === 'string') done(reject, new Error(data.error)); else done(resolve, data.result);
        };
        try { parent.postMessage({channel, id: ++id, method, params}, '*', [port2]); }
        catch (error) { done(reject, error); }
      });
    }
  })});
})();</script>${html}`;
}
