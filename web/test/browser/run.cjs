#!/usr/bin/env node
// Entry point of `npm run test:browser`. See README.md in this folder.
const {runAll} = require('./lib.cjs');
const suites = ['stacking', 'picker', 'ids', 'evidence', 'views', 'a11y', 'enrollment', 'workflow', 'explorer', 'markdown', 'navigation', 'management', 'orchestrator', 'console', 'uploads', 'routing', 'memory', 'settings', 'alignment', 'catalog', 'coherence', 'forge', 'git', 'lsp', 'capabilities', 'concurrency', 'm722', 'm723', 'm724', 'm725', 'm726', 'm727', 'm728', 'm729', 'm730', 'm731', 'm732', 'm733'].map(n => require(`./suites/${n}.cjs`));
runAll(suites).then(code => process.exit(code), e => { console.error('runner error:', e); process.exit(2); });
