import {test} from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {ROLES, passwordProblem, passwordPayload, authFailure, blankSchedule, intervalSeconds, scheduleProblem, schedulePayload, frequentWarning, intervalText, kindText, normaliseKind, sortSchedules, noteTone, unreadCount, notificationQuery, notificationPageQuery, notificationCountQuery, NOTE_PAGE, sortNotes, targetOf, runResult, runsSummary, cardSchedulePayload, kindProblem, configDraft, configParse, configProblem, sameJson, RUNTIME} from '../src/lib/settings.js';

test('password form: name, role, password and a matching repeat; the payload carries the password once and nothing else', () => {
  const f = {name: ' ana ', role: 'admin', password: 'twelve chars', confirm: 'twelve chars'}; assert.equal(passwordProblem(f), ''); assert.deepEqual(passwordPayload(f), {name: 'ana', role: 'admin', password: 'twelve chars'});
  assert.match(passwordProblem({...f, name: ' '}), /user name/); assert.match(passwordProblem({...f, role: 'root'}), /role/); assert.match(passwordProblem({...f, password: ' ', confirm: ' '}), /password/); assert.match(passwordProblem({...f, confirm: 'x'}), /differ/); assert.deepEqual(ROLES, ['viewer', 'operator', 'admin', 'owner']);
  assert.equal(authFailure('/auth/password: an owner session is required (401)'), 'unauthorised'); assert.equal(authFailure('x (404)'), 'missing'); assert.equal(authFailure('x (400)'), 'refused');
});
test('schedule form: project, card, HH:MM in UTC or a whole interval; the payload is the controller shape', () => {
  const d = {...blankSchedule(), project: 'prj-1', card: 'card-1'}; assert.equal(scheduleProblem(d), ''); assert.deepEqual(schedulePayload(d), {project_id: 'prj-1', target: {type: 'card', id: 'card-1'}, card_id: 'card-1', kind: {type: 'daily', time: '09:00'}});
  assert.match(scheduleProblem({...d, project: ''}), /project/); assert.match(scheduleProblem({...d, card: ''}), /card/); for (const t of ['9:00', '24:00', '09:60', '', 'ab:cd']) assert.match(scheduleProblem({...d, time: t}), /HH:MM/, t);
  const i = {...d, type: 'interval', every: 2, unit: 'hours'}; assert.equal(intervalSeconds(i), 7200); assert.deepEqual(schedulePayload(i).kind, {type: 'interval', seconds: 7200}); assert.match(scheduleProblem({...i, every: 0}), /at least 1/); assert.match(scheduleProblem({...i, every: 1.5}), /whole number/); assert.equal(frequentWarning({...i, every: 30, unit: 'seconds'}) !== '', true); assert.equal(frequentWarning(i), '');
});
test('schedule text and the controller kind shapes', () => {
  assert.equal(intervalText(86400), 'every 1 day'); assert.equal(intervalText(7200), 'every 2 hours'); assert.equal(intervalText(90), 'every 90 seconds'); assert.equal(intervalText(60), 'every 1 minute'); assert.equal(intervalText(0), 'unknown interval');
  assert.equal(kindText({type: 'daily', time: '09:00'}), 'daily at 09:00 UTC'); assert.equal(kindText(null), 'unknown schedule');
  assert.deepEqual(normaliseKind({daily: {time: '01:02'}}), {type: 'daily', time: '01:02'}); assert.deepEqual(normaliseKind({interval: {seconds: 5}}), {type: 'interval', seconds: 5}); assert.deepEqual(normaliseKind({type: 'daily', time: '03:04'}), {type: 'daily', time: '03:04'}); assert.equal(normaliseKind('x'), null);
  assert.deepEqual(sortSchedules([{id: 'a', enabled: false, next_at: '1'}, {id: 'b', enabled: true, next_at: '3'}, {id: 'c', enabled: true, next_at: '2'}]).map(x => x.id), ['c', 'b', 'a']);
});
test('notifications: tones, unread count, query and order', () => {
  assert.equal(noteTone('failed'), 'bad'); assert.equal(noteTone('question'), 'warn'); assert.equal(noteTone('weird'), 'unknown'); assert.equal(unreadCount([{read: false}, {read: true}, {}]), 2); assert.equal(notificationQuery(true), '?unread=1'); assert.equal(notificationQuery(false), '');
  // 6.04: the inbox reads bounded pages; an older page continues exclusively from the last
  // loaded row's at|id. The page query never omits the limit.
  assert.equal(notificationPageQuery(false), `?limit=${NOTE_PAGE}`);
  assert.equal(notificationPageQuery(true), `?unread=1&limit=${NOTE_PAGE}`);
  assert.equal(notificationPageQuery(true, '2026-01-01T00:00:00Z|note-1'), `?unread=1&limit=${NOTE_PAGE}&cursor=${encodeURIComponent('2026-01-01T00:00:00Z|note-1')}`);
  assert.equal(notificationPageQuery(false, null), `?limit=${NOTE_PAGE}`);
  assert.equal(notificationCountQuery(true), '?unread=1&count=1');
  assert.equal(notificationCountQuery(false), '?unread=0&count=1');
  assert.deepEqual(sortNotes([{id: 1, at: '2026-01-01'}, {id: 2, at: '2026-02-01'}]).map(n => n.id), [2, 1]);
});
test('extension config: a secret-shaped config is never put in the editor; JSON is checked; the hint mirrors the controller', () => {
  assert.deepEqual(configDraft({a: 1}, {a: 1}), {text: '{\n  "a": 1\n}', hidden: false}); assert.deepEqual(configDraft({token: 'x'}, {token: '[redacted]'}), {text: '', hidden: true});
  assert.match(configParse('').error, /JSON/); assert.match(configParse('{').error, /Not valid JSON/); assert.match(configParse('[1]').error, /object/); assert.deepEqual(configParse('{"a":1}').value, {a: 1});
  assert.equal(configProblem('skill', {instructions: 'x'}), ''); assert.match(configProblem('skill', {instructions: ' '}), /instructions/); assert.match(configProblem('mcp', {}), /command.*url/); assert.equal(configProblem('mcp', {command: 'docs-mcp', args: ['--x']}), ''); assert.match(configProblem('mcp', {command: 'a b'}), /one program/); assert.match(configProblem('mcp', {command: 'a;b'}), /one program/); assert.equal(configProblem('mcp', {url: 'https://x'}), ''); assert.match(configProblem('mcp', {url: ' '}), /url/);
  assert.ok(sameJson({a: [1]}, {a: [1]})); assert.ok(!sameJson({a: 1}, {a: 2})); assert.ok(sameJson({b: 1, a: {d: 1, c: 2}}, {a: {c: 2, d: 1}, b: 1}));
});
test('runtime list names every process-start setting once and marks secrets', () => {
  const names = RUNTIME.map(r => r.name); assert.equal(new Set(names).size, names.length); for (const n of ['ENTROPY_LISTEN', 'ENTROPY_STATE_DIR', 'ENTROPY_CAPACITY', 'ENTROPY_REQUIRE_AUTH', 'ENTROPY_OTLP_ENDPOINT']) assert.ok(names.includes(n), n); assert.ok(RUNTIME.find(r => r.name === 'ENTROPY_SECRET_KEY').secret); assert.ok(!RUNTIME.find(r => r.name === 'ENTROPY_LISTEN').secret);
});

