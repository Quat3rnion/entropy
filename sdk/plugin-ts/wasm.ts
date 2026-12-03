/// <reference path="./wit.d.ts" />
import * as host from 'entropy:plugin/sdk@1.0.0';
import { createSdk, errorText, type Setup } from './sdk.ts';

export type { Json, Setup } from './sdk.ts';

/** Export the returned world functions from the package's entry module. */
export function definePlugin(initialize: Setup) {
  let sdk: ReturnType<typeof createSdk> | undefined;
  return {
    setup() {
      try {
        sdk = createSdk((method, params: any) => {
          switch (method) {
            case 'on': return host.on(params.event, params.handler);
            case 'before': return host.before(params.event, params.handler);
            case 'register': return host.register({ kind: params.kind, name: params.name,
              description: params.description, schemaJson: JSON.stringify(params.schema), handler: params.handler });
            case 'storage.get': return JSON.parse(host.storageGet(params.key) ?? 'null');
            case 'storage.set': return host.storageSet(params.key, JSON.stringify(params.value));
            case 'storage.remove': return host.storageRemove(params.key);
            case 'http': return host.http(params.url, Object.entries(params.headers ?? {}).map(([name, value]) => ({ name, value: String(value) })),
              Math.max(1, Math.min(30, params.timeout ?? 15)));
            case 'meta': return JSON.parse(host.meta());
            case 'config': return JSON.parse(host.config());
            case 'log': return host.log(params.message);
            default: throw new Error('Unknown SDK method');
          }
        }, host.grants());
        initialize(sdk.entropy);
      } catch (error) {
        throw errorText(error);
      }
    },
    handle(handler: number, inputJson: string) {
      try {
        if (!sdk) throw new Error('Plugin is not initialized');
        return JSON.stringify(sdk.handle(handler, JSON.parse(inputJson)));
      } catch (error) {
        throw errorText(error);
      }
    }
  };
}
