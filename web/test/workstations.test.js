import {test} from 'node:test';
import assert from 'node:assert/strict';
import {fmtBytes, quotaOf, pctText, workstationOf, mapWorkstations, workstationsPath, workstationPath, RESET_PARTS, resetPart, exitText, exitTone,
  parseFooterLine, splitShellFooter, footerChips, inventoryRows} from '../src/lib/workstations.js';

const GiB = 1024 ** 3;

test('inventory filters by name and sorts by disk pressure or terminal count without moving unknown pressure first', () => {
  const list = mapWorkstations([
    {agent:'zeta', home_bytes:2, overlay_bytes:0, quota_bytes:2},
    {agent:'beta', home_bytes:3, overlay_bytes:1, quota_bytes:10, terminals:[{}]},
    {agent:'alpha'}
  ]);
  assert.deepEqual(inventoryRows(list, ' ETA ', 'disk').map(w => w.agent), ['zeta','beta']);
  assert.deepEqual(inventoryRows(list, '', 'disk').map(w => w.agent), ['zeta','beta','alpha']);
  assert.equal(inventoryRows(list, '', 'terminals')[0].agent, 'beta');
  assert.deepEqual(inventoryRows(list, '', 'name').map(w => w.agent), ['alpha','beta','zeta']);
});

test('fmtBytes formats binary units and keeps unknown', () => {
  assert.equal(fmtBytes(0), '0 B'); assert.equal(fmtBytes(512), '512 B'); assert.equal(fmtBytes(1536), '1.5 KiB');
  assert.equal(fmtBytes(12 * 1024 ** 2), '12.0 MiB'); assert.equal(fmtBytes(2 * GiB), '2.00 GiB'); assert.equal(fmtBytes(20 * GiB), '20.0 GiB');
  assert.equal(fmtBytes(3 * 1024 ** 4), '3.00 TiB');
  for (const v of [null, undefined, -1, NaN, '12']) assert.equal(fmtBytes(v), 'unknown');
});

test('quotaOf: home plus overlay against the quota, with tone thresholds', () => {
  assert.deepEqual(quotaOf(1, 1, 10), {used: 2, quota: 10, pct: 20, tone: 'ok', state: 'known'});
  assert.equal(quotaOf(79, 0, 100).tone, 'ok');
  assert.equal(quotaOf(40, 40, 100).tone, 'warn', '80% is warn');
  assert.equal(quotaOf(90, 4.9, 100).tone, 'warn');
  assert.equal(quotaOf(90, 5, 100).tone, 'bad', '95% is bad');
  assert.equal(quotaOf(200, 0, 100).pct, 200, 'over quota is not capped in the number');
  assert.equal(quotaOf(null, 1, 10).state, 'unknown', 'a missing size is unknown, not 0');
  assert.equal(quotaOf(1, undefined, 10).pct, null);
  assert.deepEqual(quotaOf(1, 2, 0), {used: 3, quota: 0, pct: null, tone: 'unknown', state: 'no_quota'});
  assert.equal(quotaOf(1, 2, null).state, 'no_quota');
});

test('pctText', () => {
  assert.equal(pctText(0), '0%'); assert.equal(pctText(0.2), '<1%'); assert.equal(pctText(42.4), '42%');
  assert.equal(pctText(99.96), '99.9%', 'not rounded up to full'); assert.equal(pctText(100), '100%'); assert.equal(pctText(null), 'unknown');
});

test('mapWorkstations maps, sorts and drops records without an agent', () => {
  const d = {workstations: [
    {project: 'p', agent: 'zed', home_bytes: 10, overlay_bytes: 5, quota_bytes: 100, overlay_available: true, terminals: [
      {session: 'ses-1', name: 'default', cwd: 'crates/harness', env_count: 2, venv: '.venv', last_command: 'cargo test', exit_code: 1, recent_commands: ['ls', '', 3, 'cargo test']}
    ]},
    {project: 'p', agent: 'amy', home_bytes: 'x', overlay_available: false},
    {project: 'p'}, null
  ]};
  const l = mapWorkstations(d);
  assert.deepEqual(l.map(w => w.agent), ['amy', 'zed']);
  assert.equal(l[0].home, null); assert.equal(l[0].q.state, 'unknown'); assert.equal(l[0].overlay_available, false); assert.deepEqual(l[0].terminals, []);
  assert.equal(l[1].q.pct, 15); assert.equal(l[1].overlay_available, true);
  assert.deepEqual(l[1].terminals[0], {session: 'ses-1', name: 'default', cwd: 'crates/harness', envCount: 2, venv: '.venv', lastCommand: 'cargo test', exit: 1, recent: ['ls', 'cargo test']});
  assert.equal(workstationOf({agent: 'a'}).overlay_available, null, 'a missing flag is unknown, not the fallback');
  assert.equal(workstationOf({agent: 'a', terminals: [{}]}).terminals[0].exit, null);
  assert.deepEqual(mapWorkstations(null), []); assert.deepEqual(mapWorkstations({}), []);
});

