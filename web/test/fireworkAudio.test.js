import {test} from 'node:test';
import assert from 'node:assert/strict';
import {planShow, createFireworkAudio, soundAllowed, panOf, clampVolume, MAX_VOICES, DEFAULT_VOLUME, DUR} from '../src/lib/fireworkAudio.js';
import {sanitize, DEFAULTS} from '../src/lib/prefs.js';

// ---------- a mocked AudioContext that records the node graph ----------
class Param {
  constructor(v = 0) { this.value = v; this.events = []; }
  setValueAtTime(v, t) { this.events.push(['set', v, t]); return this; }
  linearRampToValueAtTime(v, t) { this.events.push(['lin', v, t]); return this; }
  exponentialRampToValueAtTime(v, t) { this.events.push(['exp', v, t]); return this; }
}
class Node {
  constructor(ctx, type) { this.ctx = ctx; this.type0 = type; this.out = []; this.disconnected = false; ctx.nodes.push(this); }
  connect(n) { this.out.push(n); return n; }
  disconnect() { this.disconnected = true; this.out = []; }
}
class Source extends Node {
  start(t) { this.startAt = t; } stop(t) { this.stopAt = t; }
}
function mockCtor({state = 'running', stuck = false} = {}) {
  const made = [];
  class Ctx {
    constructor() { this.state = state; this.currentTime = 0; this.sampleRate = 8000; this.nodes = []; this.destination = new Node(this, 'destination'); this.resumed = 0; made.push(this); }
    resume() { this.resumed++; if (!stuck) this.state = 'running'; return Promise.resolve(); }
    createGain() { const n = new Node(this, 'gain'); n.gain = new Param(1); return n; }
    createStereoPanner() { const n = new Node(this, 'panner'); n.pan = new Param(0); return n; }
    createDynamicsCompressor() { const n = new Node(this, 'compressor'); for (const k of ['threshold', 'knee', 'ratio', 'attack', 'release']) n[k] = new Param(); return n; }
    createBiquadFilter() { const n = new Node(this, 'filter'); n.frequency = new Param(); n.Q = new Param(); return n; }
    createOscillator() { const n = new Source(this, 'osc'); n.frequency = new Param(); return n; }
    createBufferSource() { return new Source(this, 'buffer'); }
    createBuffer(ch, len) { const d = new Float32Array(len); return {getChannelData: () => d}; }
  }
  return {ctor: () => Ctx, made};
}
const seq = () => { let i = 0; return () => ((i++ * 0.37) % 1); };
const bursts = n => Array.from({length: n}, (_, i) => ({delay: 0.12 + i * Math.min(0.26, 1.5 / n), x: i / Math.max(1, n - 1)}));

// ---------- planShow ----------
test('one burst gives a whistle, a burst and a crackle, timed to the burst', () => {
  const p = planShow([{delay: 0.6, x: 0.5}], {now: 10});
  assert.deepEqual(p.map(e => e.kind), ['whistle', 'burst', 'crackle']);
  const b = p.find(e => e.kind === 'burst'), w = p.find(e => e.kind === 'whistle');
  assert.equal(b.start, 10.6); assert.equal(w.end, b.start, 'the whistle ends at the burst');
  assert.ok(w.start >= 10, 'nothing starts in the past');
});

test('every burst gets a burst sound while the cap allows it', () => {
  for (const n of [1, 3, 5, 8]) assert.equal(planShow(bursts(n)).filter(e => e.kind === 'burst').length, n, `${n} bursts`);
});

