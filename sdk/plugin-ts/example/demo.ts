import type { Json, Setup } from '../sdk.ts';

export const demo: Setup = entropy => {
  entropy.on?.({ event: 'session_start', handler: event => {
    entropy.storage?.set('session', (event as Record<string, Json>).session_id);
    entropy.log(`started ${entropy.meta.id}`);
  } });
  entropy.before?.({ event: 'tool_call', handler: event => {
    if ((event as Record<string, Json>).tool === 'demo_block') return { block: true, reason: 'demo blocked' };
  } });
  entropy.register?.({ name: 'check', description: 'Read the recorded session', input_schema: { type: 'object' },
    handler: input => {
      const args = input as Record<string, Json>;
      if (args.spin) for (;;) { /* bounded by the controller */ }
      if (args.crash) {
        entropy.storage?.set('session', 'not committed');
        throw new Error('demo crash');
      }
      if (args.url) {
        if (!entropy.http) return { error: 'http:fetch is not granted' };
        try { entropy.http({ url: String(args.url) }); }
        catch (err) { return { error: String(err) }; }
      }
      return { session: entropy.storage?.get('session') ?? null, config: entropy.config.note ?? null, meta: entropy.meta };
    }
  });
};
