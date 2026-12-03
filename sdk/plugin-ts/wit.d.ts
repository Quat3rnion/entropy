declare module 'entropy:plugin/sdk@1.0.0' {
  export function on(event: string, handler: number): void;
  export function before(event: string, handler: number): void;
  export function register(spec: {kind: string; name: string; description: string; schemaJson: string; handler: number}): void;
  export function storageGet(key: string): string | undefined;
  export function storageSet(key: string, value: string): void;
  export function storageRemove(key: string): void;
  export function http(url: string, headers: {name: string; value: string}[], timeout: number): {status: number; body: string};
  export function meta(): string;
  export function config(): string;
  export function log(message: string): void;
  export function grants(): string[];
}
