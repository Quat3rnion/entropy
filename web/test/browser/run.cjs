#!/usr/bin/env node
// Entry point of `npm run test:browser`. See README.md in this folder.
const {runAll} = require('./lib.cjs');
const names = ['stacking', 'picker', 'ids', 'evidence', 'views', 'a11y', 'enrollment', 'workflow', 'explorer', 'markdown', 'navigation', 'management', 'orchestrator', 'console', 'uploads', 'routing', 'memory', 'settings', 'alignment', 'catalog', 'coherence', 'forge', 'git', 'lsp', 'capabilities', 'concurrency', 'm722', 'm723', 'm724', 'm725', 'm726', 'm727', 'm728', 'm729', 'm730', 'm731', 'm732', 'm733', 'm765', 'm766', 'egg', 'm770', 'm772', 'm773', 'm775', 'm734', 'm735', 'm736', 'm737', 'm738', 'm739'];
names.push('m779');
names.push('m778');
names.push('m780');
names.push('m781');
names.push('m782');
names.push('m783');
names.push('m784');
names.push('m785');
names.push('m786');
names.push('m787');
names.push('m789');
names.push('m790');
names.push('m791');
names.push('m792');
names.push('m793');
names.push('m794');
names.push('m796');
names.push('m797');
names.push('m740');
names.push('m799');
names.push('m798');
names.push('chat-restore');
names.push('agent-change');
names.push('updates');
names.push('connected-forge');
names.push('github-connection');
names.push('harness-notices');
names.push('auto-triage');
names.push('card-auto-triage');
names.push('card-auto-review');
const requested = process.env.SUITES?.split(',').map(n => n.trim()) ?? names;
const unknown = requested.filter(n => !names.includes(n));
if (unknown.length) { console.error(`unknown browser suites: ${unknown.join(', ')}`); process.exit(2); }
const suites = names.filter(n => requested.includes(n)).map(n => require(`./suites/${n}.cjs`));
runAll(suites).then(code => process.exit(code), e => { console.error('runner error:', e); process.exit(2); });
