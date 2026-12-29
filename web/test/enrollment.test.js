import assert from 'node:assert/strict';
import test from 'node:test';
import {sshUrlProblem, directoryProblem, shortPath, shortMiddle, remoteLabel, locationOf, newProjectFolder, projectSetupError} from '../src/lib/format.js';
import {projectList} from '../src/lib/prefs.js';

test('SSH locations survive the project list without becoming controller-local paths', () => {
  const ssh_location = {profile_id: 'host-b', directory: '/home/dev/app'};
  const [row] = projectList([{id: 'p', name: 'Remote', directory: null, ssh_location}], []).rows;
  assert.equal(row.directory, null);
  assert.deepEqual(row.ssh_location, ssh_location);
  assert.equal(locationOf(row).directory, '/home/dev/app');
  assert.equal(locationOf(row).enrolled, true);
  assert.match(projectOptions([row])[0].sub, /SSH.*\/home\/dev\/app/);
});

test('New previews exactly one child of a writable project root', () => {
  const root = {path: '/projects', can_create: true};
  assert.equal(newProjectFolder(root, '  My project ').path, '/projects/My project');
  assert.equal(newProjectFolder({...root, path: '/'}, 'demo').path, '/demo');
  for (const name of ['.', '..', '.git', 'a/b', 'a\\b', 'a\tb', 'a\0b', 'é'.repeat(128)]) {
    assert.ok(newProjectFolder(root, name).problem, name);
    assert.ok(!newProjectFolder(root, name).path);
  }
  for (const unavailable of [null, {...root, can_create: false}]) {
    assert.ok(!newProjectFolder(unavailable, 'Demo').path);
  }
  assert.ok(!newProjectFolder(root, '  ').path);
});

test('project setup distinguishes filesystem access from controller role errors', () => {
  for (const message of ['Permission denied (os error 13)', 'Read-only file system', 'EACCES']) {
    const text = projectSetupError(message);
    assert.ok(text.startsWith(message));
    assert.match(text, /controller account.*UID.*GID.*read-write/);
  }
  assert.equal(projectSetupError('The operator role is required'), 'The operator role is required');
});

test('ssh URL checks match the controller rules', () => {
  for (const ok of ['git@github.com:org/repo.git', 'ssh://git@host.example/org/repo.git', 'ssh://host:2222/srv/repo', 'git@host:path/to/repo']) assert.equal(sshUrlProblem(ok), '', ok);
  assert.equal(sshUrlProblem(''), ''); assert.equal(sshUrlProblem('   '), '');
  assert.match(sshUrlProblem('https://github.com/org/repo.git'), /HTTP and HTTPS/);
  assert.match(sshUrlProblem('http://x/y'), /HTTP and HTTPS/);
  assert.match(sshUrlProblem('git://host/repo'), /Only git@host:path/);
  assert.match(sshUrlProblem('/srv/repo'), /Expected git@host:path/);
  assert.match(sshUrlProblem('ssh://'), /Expected/);
  assert.match(sshUrlProblem('git@host'), /Expected/);
  assert.match(sshUrlProblem('git@host:repo; rm -rf /'), /metacharacters/);
  assert.match(sshUrlProblem('git@host:a b'), /metacharacters/);
  assert.match(sshUrlProblem('git@host:$(id)'), /metacharacters/);
  assert.match(sshUrlProblem('ssh://user:hunter2@host/repo'), /Passwords/);
  assert.equal(sshUrlProblem('ssh://user@host/repo'), '');
});

test('directory checks need an absolute path', () => {
  assert.equal(directoryProblem(''), ''); assert.equal(directoryProblem('/srv/repo'), '');
  assert.match(directoryProblem('repo'), /absolute/); assert.match(directoryProblem('~/repo'), /absolute/);
  assert.match(directoryProblem('/a\nb'), /control/);
});

test('short paths keep the tail and never exceed the limit', () => {
  assert.equal(shortPath('/srv/repo', 30), '/srv/repo');
  assert.equal(shortPath('/home/quaternion/Projects/Entropy', 24), '.../Projects/Entropy');
  const long = '/a/b/c/' + 'x'.repeat(80);
  assert.ok(shortPath(long, 30).length <= 30); assert.ok(shortPath(long, 30).startsWith('.../xxx'));
  assert.ok(shortPath('/arboretum/x/tmp/projects/prj-e17de20f-53b9-4224-9ee3-21ef660b918a', 26).length <= 26);
  assert.equal(shortMiddle('git@fixture:/a/b/c/fixtures/remote.git', 28).length, 28); assert.ok(shortMiddle('git@fixture:/a/b/c/fixtures/remote.git', 28).startsWith('git@fixt')); assert.ok(shortMiddle('git@fixture:/a/b/c/fixtures/remote.git', 28).endsWith('remote.git')); assert.equal(shortMiddle('git@h:r', 28), 'git@h:r');
  assert.equal(shortPath(null), '');
});