test('never more than MAX_VOICES at once; bursts are kept before whistles and crackles', () => {
  const p = planShow(bursts(8), {fire: true});
  for (const e of p) {
    const n = p.filter(o => o.start <= e.start && e.start < o.end).length;
    assert.ok(n <= MAX_VOICES, `${n} voices at ${e.start}`);
  }
  assert.ok(p.length < 1 + 8 * 3, 'some voices are dropped');
  assert.equal(p.filter(e => e.kind === 'siren').length, 1);
  // A dense pile of simultaneous bursts still respects the cap.
  const pile = planShow(Array.from({length: 20}, () => ({delay: 0.5, x: 0.5})));
  assert.equal(pile.filter(e => e.kind === 'burst').length, MAX_VOICES);
  assert.equal(pile.filter(e => e.kind === 'crackle').length, 0, 'no room for crackles while 8 bursts play');
  for (const e of pile) assert.ok(pile.filter(o => o.start <= e.start && e.start < o.end).length <= MAX_VOICES);
});

test('voices still playing count towards the cap', () => {
  const busy = Array.from({length: 7}, () => ({start: 0, end: 5}));
  const p = planShow([{delay: 0.5, x: 0.5}], {busy});
  assert.deepEqual(p.map(e => e.kind), ['whistle', 'burst'], 'the crackle overlaps the burst and would be the ninth voice');
  assert.deepEqual(planShow([{delay: 0.5, x: 0.5}], {busy: [...busy, {start: 0, end: 5}]}), [], 'eight busy voices: nothing more');
});

test('pan follows x: left is negative, right positive, always within -1..1', () => {
  assert.equal(panOf(0), -1); assert.equal(panOf(0.5), 0); assert.equal(panOf(1), 1);
  assert.equal(panOf(3), 1); assert.equal(panOf(-2), -1); assert.equal(panOf('x'), 0);
  const p = planShow([{delay: 0.5, x: 0.18}, {delay: 0.9, x: 0.82}]);
  const bs = p.filter(e => e.kind === 'burst');
  assert.ok(bs[0].pan < -0.6 && bs[1].pan > 0.6);
  assert.ok(p.every(e => e.pan >= -1 && e.pan <= 1));
});

test('Firehouse adds one centred siren chirp at the start; other themes do not', () => {
  const p = planShow(bursts(3), {fire: true, now: 2});
  assert.equal(p[0].kind, 'siren'); assert.equal(p[0].start, 2); assert.equal(p[0].pan, 0); assert.ok(Math.abs(p[0].end - p[0].start - DUR.siren) < 1e-9);
  assert.equal(planShow(bursts(3)).filter(e => e.kind === 'siren').length, 0);
});

test('soundAllowed: only with the setting, celebrate, no reduced motion and a visible tab', () => {
  const on = {sounds: true, celebrate: true, reducedMotion: false, hidden: false};
  assert.equal(soundAllowed(on), true);
  assert.equal(soundAllowed({...on, sounds: false}), false);
  assert.equal(soundAllowed({...on, celebrate: false}), false);
  assert.equal(soundAllowed({...on, reducedMotion: true}), false);
  assert.equal(soundAllowed({...on, hidden: true}), false);
});

// ---------- engine ----------
test('no AudioContext until unlock(); play before that is silent', () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  assert.deepEqual(a.play(bursts(2), {allowed: true}), []);
  assert.equal(m.made.length, 0);
  a.unlock();
  assert.equal(m.made.length, 1);
  a.unlock();
  assert.equal(m.made.length, 1, 'one context per page');
});

test('the master gain defaults to 0.25 and goes through a limiter to the destination; setVolume changes it', () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  a.unlock();
  const ctx = m.made[0], comp = ctx.nodes.find(n => n.type0 === 'compressor');
  assert.equal(a.master.gain.value, DEFAULT_VOLUME);
  assert.ok(a.master.out.includes(comp)); assert.ok(comp.out.includes(ctx.destination));
  assert.ok(comp.ratio.value >= 12 && comp.threshold.value <= 0, 'a hard limiter');
  a.setVolume(0.6); assert.equal(a.master.gain.value, 0.6);
  a.setVolume(4); assert.equal(a.master.gain.value, 1);
  assert.equal(clampVolume('x'), DEFAULT_VOLUME);
});