// ---- the stylesheet: one canonical declaration per concern (M7.14) ----
const css = fs.readFileSync(new URL('../src/style.css', import.meta.url), 'utf8');
const decls = sel => [...css.matchAll(new RegExp('(^|\\n|\\}|\\{)\\s*' + sel.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '\\s*\\{([^}]*)\\}', 'g'))].map(m => m[2]);
test('control heights come from tokens at both breakpoints, never from a raw number', () => {
  for (const t of ['--ctl:', '--ctl-sm:', '--ctl-bar:', '--ctl-dense:']) assert.ok(css.includes(t), t); assert.match(css, /@media \(max-width: 760px\) \{ :root \{ --ctl: var\(--ctl-touch\); --ctl-sm: 40px; --ctl-bar: var\(--ctl-touch\); --ctl-dense: var\(--ctl-touch\); \} \}/);
  for (const sel of ['.btn', '.btn.small', '.picker select', '.topbar .combo-box input', '.c-head .combo-box input', '.c-modelbar .combo-box input', '.cc-nav button']) { const d = decls(sel).join(' '); assert.match(d, /min-height: var\(--ctl/, sel + ': ' + d.slice(0, 80)); assert.doesNotMatch(d, /min-height: \d+px/, sel); }
  assert.doesNotMatch(decls('.seg > button').join(' '), /min-height: \d+px/); assert.equal((css.match(/\.btn \{ min-height: 40px/g) ?? []).length, 0, 'a mobile height override is back');
});
test('.chat has one mobile height and .composer one base and one mobile padding, with usage in normal flow', () => {
  const chat = decls('.chat').filter(d => /height:/.test(d)); assert.equal(chat.length, 2, 'base and mobile only: ' + chat.length); assert.equal(chat.filter(d => /clamp\(220px, 50dvh, 460px\)/.test(d)).length, 1);
  const comp = decls('.composer').filter(d => /padding/.test(d)); assert.equal(comp.length, 2, 'composer padding declarations: ' + comp.length);
  assert.doesNotMatch(css, /--float-clear|\.speed-float/);
  assert.match(decls('.composer-head').join(' '), /display: grid/);
  assert.doesNotMatch(decls('.chat-usage').concat(decls('.cu-head')).join(' '), /position:\s*(absolute|fixed)/);
  assert.equal((css.match(/\.composer \{ padding-top/g) ?? []).length, 0);
});
test('flexible tracks use minmax(0, ...) or a container query, not fixed minimums', () => {
  assert.match(decls('.mem-grid').join(' '), /minmax\(0, 1\.55fr\) minmax\(0, 1fr\)/); assert.match(css, /@container memory \(max-width: \d+px\) \{ \.mem-grid/); assert.doesNotMatch(decls('.c-model').join(' '), /min-width: \d{2,}px/); assert.match(decls('.split').join(' '), /minmax\(min\(190px, 100%\), 1fr\)/);
  assert.match(decls('.rule').join(' '), /grid-template-columns: minmax\(0, 1fr\) minmax\(8em, 12em\) auto/); assert.match(css, /@container \(max-width: 560px\) \{ \.rule \{ grid-template-columns: minmax\(0, 1fr\); \}/);
});
test('the Control Center nav keeps its groups on a narrow screen (no horizontal scroller)', () => {
  const i = css.indexOf('@media (max-width: 900px) {\n  .cc {'); const block = css.slice(i, css.indexOf('\n}\n', i)); assert.doesNotMatch(block, /overflow-x: auto/); assert.doesNotMatch(block, /\.eyebrow \{ display: none/); assert.match(block, /flex-wrap: wrap/);
});
test('the z-index scale is unchanged and no shadow was added', () => {
  assert.match(css, /--z-sticky: 2; --z-side: 10; --z-foot: 20; --z-chrome: 30; --z-drawer: 35; --z-drawer-sheet: 42; --z-scrim: 44; --z-rail: 45;/); assert.match(css, /--z-popover: 60; --z-celebrate: 65; --z-modal-scrim: 70; --z-modal: 71; --z-skip: 100;/);
  const after = css.slice(css.indexOf('/* Companion controls (M7.14)')); assert.doesNotMatch(after, /box-shadow|drop-shadow/);
});

test('prompt and card targets: the payload, the checks, and reading a stored target (older records have a card id only)', () => {
  const p = {...blankSchedule(), project: 'prj-1', target: 'prompt', prompt: '  Say hi  '}; assert.equal(scheduleProblem(p), ''); assert.deepEqual(schedulePayload(p), {project_id: 'prj-1', target: {type: 'prompt', text: 'Say hi'}, kind: {type: 'daily', time: '09:00'}}); assert.match(scheduleProblem({...p, prompt: ' '}), /prompt/); assert.match(scheduleProblem({...p, time: 'x'}), /HH:MM/);
  assert.deepEqual(cardSchedulePayload({type: 'interval', every: 3, unit: 'hours'}), {kind: {type: 'interval', seconds: 10800}}); assert.equal(kindProblem({type: 'daily', time: '25:00'}) !== '', true);
  assert.deepEqual(targetOf({target: {type: 'prompt', text: 'x'}}), {type: 'prompt', text: 'x'}); assert.deepEqual(targetOf({target: {type: 'card', id: 'c'}, card_id: 'c'}), {type: 'card', id: 'c'}); assert.deepEqual(targetOf({card_id: 'c2'}), {type: 'card', id: 'c2'}); assert.equal(targetOf({card_id: ''}), null); assert.equal(targetOf(null), null);
});
test('a run result is only claimed when the controller sent ok; a bare schedule record is not a result', () => {
  assert.deepEqual(runResult({schedule_id: 's', target: 'card:c', ok: false, detail: 'no', at: 't'}), {known: true, ok: false, detail: 'no', target: 'card:c', at: 't'}); assert.equal(runResult({id: 'sch-1', enabled: true}).known, false); assert.equal(runResult(null).known, false); assert.equal(runResult({ok: 'yes'}).known, false);
  assert.deepEqual(runsSummary([{ok: true}, {ok: false}, {ok: true}, {ok: false, detail: 'deferred: busy'}]), {n: 4, ok: 2, failed: 1, waiting: 1}); assert.deepEqual(runsSummary(null), {n: 0, ok: 0, failed: 0, waiting: 0});
});

test('language servers: state from the server row and the override; disabled wins; missing keeps its install hint', async () => {
  const {lspRows, lspCounts} = await import('../src/lib/settings.js');
  const rows = lspRows({servers: [
    {language: 'rust', command: 'rust-analyzer', installed: true, resolved_path: '/usr/bin/rust-analyzer', install_hint: null, prerequisite: 'a Rust toolchain'},
    {language: 'python', command: 'pyright-langserver', installed: false, resolved_path: '', install_hint: 'npm install -g pyright', prerequisite: ''},
    {language: 'go', command: 'gopls', installed: false, resolved_path: '', install_hint: 'go install golang.org/x/tools/gopls@latest', prerequisite: 'the Go toolchain'}],
    overrides: [{language: 'go', command: '/opt/gopls', enabled: false}, {language: 'python', command: null, enabled: true}]});
  assert.deepEqual(rows.map(r => r.state), ['installed', 'missing', 'disabled']); assert.equal(rows[0].path, '/usr/bin/rust-analyzer'); assert.equal(rows[1].hint, 'npm install -g pyright');
  assert.equal(rows[2].override, '/opt/gopls'); assert.equal(rows[1].override, ''); assert.deepEqual(lspCounts(rows), {installed: 1, missing: 1, disabled: 1}); assert.deepEqual(lspRows(null), []);
});
test('language servers: a PUT keeps the other field; an empty command clears with null; commands are one word without shell characters', async () => {
  const {lspPayload, lspCommandProblem} = await import('../src/lib/settings.js');
  const row = {enabled: true, override: '/opt/ra'};
  assert.deepEqual(lspPayload(row, {enabled: false}), {command: '/opt/ra', enabled: false}); assert.deepEqual(lspPayload(row, {command: '  '}), {command: null, enabled: true});
  assert.deepEqual(lspPayload({enabled: false, override: ''}, {command: 'rust-analyzer'}), {command: 'rust-analyzer', enabled: false});
  assert.equal(lspCommandProblem(''), ''); assert.equal(lspCommandProblem('/usr/local/bin/clangd'), ''); assert.match(lspCommandProblem('clangd --background'), /without arguments/); assert.match(lspCommandProblem('a;b'), /shell/);
});

test('password form asks to repeat the password before it reports a mismatch (CC-12)', () => {
  assert.equal(passwordProblem({name: 'a', role: 'admin', password: 'twelve chars', confirm: ''}), 'Repeat the password.');
});

test('authentication: a change without an answer is not a refusal', () => {
  assert.equal(authFailure('The connection to the controller ended without an answer. The controller can still be working on it. Check the current state before you do it again.'), 'unknown');
});
