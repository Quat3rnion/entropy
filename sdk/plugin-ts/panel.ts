import type { Json } from './sdk.ts';

declare global {
  interface Window {
    entropyPanel: { call(method: string, params?: object): Promise<Json> };
  }
}

/** Use in an HTML panel, not in a controller guest. */
export const panel = {
  meta: () => window.entropyPanel.call('meta'),
  config: () => window.entropyPanel.call('config'),
  log: (message: string) => window.entropyPanel.call('log', { message }),
  storage: {
    get: (key: string) => window.entropyPanel.call('storage.get', { key }),
    set: (key: string, value: Json) => window.entropyPanel.call('storage.set', { key, value }),
    remove: (key: string) => window.entropyPanel.call('storage.remove', { key })
  }
};