test('remote labels hide any password and location reads only the record', () => {
  assert.equal(remoteLabel('git@host:org/repo.git'), 'git@host:org/repo.git');
  assert.ok(!remoteLabel('ssh://user:hunter2@host/r').includes('hunter2'));
  assert.deepEqual(locationOf({directory: '/d', git_url: 'git@h:r', default_branch: 'main'}), {directory: '/d', remote: 'git@h:r', branch: 'main', enrolled: true, cloned: true});
  assert.equal(locationOf({id: 'p'}).enrolled, false); assert.equal(locationOf(null).enrolled, false);
});

test('project list carries location fields from the controller and not from the browser', () => {
  const ok = projectList([{id: 'a', name: 'A', created_at: '1', directory: '/d', git_url: null, default_branch: 'main'}, {id: 'b', name: 'B', created_at: '0'}], []);
  assert.equal(ok.rows[0].directory, '/d'); assert.equal(ok.rows[0].default_branch, 'main'); assert.equal(ok.rows[1].directory, null);
  const fb = projectList(null, [{id: 'r', name: 'R'}]);
  assert.equal(fb.rows[0].directory, null);
});

import {filterOptions, projectOptions, cardOptions, sessionOptions, runOptions, agentOptions, recipientOptions, planOptions, sessionRows} from '../src/lib/format.js';

test('session search and choices match both the display title and the underlying goal', () => {
  const sessions = [{id: 's', title: 'Review indexing', goal: 'Operator chat', agent: 'worker'}];
  const choices = sessionOptions(sessions);
  assert.equal(choices[0].label, 'Review indexing');
  for (const q of ['indexing', 'Operator']) {
    assert.equal(filterOptions(choices, q).length, 1);
    assert.equal(sessionRows(sessions, {q}).length, 1);
  }
});

test('option filters match every typed word against label, sub, id and keywords', () => {
  const o = cardOptions([{id: 'card-aaaa1111', title: 'Fix parser', status: 'ready'}, {id: 'card-bbbb2222', title: 'Docs', status: 'done'}]);
  assert.deepEqual(filterOptions(o, 'parser').map(x => x.value), ['card-aaaa1111']);
  assert.deepEqual(filterOptions(o, 'bbbb').map(x => x.value), ['card-bbbb2222']);
  assert.deepEqual(filterOptions(o, 'fix ready').map(x => x.value), ['card-aaaa1111']);
  assert.deepEqual(filterOptions(o, 'fix done'), []);
  assert.equal(filterOptions(o, '  ').length, 2); assert.deepEqual(filterOptions(o, 'zzz'), []);
});

test('options are built only from the lists they are given', () => {
  assert.deepEqual(projectOptions(null), []); assert.deepEqual(cardOptions(undefined), []); assert.deepEqual(sessionOptions(null), []);
  const p = projectOptions([{id: 'prj-12345678-x', name: 'Alpha', directory: '/srv/a'}, {id: 'prj-87654321-y', name: ''}]);
  assert.equal(p[0].label, 'Alpha'); assert.match(p[0].sub, /12345678/); assert.match(p[1].label, /87654321/); assert.match(p[1].sub, /no directory/);
  const r = runOptions([{id: 'run-1', card_id: 'c1', worker: 'w1', state: 'active', terminal: null}, {id: 'run-2', card_id: 'gone', worker: 'w2', state: 'terminated', terminal: 'completed'}], [{id: 'c1', title: 'Card one'}]);
  assert.equal(r[0].label, 'Card one'); assert.match(r[1].label, /card gone/); assert.match(r[1].sub, /terminated, completed/);
  assert.equal(agentOptions([{name: 'a', model: '', tool_allow: ['x']}])[0].sub, 'model caller decides | tools 1');
  assert.deepEqual(agentOptions([{name: 'a', tool_allow: []}], {name: 'orchestrator', tool_allow: []}).map(x => x.value), ['orchestrator', 'a']);
  assert.deepEqual(recipientOptions({global: {name: 'orchestrator'}}).map(x => x.value), ['orchestrator']);
  assert.equal(planOptions([{id: 'pl-1', title: 'P', status: 'draft'}])[0].label, 'P');
});

test('recipients are the union of known agents, run workers and session agents', () => {
  const o = recipientOptions({agents: [{name: 'reviewer'}], runs: [{worker: 'worker-1'}, {worker: 'reviewer'}], sessions: [{agent: 'worker-1'}, {agent: ''}]});
  assert.deepEqual(o.map(x => x.value), ['reviewer', 'worker-1']);
  assert.equal(o[0].sub, 'defined agent, run worker'); assert.deepEqual(recipientOptions(), []);
});

test('server search ids add sessions to the list rows without adding unknown ones', () => {
  const list = [{id: 's1', goal: 'alpha', agent: 'a', status: 'running', updated_at: '2'}, {id: 's2', goal: 'beta', agent: 'b', status: 'running', updated_at: '1'}];
  assert.deepEqual(sessionRows(list, {q: 'zzz'}).map(r => r.s.id), []);
  assert.deepEqual(sessionRows(list, {q: 'zzz', also: ['s2', 'not-loaded']}).map(r => r.s.id), ['s2']);
});
