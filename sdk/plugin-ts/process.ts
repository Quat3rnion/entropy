import { readSync, writeSync } from 'node:fs';
import { createSdk, errorText, type Setup } from './sdk.ts';

export type { Json, Setup } from './sdk.ts';

const LIMIT = 512 * 1024;
const PARSE_ERROR_CODE = -32700;
const INVALID_REQUEST_CODE = -32600;

/** A protocol failure on the RPC stream. Messages stay fixed and bounded, and
 * `requestId` names the frame being read when the frame still identifies one.
 * `fatal` means the stream cannot resynchronize: exit instead of guessing at a
 * boundary. */
class ProtocolError extends Error {
  code: number;
  requestId?: number;
  fatal: boolean;
  constructor(message: string, code: number, requestId?: number, fatal = false) {
    super(message);
    this.code = code;
    this.requestId = requestId;
    this.fatal = fatal;
  }
}

function truncated(): ProtocolError {
  poisoned = 'truncated RPC frame';
  return new ProtocolError('truncated RPC frame', INVALID_REQUEST_CODE, undefined, true);
}

let poisoned: string | null = null;
const decoder = new TextDecoder('utf-8', { fatal: true });
const input = Buffer.alloc(8192);
let pending = Buffer.alloc(0);
function read(): Json | undefined {
  if (poisoned !== null) throw new ProtocolError(poisoned, INVALID_REQUEST_CODE, undefined, true);
  for (;;) {
    const end = pending.indexOf(10);
    if (end >= 0) {
      // Advance past the frame before validating, so one bad frame never repeats.
      const frame = pending.subarray(0, end);
      pending = pending.subarray(end + 1);
      if (frame.length >= LIMIT) throw new ProtocolError('RPC frame exceeds size limit', INVALID_REQUEST_CODE);
      let message: Json;
      try {
        // Fatal decoding: invalid UTF-8 is malformed, never replacement characters.
        message = JSON.parse(decoder.decode(frame));
      } catch {
        throw new ProtocolError('malformed RPC frame', PARSE_ERROR_CODE);
      }
      const { jsonrpc, id } = (message ?? {}) as { jsonrpc?: unknown; id?: unknown };
      if (jsonrpc !== '2.0') {
        throw new ProtocolError('invalid RPC version', INVALID_REQUEST_CODE, typeof id === 'number' ? id : undefined);
      }
      if (typeof id !== 'number' || !Number.isInteger(id) || id < 0) {
        throw new ProtocolError('invalid RPC id', INVALID_REQUEST_CODE);
      }
      return message;
    }
    // Keep draining toward a boundary, bounded at twice the frame limit, so an
    // oversized frame can still recover instead of desynchronizing the stream.
    if (pending.length >= 2 * LIMIT) throw truncated();
    const count = readSync(0, input, 0, input.length, null);
    if (!count) {
      if (pending.length) throw truncated();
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
  for (;;) {
    let request: Json | undefined;
    try {
      request = read();
    } catch (error) {
      if (!(error instanceof ProtocolError)) throw error;
      if (error.fatal) {
        // Terminate clearly: one diagnostic line and a non-zero exit.
        writeSync(2, `plugin protocol error: ${error.message}\n`);
        process.exit(1);
      }
      // Report the protocol failure against the frame's id when the frame still
      // names one, then resume at the next boundary. Never resend: the failed
      // frame is gone and no request is replayed.
      send({ id: error.requestId ?? null, error: { code: error.code, message: error.message } });
      continue;
    }
    if (!request) break;
    const { id, method, params } = request as {
      id?: number;
      method?: string;
      params?: { capabilities?: unknown; handler?: unknown; input?: Json };
    };
    try {
      let result = null;
      if (method === 'setup') {
        // An invalid envelope is answered once and skipped; no callback runs.
        if (sdk) throw new Error('duplicate setup');
        const capabilities = params?.capabilities;
        if (!Array.isArray(capabilities) || capabilities.some((grant) => typeof grant !== 'string')) {
          throw new Error('invalid setup parameters');
        }
        sdk = createSdk(rpc, capabilities);
        initialize(sdk.entropy);
      } else if (method === 'handle' && sdk) {
        const handler = params?.handler;
        if (typeof handler !== 'number' || !Number.isInteger(handler) || handler < 0 || handler > 0xffffffff) {
          throw new Error('invalid handler');
        }
        result = sdk.handle(handler, params?.input);
      } else {
        throw new Error('unknown plugin RPC operation');
      }
      send({ id, result });
    } catch (error) {
      send({ id, error: { code: -32000, message: errorText(error) } });
    }
  }
}