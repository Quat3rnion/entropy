import test from 'node:test';
import assert from 'node:assert/strict';
import {approvalFor, hostInput, probeInput, toneOf} from '../src/lib/hosts.js';
import {requiredRole} from './fixtures/controller-role-lookup.js';

test('host input uses only selected references and valid SSH fields', () => {
  const form = {name: 'VM', address: 'host.lan', user: 'test', port: 22, tags: 'vm, docker',
    key: 'local', hypervisor: 'host-hyper', age: 20, runbooks: ['apt-upgrade']};
  const choices = {keys: ['local'], hosts: ['host-hyper'], recipes: ['apt-upgrade']};
  assert.deepEqual(hostInput('project-1', form, choices).payload, {
    project_id: 'project-1', name: 'VM', address: 'host.lan', user: 'test', port: 22,
    tags: ['vm', 'docker'], key_ref: 'local', hypervisor_id: 'host-hyper',
    max_dry_run_minutes: 20, runbooks: ['apt-upgrade'],
  });
  for (const patch of [{address: '-oProxyCommand'}, {key: 'typed'}, {runbooks: ['unknown']}, {tags: 'docker'}, {port: 0}]) {
    assert.ok(hostInput('project-1', {...form, ...patch}, choices).problem);
  }
});

test('probe input sends only the fields of the selected probe type', () => {
  const form = {name: 'Service', type: 'systemd', unit: 'httpd.service', port: 22, seconds: 60};
  assert.deepEqual(probeInput(form).payload, {name: 'Service', kind: {type: 'interval', seconds: 60},
    probe: {type: 'systemd', unit: 'httpd.service'}});
  assert.ok(probeInput({...form, type: 'http', path: '//outside.local', scheme: 'http'}).problem);
});

test('approval needs the exact unexpired dry-run identity and operator role', () => {
  const dry_run = {hash: 'a'.repeat(64), fingerprint: 'b'.repeat(64), expires_at: '2030-01-01T00:00:00Z'};
  const run = {state: 'awaiting_approval', dry_run};
  assert.deepEqual(approvalFor(run, Date.parse('2029-12-31')), {hash: dry_run.hash, fingerprint: dry_run.fingerprint});
  assert.equal(approvalFor(run, Date.parse('2030-01-01')), null);
  assert.equal(approvalFor({...run, state: 'unknown'}, Date.parse('2029-12-31')), null);
  assert.equal(toneOf('not_run'), 'unknown');
  assert.equal(toneOf('rollback_offered'), 'bad');
  assert.equal(requiredRole('GET', '/hosts/keys'), 'operator');
  assert.equal(requiredRole('POST', '/runbooks/card/rollback/confirm'), 'operator');
});
