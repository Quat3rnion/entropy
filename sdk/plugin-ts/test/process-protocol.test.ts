// Focused regression for 7.05: malformed input frames must produce a bounded
// JSON-RPC error, invalid envelopes must be rejected without invoking
// callbacks, the guest must recover at the next frame boundary (or terminate
// clearly on loss of framing), and nothing may be replayed.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

const harness = path.join(path.dirname(fileURLToPath(import.meta.url)), 'harness.ts');
const LIMIT = 512 * 1024;

interface Run {
  code: number | null;
  frames: Record<string, unknown>[];
  stderr: string;
}

function collect(child: import('node:child_process').ChildProcess) {
  let out = '';
  let err = '';
  child.stdout.on('data', (chunk) => (out += chunk));
  child.stderr.on('data', (chunk) => (err += chunk));
  return {
    done: new Promise<Run>((resolve, reject) => {
      child.on('error', reject);
      child.on('close', (code) =>
        resolve({
          code,
          frames: out.split('\n').filter(Boolean).map((line) => JSON.parse(line)),
          stderr: err,
        }),
      );
    }),
    lines: () => out.split('\n').filter(Boolean).map((line) => JSON.parse(line)),
    errors: () => err,
  };
}

function run(frames: (string | Buffer)[], mode?: string): Promise<Run> {
  const args = [harness];
  if (mode) args.push(mode);
  const child = spawn(process.execPath, args, { stdio: ['pipe', 'pipe', 'pipe'] });
  const seen = collect(child);
  for (const frame of frames) child.stdin.write(frame);
  child.stdin.end();
  return seen.done;
}

// Interactive session for tests that must answer plugin RPC requests.
function session(mode: string) {
  const child = spawn(process.execPath, [harness, mode], { stdio: ['pipe', 'pipe', 'pipe'] });
  const seen = collect(child);
  const queue: Record<string, unknown>[] = [];
  const waiters: ((frame: Record<string, unknown>) => void)[] = [];
  child.stdout.on('data', (chunk: Buffer) => {
    let text = chunk.toString('utf8');
    for (;;) {
      const end = text.indexOf('\n');
      if (end < 0) break;
      const frame = JSON.parse(text.slice(0, end));
      text = text.slice(end + 1);
      const waiter = waiters.shift();
      if (waiter) waiter(frame);
      else queue.push(frame);
    }
  });
  return {
    write: (data: string | Buffer) => child.stdin.write(data),
    end: () => child.stdin.end(),
    next: (): Promise<Record<string, unknown>> => {
      const queued = queue.shift();
      if (queued) return Promise.resolve(queued);
      return new Promise((resolve) => waiters.push(resolve));
    },
    done: seen.done,
  };
}

const setup = (id: number, capabilities: unknown = []) =>
  `${JSON.stringify({ jsonrpc: '2.0', id, method: 'setup', params: { capabilities } })}\n`;
const handle = (id: number, handler: unknown) =>
  `${JSON.stringify({ jsonrpc: '2.0', id, method: 'handle', params: { handler, input: null } })}\n`;

