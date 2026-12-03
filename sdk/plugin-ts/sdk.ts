export type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
export type Handler = (input: Json) => Json | void;
export type Registration = { name: string; description: string; input_schema: Json; kind?: 'tool' | 'command'; handler: Handler };
export type FetchOptions = { url: string; headers?: Record<string, string>; timeout?: number };
export type HttpResponse = { status: number; body: string };

type Rpc = (method: string, params?: object) => unknown;
export type Setup = (sdk: ReturnType<typeof createSdk>['entropy']) => void;

export function createSdk(rpc: Rpc, grants: string[]) {
  const handlers: Handler[] = [];
  const capabilities = new Set(grants);
  function register(method: string, spec: object, handler: Handler) {
    rpc(method, { ...spec, handler: handlers.length });
    handlers.push(handler);
  }
  const entropy = {
    grants: Object.freeze([...grants]),
    on: capabilities.has('hooks:observe') ? ({ event, handler }: { event: string; handler: Handler }) => register('on', { event }, handler) : undefined,
    before: capabilities.has('hooks:control') ? ({ event, handler }: { event: string; handler: Handler }) => register('before', { event }, handler) : undefined,
    register: capabilities.has('tools') || capabilities.has('commands') ? ({ kind = 'tool', name, description, input_schema, handler }: Registration) => {
      if (!capabilities.has(kind === 'tool' ? 'tools' : 'commands')) return;
      register('register', { kind, name, description, schema: input_schema }, handler);
    } : undefined,
    storage: capabilities.has('storage') ? {
      get: (key: string) => rpc('storage.get', { key }) as Json,
      set: (key: string, value: Json) => { rpc('storage.set', { key, value }); },
      remove: (key: string) => { rpc('storage.remove', { key }); }
    } : undefined,
    http: capabilities.has('http:fetch') ? (params: FetchOptions) => rpc('http', params) as HttpResponse : undefined,
    json: { encode: JSON.stringify, decode: (text: string) => JSON.parse(text) as Json },
    log: (message: string) => { rpc('log', { message }); },
    get config() { return rpc('config') as Record<string, Json>; },
    get meta() { return rpc('meta') as { id: string; name: string; version: string }; }
  };
  return {
    entropy,
    handle(handler: number, input: Json): Json {
      const callback = handlers[handler];
      if (!callback) throw new Error('Unknown handler');
      return callback(input) ?? null;
    }
  };
}

export const errorText = (error: unknown): string => {
  if (typeof error === 'object' && error !== null && 'payload' in error) return String(error.payload);
  return error instanceof Error ? error.message : String(error);
};
