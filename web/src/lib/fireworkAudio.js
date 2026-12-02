// M7.39: firework sounds, synthesised with the Web Audio API (no audio files). Off by default. The AudioContext is made or resumed only
// from a user gesture after the operator turns the setting on; a context that is still suspended plays nothing and reports no error.
// planShow() is pure (times in seconds on the context clock) so the schedule, the voice cap and the panning are unit-tested.

export const MAX_VOICES = 8;
export const DEFAULT_VOLUME = 0.25;
/** Voice lengths in seconds. The whistle ends at its burst; the crackle starts a little after it. */
export const DUR = {siren: 0.7, whistle: 0.45, burst: 0.9, crackle: 1.1};
export const CRACKLE_DELAY = 0.12;
const MIN_WHISTLE = 0.08;
const PRIO = {siren: 0, burst: 1, whistle: 2, crackle: 3};
const SIREN_HZ = [960, 770];

export const clampVolume = v => { const n = Number(v); return Number.isFinite(n) ? Math.min(1, Math.max(0, n)) : DEFAULT_VOLUME; };
/** Horizontal position as a fraction of the page width (0 left, 1 right) to a stereo pan in -1..1. */
export const panOf = x => { const n = Number(x); return Number.isFinite(n) ? Math.min(1, Math.max(-1, n * 2 - 1)) : 0; };

/** Sounds play only with the fireworks canvas: the setting on, celebrate on, no reduced motion, a visible tab. */
export function soundAllowed({sounds, celebrate, reducedMotion, hidden}) {
  return sounds === true && celebrate === true && !reducedMotion && !hidden;
}

// The largest number of intervals in `taken` that overlap at one instant inside [start, end).
function peak(taken, {start, end}) {
  const points = [start, ...taken.map(v => v.start).filter(s => s > start && s < end)];
  let max = 0;
  for (const p of points) { let n = 0; for (const v of taken) if (v.start <= p && p < v.end) n++; if (n > max) max = n; }
  return max;
}

/**
 * The sounds of one show. bursts: [{delay (s from now), x (0..1)}]. busy: [{start, end}] voices still playing from an earlier show.
 * Each burst gives a burst sound, a launch whistle before it (when there is time) and a crackle tail. A Firehouse show starts with a siren
 * chirp. At most maxVoices play at once: bursts are kept first, then whistles, then crackles. Returns the kept voices by start time.
 */
export function planShow(bursts, {fire = false, now = 0, busy = [], maxVoices = MAX_VOICES} = {}) {
  const cand = [];
  if (fire) cand.push({kind: 'siren', start: now, end: now + DUR.siren, pan: 0});
  for (const b of Array.isArray(bursts) ? bursts : []) {
    const t = now + Math.max(0, Number(b?.delay) || 0), pan = panOf(b?.x);
    cand.push({kind: 'burst', start: t, end: t + DUR.burst, pan});
    const ws = Math.max(now, t - DUR.whistle);
    if (t - ws >= MIN_WHISTLE) cand.push({kind: 'whistle', start: ws, end: t, pan});
    cand.push({kind: 'crackle', start: t + CRACKLE_DELAY, end: t + CRACKLE_DELAY + DUR.crackle, pan});
  }
  const taken = busy.map(v => ({start: v.start, end: v.end}));
  const out = [];
  for (const c of cand.slice().sort((a, b) => PRIO[a.kind] - PRIO[b.kind] || a.start - b.start)) {
    if (peak(taken, c) < maxVoices) { taken.push(c); out.push(c); }
  }
  return out.sort((a, b) => a.start - b.start || PRIO[a.kind] - PRIO[b.kind]);
}

const defaultCtor = () => globalThis.AudioContext ?? globalThis.webkitAudioContext ?? null;

/**
 * The sound engine. One per page. unlock() is for gesture handlers only. play() schedules a show and returns the voices it scheduled
 * ([] when it stays silent). Nodes of a voice are disconnected when the voice ends; stopAll() ends every voice at once.
 */