async function main() {
  // Malformed frame: bounded parse error, then the adjacent valid frames still run.
  {
    const run1 = await run(['{oops\n', setup(1), handle(2, 0)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 3, 'one reply per frame, no extras');
    assert.equal(run1.frames[0].id, null);
    assert.deepEqual(run1.frames[0].error, { code: -32700, message: 'malformed RPC frame' });
    assert.equal(run1.frames[1].id, 1);
    assert.ok('result' in (run1.frames[1] as object));
    assert.equal(run1.frames[2].id, 2, 'the loop recovered and answered the next frame');
  }

  // Invalid version: the error names the frame's own id.
  {
    const run1 = await run([`${JSON.stringify({ jsonrpc: '1.0', id: 7 })}\n`, setup(1)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 2);
    assert.equal(run1.frames[0].id, 7);
    assert.deepEqual(run1.frames[0].error, { code: -32600, message: 'invalid RPC version' });
    assert.equal(run1.frames[1].id, 1);
  }

  // Oversized frame: drained to its boundary, reported once, recovery continues.
  {
    const oversized = `${JSON.stringify({ jsonrpc: '2.0', id: 3, padding: 'x'.repeat(LIMIT) })}\n`;
    const run1 = await run([oversized, setup(1)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 2);
    assert.equal(run1.frames[0].id, null);
    assert.deepEqual(run1.frames[0].error, { code: -32600, message: 'RPC frame exceeds size limit' });
    assert.equal(run1.frames[1].id, 1);
  }

  // Truncation at EOF: terminate clearly with a non-zero exit and one diagnostic line.
  {
    const run1 = await run([setup(1), '{"jsonrpc":"2.0",']);
    assert.notEqual(run1.code, 0, 'truncated input must not exit cleanly');
    assert.match(run1.stderr, /truncated RPC frame/);
    assert.equal(run1.frames.length, 1, 'only the completed frame is answered');
    assert.equal(run1.frames[0].id, 1);
  }

  // Invalid UTF-8: rejected as malformed, never accepted via replacement characters.
  {
    const invalid = Buffer.concat([
      Buffer.from('{"jsonrpc":"2.0","id":4,"p":"'),
      Buffer.from([0xc3, 0x28]),
      Buffer.from('"}\n'),
    ]);
    const run1 = await run([invalid, setup(1)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 2);
    assert.equal(run1.frames[0].id, null);
    assert.deepEqual(run1.frames[0].error, { code: -32700, message: 'malformed RPC frame' });
    assert.equal(run1.frames[1].id, 1);
  }

  // Missing id: rejected without invoking the setup callback; the next frame still runs.
  {
    const run1 = await run([
      `${JSON.stringify({ jsonrpc: '2.0', method: 'setup', params: { capabilities: [] } })}\n`,
      setup(1),
    ]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 2);
    assert.equal(run1.frames[0].id, null);
    assert.deepEqual(run1.frames[0].error, { code: -32600, message: 'invalid RPC id' });
    assert.equal(run1.frames[1].id, 1);
  }

  // Duplicate setup: rejected once; the loop keeps serving.
  {
    const run1 = await run([setup(1), setup(2), handle(3, 0)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 3);
    assert.equal(run1.frames[1].id, 2);
    assert.deepEqual(run1.frames[1].error, { code: -32000, message: 'duplicate setup' });
    assert.equal(run1.frames[2].id, 3);
  }

  // Invalid handler: rejected without touching the handler table; the loop keeps serving.
  {
    const run1 = await run([setup(1), handle(2, '0'), handle(3, 0)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 3);
    assert.equal(run1.frames[1].id, 2);
    assert.deepEqual(run1.frames[1].error, { code: -32000, message: 'invalid handler' });
    assert.equal(run1.frames[2].id, 3);
  }

  // Malformed setup parameters: rejected without running initialize; a valid setup then works.
  {
    const run1 = await run([setup(1, 'nope'), setup(2)]);
    assert.equal(run1.code, 0, run1.stderr);
    assert.equal(run1.frames.length, 2);
    assert.equal(run1.frames[0].id, 1);
    assert.deepEqual(run1.frames[0].error, { code: -32000, message: 'invalid setup parameters' });
    assert.equal(run1.frames[1].id, 2, 'the valid setup still ran exactly once');
    assert.ok('result' in (run1.frames[1] as object));
  }

  // Fatal nested framing loss swallowed by the callback: the stream is poisoned,
  // the request is written exactly once, and the run ends non-zero.
  {
    const active = session('log');
    active.write(setup(1, ['tools']));
    const register = await active.next();
    assert.equal(register.method, 'register', 'setup registered the probe handler once');
    active.write(`${JSON.stringify({ jsonrpc: '2.0', id: register.id, result: null })}\n`);
    const settled = await active.next();
    assert.equal(settled.id, 1);
    assert.ok('result' in (settled as object), 'the setup frame was answered once');
    active.write(handle(2, 0));
    const log = await active.next();
    assert.equal(log.method, 'log', 'the handler called entropy.log once');
    active.write('{"jsonrpc":"2.0","id":1,"result":');
    active.end();
    const run1 = await active.done;
    assert.notEqual(run1.code, 0, 'a poisoned stream must not exit cleanly');
    assert.match(run1.stderr, /truncated RPC frame/);
    assert.equal(run1.frames.length, 4, 'register request, setup answer, one log request, handle reply');
    assert.equal(run1.frames.filter((frame) => frame.method === 'log').length, 1, 'no replay');
    assert.equal(run1.frames[3].id, 2);
  }

  console.log('process-protocol: 10 passed');
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});