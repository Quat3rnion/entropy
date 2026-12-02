// M7.37: the chat line model (Compact density) and the stored chat density preference.
import test from 'node:test';
import assert from 'node:assert/strict';
import {CHAT_DENSITIES, chatDensityOf, otherChatDensity, paletteLabel, NICK_TONES, nickTone, nickMarker, hhmm, lineHead, nameHash} from '../src/lib/chatline.js';
import {sanitize, load, save, DEFAULTS} from '../src/lib/prefs.js';
import {BUILTINS, contrast} from '../src/lib/themes.js';

test('chat density values: comfy is the default, anything else falls back to it', () => {
  assert.deepEqual(CHAT_DENSITIES, ['comfy', 'compact']);
  assert.equal(chatDensityOf('compact'), 'compact');
  for (const v of [undefined, null, '', 'comfortable', 'COMPACT', 1, {}]) assert.equal(chatDensityOf(v), 'comfy');
  assert.equal(otherChatDensity('comfy'), 'compact'); assert.equal(otherChatDensity('compact'), 'comfy'); assert.equal(otherChatDensity('x'), 'compact');
  assert.equal(paletteLabel('comfy'), 'Chat density: Compact'); assert.equal(paletteLabel('compact'), 'Chat density: Comfy');
});

test('prefs: chatDensity is stored apart from the board row density and needs no migration', () => {
  assert.equal(DEFAULTS.chatDensity, 'comfy');
  assert.equal(sanitize(null).chatDensity, 'comfy');
  assert.equal(sanitize({density: 'comfortable'}).chatDensity, 'comfy', 'the board density leaked into the chat density');
  const p = sanitize({density: 'comfortable', chatDensity: 'compact'});
  assert.equal(p.chatDensity, 'compact'); assert.equal(p.density, 'comfortable');
  assert.equal(sanitize({chatDensity: 'comfortable'}).chatDensity, 'comfy');
  assert.equal(sanitize({chatDensity: 'compact'}).density, 'compact', 'the board density default changed');
  const mem = new Map(), storage = {getItem: k => mem.get(k) ?? null, setItem: (k, v) => mem.set(k, v)};
  save(storage, {...sanitize(null), chatDensity: 'compact', zen: true});
  const back = load(storage); assert.equal(back.chatDensity, 'compact'); assert.equal(back.zen, true);
});

test('nick tone: roles map to fixed tones; agent names hash to a stable tone', () => {
  assert.equal(nickTone('user'), 'accent'); assert.equal(nickTone('operator'), 'accent');
  assert.equal(nickTone('assistant'), 'info'); assert.equal(nickTone('system'), 'warn'); assert.equal(nickTone('tool'), 'ok'); assert.equal(nickTone('actions'), 'review');
  assert.equal(nickTone('assistant', 'coder'), nickTone('assistant', 'coder'), 'not stable');
  assert.equal(nickTone('assistant', 'Coder'), nickTone('assistant', 'coder'), 'case changes the tone');
  assert.equal(nickTone('assistant', 'user'), 'accent', 'a role name as agent name keeps the role tone');
  const seen = new Set(['reviewer', 'coder', 'planner', 'scout', 'tester', 'docs', 'release', 'qa'].map(n => nickTone('assistant', n)));
  assert.ok(seen.size >= 3, 'agent names do not spread over the tones: ' + [...seen]);
  for (const t of seen) assert.ok(NICK_TONES.includes(t));
  assert.equal(nickTone(''), 'info'); assert.equal(nickTone('mystery-role'), nickTone('x', 'mystery-role'));
  assert.equal(nameHash('abc'), nameHash('abc')); assert.notEqual(nameHash('abc'), nameHash('abd'));
});

test('nick marker: > for the operator, * for the assistant, : for other lines', () => {
  assert.equal(nickMarker('user'), '>'); assert.equal(nickMarker('operator'), '>'); assert.equal(nickMarker('assistant'), '*');
  for (const r of ['system', 'tool', 'actions', 'message', undefined]) assert.equal(nickMarker(r), ':');
});

test('hhmm: local hours and minutes, two digits; empty for a missing or invalid time', () => {
  const d = new Date(2026, 11, 2, 7, 5, 59);
  assert.equal(hhmm(d.toISOString()), '07:05');
  assert.equal(hhmm(new Date(2026, 11, 2, 23, 59).toISOString()), '23:59');
  for (const v of ['', null, undefined, 'not a date']) assert.equal(hhmm(v), '');
});

test('lineHead: nick, tone, marker, a <time> value and a title with the full time and extra text', () => {
  const at = new Date(2026, 11, 2, 9, 30).toISOString();
  const h = lineHead({role: 'assistant', at, extra: 'model Halogen'});
  assert.equal(h.nick, 'assistant'); assert.equal(h.tone, 'info'); assert.equal(h.marker, '*'); assert.equal(h.time, '09:30'); assert.equal(h.datetime, at);
  assert.match(h.title, /^2026-12-0\d \d\d:30:00Z · assistant · model Halogen$/);
  const n = lineHead({role: 'assistant', name: 'a-very-long-agent-name-that-overflows'});
  assert.equal(n.nick, 'a-very-long-agent-name-that-overflows', 'the full name is kept (CSS ellipsises it)'); assert.equal(n.time, ''); assert.equal(n.datetime, ''); assert.equal(n.title, n.nick);
  assert.equal(lineHead({}).nick, 'unknown'); assert.equal(lineHead({role: 'user', at: 'bad'}).time, '');
});

test('nick tones stay readable as text on --bg and --surface in every built-in theme', () => {
  const low = [];
  for (const th of BUILTINS) for (const tone of NICK_TONES) for (const s of ['bg', 'surface']) {
    const r = contrast(th.tokens[tone], th.tokens[s], th.tokens.bg);
    if (r < 4.4) low.push(`${th.id} ${tone}/${s} ${r.toFixed(2)}`);
  }
  assert.deepEqual(low, []);
});