test('a show schedules one panned voice per planned sound, all through the master gain', () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  a.unlock();
  const plan = a.play([{delay: 0.5, x: 0.1}, {delay: 0.9, x: 0.9}], {allowed: true});
  const ctx = m.made[0], pans = ctx.nodes.filter(n => n.type0 === 'panner');
  assert.equal(plan.filter(e => e.kind === 'burst').length, 2);
  assert.equal(pans.length, plan.length, 'one panner per voice');
  assert.ok(pans.every(p => p.out.includes(a.master)));
  assert.ok(pans.some(p => p.pan.value < -0.7) && pans.some(p => p.pan.value > 0.7));
  const sources = ctx.nodes.filter(n => n.type0 === 'osc' || n.type0 === 'buffer');
  assert.ok(sources.length > 0 && sources.every(s => typeof s.startAt === 'number' && s.stopAt > s.startAt));
  assert.equal(a.voiceCount, plan.length);
});

test('the Firehouse chirp is a two-tone oscillator', () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  a.unlock();
  a.play([{delay: 0.5, x: 0.5}], {allowed: true, fire: true});
  const tri = m.made[0].nodes.find(n => n.type0 === 'osc' && n.type === 'triangle');
  assert.ok(tri, 'a siren oscillator');
  assert.equal(new Set(tri.frequency.events.map(e => e[1])).size, 2, 'two tones');
});

test('silent when not allowed (setting off, reduced motion, hidden) and while the context is suspended', async () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  a.unlock();
  assert.deepEqual(a.play(bursts(3), {allowed: false}), []);
  assert.equal(m.made[0].nodes.filter(n => n.type0 === 'panner').length, 0);
  const s = mockCtor({state: 'suspended', stuck: true}), b = createFireworkAudio({ctor: s.ctor, random: seq()});
  assert.equal(b.unlock(), true);
  assert.deepEqual(b.play(bursts(3), {allowed: true}), [], 'suspended: silent, no error');
  assert.equal(s.made[0].resumed, 1, 'unlock tried to resume');
  const none = createFireworkAudio({ctor: () => null});
  assert.equal(none.unlock(), false); assert.deepEqual(none.play(bursts(1), {allowed: true}), []);
});

test('nodes are disconnected when a voice ends and on stopAll', () => {
  const m = mockCtor(), a = createFireworkAudio({ctor: m.ctor, random: seq()});
  a.unlock();
  a.play([{delay: 0.5, x: 0.5}], {allowed: true});
  const ctx = m.made[0], voiceNodes = () => ctx.nodes.filter(n => !['compressor', 'destination'].includes(n.type0) && n !== a.master);
  const last = ctx.nodes.filter(n => n.onended);
  assert.ok(last.length > 0);
  last[0].onended();
  assert.ok(a.voiceCount < 3);
  a.stopAll();
  assert.equal(a.voiceCount, 0);
  assert.ok(voiceNodes().every(n => n.disconnected), 'every voice node is disconnected');
  assert.equal(a.master.disconnected, false, 'the master chain stays for the next show');
  // A later show prunes voices that have ended on the context clock.
  a.play([{delay: 0.1, x: 0.5}], {allowed: true});
  ctx.currentTime = 100;
  a.play([], {allowed: true});
  assert.equal(a.voiceCount, 0);
});

test('prefs: sounds off by default, volume 0.25, both kept and sanitised', () => {
  assert.equal(DEFAULTS.fireworkSounds, false); assert.equal(DEFAULTS.fireworkVolume, 0.25);
  assert.equal(sanitize({}).fireworkSounds, false);
  assert.equal(sanitize({fireworkSounds: true, fireworkVolume: 0.6}).fireworkVolume, 0.6);
  assert.equal(sanitize({fireworkSounds: true}).fireworkSounds, true);
  assert.equal(sanitize({fireworkVolume: 7}).fireworkVolume, 1);
  assert.equal(sanitize({fireworkVolume: 'loud'}).fireworkVolume, 0.25);
});
