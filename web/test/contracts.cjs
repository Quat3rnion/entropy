// Use the same controller and policy checks as the Rust test suite.
const {execFileSync} = require('node:child_process');
const {resolve} = require('node:path');
const {statSync} = require('node:fs');

const root = resolve(__dirname, '../..');
execFileSync('cargo', [
  'test', '--locked', '-p', 'harness', '--lib', '--',
  'panel_role_hints_match_authorization', 'workflow_hints_match_the_phase_transitions'
], {cwd: root, env: {...process.env, ENTROPY_GENERATE_PANEL: '1'}, stdio: 'inherit'});
for (const file of ['../../target/entropy-contracts/controller-route-hints.json', '../../target/entropy-contracts/controller-card-moves.json', 'openapi.json']) {
  const path = resolve(root, 'target/entropy-contracts', file);
  if (!statSync(path).isFile()) throw new Error(`Missing panel contract: ${path}`);
}