test('paths and reset parts', () => {
  assert.equal(workstationsPath('p 1'), '/workstations?project=p%201');
  assert.equal(workstationPath('p', 'a/b', 'reset'), '/workstations/p/a%2Fb/reset');
  assert.deepEqual(RESET_PARTS.map(p => p.value), ['overlay', 'home', 'all']);
  assert.equal(resetPart('home').label, 'Home'); assert.equal(resetPart('nope').value, 'overlay');
  assert.equal(exitText(0), 'exit 0'); assert.equal(exitText(null), ''); assert.equal(exitTone(0), 'ok'); assert.equal(exitTone(2), 'bad'); assert.equal(exitTone(null), 'unknown');
});

test('parseFooterLine: full, partial and malformed footers', () => {
  assert.deepEqual(parseFooterLine('[terminal default \u00b7 cwd crates/harness \u00b7 env +2 \u00b7 venv .venv \u00b7 exit 0]'),
    {terminal: 'default', cwd: 'crates/harness', env: 2, venv: '.venv', exit: 0});
  assert.deepEqual(parseFooterLine('[terminal build]'), {terminal: 'build', cwd: null, env: null, venv: null, exit: null});
  assert.deepEqual(parseFooterLine('[terminal web \u00b7 cwd /srv/my app \u00b7 exit -1]'), {terminal: 'web', cwd: '/srv/my app', env: null, venv: null, exit: -1});
  assert.equal(parseFooterLine('[terminal default \u00b7 env 0]').env, 0);
  for (const bad of ['', 'terminal default', '[cwd x \u00b7 terminal y]', '[terminal ]', '[terminal default \u00b7 colour red]', '[terminal default \u00b7 exit zero]',
    '[terminal default \u00b7 env two]', '[terminal default \u00b7 exit 0 \u00b7 exit 1]', '[terminal default \u00b7 cwd]', '[non-zero exit; inspect stderr and fix before retrying]',
    '[terminal default \u00b7 cwd x', null]) assert.equal(parseFooterLine(bad), null, JSON.stringify(bad));
});

test('splitShellFooter removes only a valid trailing footer', () => {
  const out = 'exit 0 applied [] denied []\nok\n[terminal default \u00b7 cwd src \u00b7 exit 0]\n';
  const r = splitShellFooter(out);
  assert.equal(r.body, 'exit 0 applied [] denied []\nok'); assert.equal(r.footer.cwd, 'src');
  assert.deepEqual(splitShellFooter('[terminal t]'), {body: '', footer: {terminal: 't', cwd: null, env: null, venv: null, exit: null}});
  const mid = 'a\n[terminal default \u00b7 exit 0]\nb';
  assert.deepEqual(splitShellFooter(mid), {body: mid, footer: null}, 'a footer that is not last stays in the output');
  const bad = 'a\n[terminal default \u00b7 exit x]';
  assert.deepEqual(splitShellFooter(bad), {body: bad, footer: null});
  assert.deepEqual(splitShellFooter(undefined), {body: '', footer: null});
});

test('footerChips', () => {
  assert.deepEqual(footerChips(null), []);
  const c = footerChips({terminal: 'default', cwd: 'src', env: 2, venv: '.venv', exit: 1});
  assert.deepEqual(c.map(x => x.text), ['default', 'src', 'env +2', 'venv .venv', 'exit 1']);
  assert.equal(c.at(-1).tone, 'bad'); assert.match(c[2].title, /2 environment changes/);
  assert.deepEqual(footerChips({terminal: 't', cwd: null, env: -1, venv: null, exit: null}).map(x => x.text), ['t', 'env -1']);
});

test('OP-15 reset parts: without the overlay only Home can be reset, and Home is the default', async () => {
  const {resetPartsFor, defaultPart} = await import('../src/lib/workstations.js');
  assert.deepEqual(resetPartsFor({overlay_available: true}).map(p => [p.value, p.disabled]), [['overlay', false], ['home', false], ['all', false]]);
  assert.deepEqual(resetPartsFor({overlay_available: null}).map(p => p.disabled), [false, false, false]);
  assert.deepEqual(resetPartsFor({overlay_available: false}).map(p => [p.value, p.disabled]), [['overlay', true], ['home', false], ['all', true]]);
  assert.equal(defaultPart({overlay_available: false}), 'home'); assert.equal(defaultPart({overlay_available: true}), 'overlay'); assert.equal(defaultPart({overlay_available: null}), 'overlay');
});

test('a restore without a known result keeps its request ID until the controller gives the result', async () => {
  const {restoreRequestId, restoreUnconfirmed, restoreAnswered} = await import('../src/lib/workstations.js');
  const id = restoreRequestId('p', 'a', 's'); assert.notEqual(restoreRequestId('p', 'a', 's'), id, 'nothing was sent yet');
  restoreUnconfirmed('p', 'a', 's', id);
  assert.equal(restoreRequestId('p', 'a', 's'), id); assert.notEqual(restoreRequestId('p', 'a', 'other'), id); assert.notEqual(restoreRequestId('p', 'b', 's'), id);
  restoreAnswered('p', 'a', 's'); assert.notEqual(restoreRequestId('p', 'a', 's'), id);
});
