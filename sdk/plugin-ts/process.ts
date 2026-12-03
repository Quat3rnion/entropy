import { readSync, writeSync } from 'node:fs';
import { createSdk, errorText, type Setup } from './sdk.ts';

export type { Json, Setup } from './sdk.ts';

const LIMIT = 512 * 1024;
const input = Buffer.alloc(8192);
let pending = Buffer.alloc(0);
function read() {
  for (;;) {
    const end = pending.indexOf(10);
    if (end >= 0) {
      if (end >= LIMIT) throw new Error('RPC frame exceeds size limit');
      const message = JSON.parse(pending.subarray(0, end).toString('utf8'));
      pending = pending.subarray(end + 1);
      if (message?.jsonrpc !== '2.0') throw new Error('Invalid RPC version');
      return message;
    }
    if (pending.length >= LIMIT) throw new Error('RPC frame exceeds size limit');
    const count = readSync(0, input, 0, input.length, null);
    if (!count) {
      if (pending.length) throw new Error('Truncated RPC frame');
      return undefined;
    }
    pending = Buffer.concat([pending, input.subarray(0, count)]);
  }
}
function send(data: object) {
  const bytes = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...data }) + '\n');
  if (bytes.length > LIMIT) throw new Error('RPC frame exceeds size limit');
  for (let offset = 0; offset < bytes.length;) {
    offset += writeSync(1, bytes, offset, bytes.length - offset);
  }
}

/** Run the package entry over private stdio. Write logs with SDK log, not console.log. */
export function servePlugin(initialize: Setup) {
  let sdk: ReturnType<typeof createSdk> | undefined;
  let next = 0;
  function rpc(method: string, params?: object) {
    const id = ++next;
    send({ id, method, params });
    const reply = read();
    if (reply?.id !== id) throw new Error('Invalid controller reply');
    if (reply.error) throw new Error(reply.error.message);
    return reply.result;
  }
  for (let request; (request = read());) {
    const { id, method, params } = request;
    try {
      let result = null;
      if (method === 'setup' && !sdk) {
        sdk = createSdk(rpc, params.capabilities);
        initialize(sdk.entropy);
      } else if (method === 'handle' && sdk) {
        result = sdk.handle(params.handler, params.input);
      } else {
        throw new Error('Unknown plugin RPC operation');
      }
      send({ id, result });
    } catch (error) {
      send({ id, error: { code: -32000, message: errorText(error) } });
    }
  }
}
