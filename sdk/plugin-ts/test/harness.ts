import { servePlugin } from '../process.ts';

// Minimal plugin for the protocol tests. Default mode registers no handlers,
// so every handle frame answers "Unknown handler". In "log" mode a handler
// calls entropy.log and swallows any error, so tests can prove a fatal
// nested framing failure poisons the stream instead of resuming mid-frame.
const mode = process.argv[2];
servePlugin((entropy) => {
  if (mode === 'log') {
    entropy.register({
      kind: 'tool',
      name: 'probe',
      description: 'Probe handler for the nested framing test',
      input_schema: {},
      handler: () => {
        try {
          entropy.log('probe');
        } catch {
          // Swallowed on purpose: the run must end, not resume.
        }
      },
    });
  }
});