export function createFireworkAudio({ctor = defaultCtor, random = Math.random} = {}) {
  let ctx = null, master = null, limiter = null, noise = null, volume = DEFAULT_VOLUME;
  const voices = new Set();

  function unlock() {
    try {
      if (!ctx) {
        const C = ctor();
        if (!C) return false;
        ctx = new C();
        limiter = ctx.createDynamicsCompressor();
        // A hard limiter: a low threshold, a high ratio and a fast attack, so several bursts together never clip.
        limiter.threshold.value = -10; limiter.knee.value = 0; limiter.ratio.value = 20; limiter.attack.value = 0.002; limiter.release.value = 0.12;
        master = ctx.createGain();
        master.gain.value = volume;
        master.connect(limiter); limiter.connect(ctx.destination);
      }
      if (ctx.state === 'suspended') Promise.resolve(ctx.resume?.()).catch(() => {});
      return true;
    } catch { return false; }
  }

  function setVolume(v) {
    volume = clampVolume(v);
    if (master) master.gain.value = volume;
  }

  function end(v) {
    if (!voices.delete(v)) return;
    for (const s of v.sources) { try { s.onended = null; s.stop(); } catch { /* already stopped */ } }
    for (const n of v.nodes) { try { n.disconnect(); } catch { /* already disconnected */ } }
  }
  function stopAll() { for (const v of [...voices]) end(v); }
  function prune() { const t = ctx.currentTime; for (const v of [...voices]) if (v.end <= t) end(v); }

  function noiseBuffer() {
    if (noise) return noise;
    const len = Math.floor(ctx.sampleRate * 2);
    noise = ctx.createBuffer(1, len, ctx.sampleRate);
    const d = noise.getChannelData(0);
    for (let i = 0; i < d.length; i++) d[i] = random() * 2 - 1;
    return noise;
  }

  // ---------- voices ----------
  function voice(e) {
    const v = {kind: e.kind, start: e.start, end: e.end, nodes: [], sources: []};
    const node = n => { v.nodes.push(n); return n; };
    const src = s => { v.nodes.push(s); v.sources.push(s); return s; };
    const out = node(ctx.createStereoPanner ? ctx.createStereoPanner() : ctx.createGain());
    if (out.pan) out.pan.value = e.pan;
    out.connect(master);
    const env = (g, t, peakAt, level, stopAt) => {
      g.gain.setValueAtTime(0.0001, t);
      g.gain.linearRampToValueAtTime(level, peakAt);
      g.gain.exponentialRampToValueAtTime(0.0001, stopAt);
    };
    const noiseSrc = () => { const s = src(ctx.createBufferSource()); s.buffer = noiseBuffer(); s.loop = true; return s; };
    const {start: t, end: te} = e;
    if (e.kind === 'whistle') {
      // A rising sine sweep with a little band-passed hiss.
      const o = src(ctx.createOscillator()), g = node(ctx.createGain());
      o.type = 'sine'; o.frequency.setValueAtTime(600, t); o.frequency.exponentialRampToValueAtTime(2200, te);
      env(g, t, t + (te - t) * 0.6, 0.22, te);
      o.connect(g); g.connect(out);
      const n = noiseSrc(), f = node(ctx.createBiquadFilter()), gn = node(ctx.createGain());
      f.type = 'bandpass'; f.Q.value = 4; f.frequency.setValueAtTime(1500, t); f.frequency.exponentialRampToValueAtTime(5000, te);
      env(gn, t, te - 0.02, 0.12, te);
      n.connect(f); f.connect(gn); gn.connect(out);
    } else if (e.kind === 'burst') {
      // A filtered noise crack with a short decay, and a low falling thump.
      const n = noiseSrc(), f = node(ctx.createBiquadFilter()), g = node(ctx.createGain());
      f.type = 'lowpass'; f.Q.value = 0.7; f.frequency.setValueAtTime(4000, t); f.frequency.exponentialRampToValueAtTime(500, t + 0.5);
      env(g, t, t + 0.004, 0.9, t + 0.6);
      n.connect(f); f.connect(g); g.connect(out);
      const o = src(ctx.createOscillator()), go = node(ctx.createGain());
      o.type = 'sine'; o.frequency.setValueAtTime(120, t); o.frequency.exponentialRampToValueAtTime(42, t + 0.4);
      env(go, t, t + 0.01, 0.8, te);
      o.connect(go); go.connect(out);
    } else if (e.kind === 'crackle') {
      // Sparse granular pops: one high-passed noise source gated by short gain spikes that thin out towards the end.
      const n = noiseSrc(), f = node(ctx.createBiquadFilter()), g = node(ctx.createGain());
      f.type = 'highpass'; f.frequency.value = 2500;
      g.gain.setValueAtTime(0, t);
      const pops = [];
      for (let i = 0; i < 14; i++) pops.push(t + Math.pow(random(), 1.6) * (te - t - 0.03));
      pops.sort((a, b) => a - b);
      let last = t;
      for (const p of pops) {
        if (p < last + 0.02) continue;
        g.gain.setValueAtTime(0, p); g.gain.linearRampToValueAtTime(0.35 + random() * 0.3, p + 0.002); g.gain.linearRampToValueAtTime(0, p + 0.016);
        last = p + 0.016;
      }
      n.connect(f); f.connect(g); g.connect(out);
    } else if (e.kind === 'siren') {
      // A short two-tone chirp (Firehouse themes only).
      const o = src(ctx.createOscillator()), f = node(ctx.createBiquadFilter()), g = node(ctx.createGain());
      o.type = 'triangle'; f.type = 'lowpass'; f.frequency.value = 2400;
      const step = (te - t) / 4;
      for (let i = 0; i < 4; i++) o.frequency.setValueAtTime(SIREN_HZ[i % 2], t + i * step);
      env(g, t, t + 0.03, 0.18, te);
      o.connect(f); f.connect(g); g.connect(out);
    }
    for (const s of v.sources) s.start(t);
    for (const s of v.sources) s.stop(te + 0.02);
    // The last source to end removes the voice and disconnects its nodes.
    v.sources[v.sources.length - 1].onended = () => end(v);
    voices.add(v);
    return v;
  }

  /** bursts: [{delay (s from now), x (0..1)}]. Silent (returns []) unless allowed and the context is running. */
  function play(bursts, {fire = false, allowed = false} = {}) {
    if (!allowed || !ctx || ctx.state !== 'running') return [];
    try {
      prune();
      const plan = planShow(bursts, {fire, now: ctx.currentTime + 0.01, busy: [...voices]});
      for (const e of plan) voice(e);
      return plan;
    } catch { return []; }
  }

  return {
    unlock, play, setVolume, stopAll,
    get context() { return ctx; },
    get master() { return master; },
    get voiceCount() { return voices.size; }
  };
}

let shared = null;
/** The page's one engine, made on first use (making it does not make an AudioContext). */
export const fireworkAudio = () => (shared ??= createFireworkAudio());
