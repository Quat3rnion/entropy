<script>
  // M7.38: a short fireworks show and a toast when this browser sees cards move to done (lib/celebrate.js decides which). The canvas sits
  // above the page with pointer-events none, exists only during a show, and never runs in a hidden tab or under reduced motion.
  import {untrack, tick} from 'svelte';
  import {ui, activeTheme, selectCard} from '../lib/store.svelte.js';
  import {burstsFor, toastText, toastLinks, celebrationMode} from '../lib/celebrate.js';
  import {soundAllowed, fireworkAudio} from '../lib/fireworkAudio.js';

  const SHOW_MS = 2600, MAX_PARTICLES = 300, PER_BURST = 64, GRAVITY = 260, DRAG = 0.985, TOAST_MS = 8000;
  let canvas = $state(), running = $state(false), bursts = $state(0);
  let toast = $state(null), toastHold = false, toastTimer;

  $effect(() => {
    const c = ui.celebration;
    if (!c || c.project !== ui.project) {
      toast = null; toastHold = false; clearTimeout(toastTimer);
      return;
    }
    untrack(() => celebrate(c));
  });

  function celebrate(c) {
    const mode = celebrationMode({enabled: ui.celebrate, reducedMotion: matchMedia('(prefers-reduced-motion: reduce)').matches, hidden: document.hidden});
    if (mode === 'none') return;
    showToast(c);
    if (mode === 'full') start(burstsFor(c.cards.length));
  }

  // M7.39: sounds. The volume follows the setting; turning sounds or celebrate off ends any voice that is still playing.
  const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches;
  const soundsOn = () => soundAllowed({sounds: ui.fireworkSounds, celebrate: ui.celebrate, reducedMotion: reduced(), hidden: document.hidden});
  $effect(() => { fireworkAudio().setVolume(ui.fireworkVolume); });
  $effect(() => { if (!ui.fireworkSounds || !ui.celebrate) untrack(() => fireworkAudio().stopAll()); });
  // Browsers allow audio only after a gesture: make or resume the context on the first pointer or key press once sounds are on.
  function gesture() { if (soundsOn()) fireworkAudio().unlock(); }

  // ---------- toast ----------
  function showToast(c) {
    const {links, more} = toastLinks(c.cards);
    toast = {seq: c.seq, project: c.project, text: toastText(c.cards), links, more, single: c.cards.length === 1};
    armToast();
  }
  function armToast() { clearTimeout(toastTimer); if (!toastHold) toastTimer = setTimeout(() => { toast = null; }, TOAST_MS); }
  function holdToast(on) { toastHold = on; if (on) clearTimeout(toastTimer); else armToast(); }
  function openCard(e, id) {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    if (toast?.project !== ui.project) return;
    ui.view = 'board';
    if (ui.view !== 'board' || selectCard(id, 'overview') === false) return;
    ui.rail = false;
    toast = null; toastHold = false; clearTimeout(toastTimer);
  }
  const cardHref = (project, id) => `?${new URLSearchParams({project, view: 'board', card: id, tab: 'overview'})}`;

  // ---------- show ----------
  let raf = 0, parts = [], queue = [], t0 = 0, last = 0, ctx = null, dpr = 1, palette = [], fire = false, siren = [];
  const css = (cs, name, d) => cs.getPropertyValue(name).trim() || d;

  async function start(n) {
    if (n <= 0) return;
    const cs = getComputedStyle(document.documentElement);
    palette = [1, 2, 3, 4, 5, 6].map(i => css(cs, `--chart-${i}`, css(cs, '--accent', 'currentColor')));
    fire = activeTheme().id.startsWith('firehouse');
    siren = [css(cs, '--info', palette[1]), css(cs, '--accent', palette[0])];
    const now = performance.now();
    // Several cards done at once give one show: an extra card adds bursts to the running one instead of starting another.
    const begin = running ? now - t0 : 0;
    const added = [];
    for (let i = 0; i < n; i++) added.push({at: begin + 120 + i * Math.min(260, 1500 / n), helmet: fire && i === 1, x: 0.18 + Math.random() * 0.64});
    queue.push(...added);
    queue.sort((a, b) => a.at - b.at);
    // Each sound is timed to its burst and panned by its x; the siren chirp only opens a new show.
    fireworkAudio().play(added.map(b => ({delay: (b.at - begin) / 1000, x: b.x})), {fire: fire && !running, allowed: soundsOn()});
    bursts += n;
    if (running) return;
    running = true; t0 = now; last = now; parts = [];
    await tick(); // let Svelte mount the canvas
    if (!canvas) { stop(); return; }
    resize();
    raf = requestAnimationFrame(frame);
  }

  function resize() {
    if (!canvas) return;
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    canvas.width = Math.round(innerWidth * dpr); canvas.height = Math.round(innerHeight * dpr);
    ctx = canvas.getContext('2d');
  }

  function stop() {
    cancelAnimationFrame(raf); raf = 0; parts = []; queue = []; ctx = null; running = false; bursts = 0;
  }

  // The fireman's helmet as a burst outline: dome, comb and brim, as unit vectors scaled by the burst speed.
  function helmetPoints() {
    const pts = [];
    for (let i = 0; i <= 18; i++) { const a = Math.PI + (i / 18) * Math.PI; pts.push([Math.cos(a) * 0.8, Math.sin(a) * 0.75]); }
    for (let i = 0; i <= 14; i++) { const x = -1.15 + (i / 14) * 2.3; pts.push([x, 0.08 + 0.12 * Math.abs(x)]); }
    for (let i = 1; i <= 5; i++) pts.push([0, -0.75 - i * 0.04]);
    for (const [x, y] of [[-0.14, -0.45], [0.14, -0.45], [0, -0.3], [-0.12, -0.18], [0.12, -0.18]]) pts.push([x, y]);
    return pts;
  }

  function burst(b) {
    const w = innerWidth, h = innerHeight, room = MAX_PARTICLES - parts.length;
    if (room <= 0) return;
    const x = w * (b.x ?? 0.18 + Math.random() * 0.64), y = h * (0.16 + Math.random() * 0.3), speed = Math.min(w, h) * (0.32 + Math.random() * 0.12);
    if (b.helmet) {
      const pts = helmetPoints().slice(0, room);
      for (const [ux, uy] of pts) parts.push({x, y, vx: ux * speed * 0.9, vy: uy * speed * 0.9, life: 0, max: 1.5, c: palette[0], r: 2});
      return;
    }
    const count = Math.min(room, PER_BURST), c1 = palette[Math.floor(Math.random() * palette.length)], c2 = palette[Math.floor(Math.random() * palette.length)];
    for (let i = 0; i < count; i++) {
      const a = (i / count) * Math.PI * 2 + Math.random() * 0.2, s = speed * (0.55 + Math.random() * 0.45);
      parts.push({x, y, vx: Math.cos(a) * s, vy: Math.sin(a) * s, life: 0, max: 0.9 + Math.random() * 0.6, c: i % 3 ? c1 : c2, r: 1.6 + Math.random() * 0.8});
    }
  }

  function frame(now) {
    if (!running || !ctx) return;
    if (document.hidden) { stop(); return; }
    // The first RAF timestamp can precede the performance.now() that started the show.
    now = Math.max(last, now);
    const dt = Math.min(0.05, (now - last) / 1000), el = now - t0; last = now;
    while (queue.length && queue[0].at <= el) burst(queue.shift());
    // Soft trails: fade what is there towards transparent instead of clearing it.
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.globalCompositeOperation = 'destination-out';
    ctx.fillStyle = 'rgba(0, 0, 0, 0.22)';
    ctx.fillRect(0, 0, innerWidth, innerHeight);
    ctx.globalCompositeOperation = 'source-over';
    if (fire && el < 900) {
      // Siren: a faint blue and red wash at the top edge, two slow alternations (well below three flashes a second).
      const g = ctx.createLinearGradient(0, 0, 0, innerHeight * 0.35);
      g.addColorStop(0, siren[Math.floor(el / 450) % 2]); g.addColorStop(1, 'transparent');
      ctx.globalAlpha = 0.16 * (1 - el / 900);
      ctx.fillStyle = g; ctx.fillRect(0, 0, innerWidth, innerHeight * 0.35);
    }
    const next = [];
    for (const p of parts) {
      p.life += dt;
      if (p.life >= p.max) continue;
      p.vx *= DRAG; p.vy = p.vy * DRAG + GRAVITY * dt;
      p.x += p.vx * dt; p.y += p.vy * dt;
      ctx.globalAlpha = Math.max(0, 1 - p.life / p.max);
      ctx.fillStyle = p.c;
      ctx.beginPath(); ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2); ctx.fill();
      next.push(p);
    }
    ctx.globalAlpha = 1;
    parts = next;
    if (el >= SHOW_MS && !queue.length && !parts.length) { stop(); return; }
    if (el >= SHOW_MS + 1500) { stop(); return; } // hard stop
    raf = requestAnimationFrame(frame);
  }

  function visibility() { if (document.hidden) { fireworkAudio().stopAll(); if (running) stop(); } }
  $effect(() => () => { stop(); clearTimeout(toastTimer); });
</script>

<svelte:window onresize={() => running && resize()} onpointerdowncapture={gesture} onkeydowncapture={gesture} />
<svelte:document onvisibilitychange={visibility} />

{#if running}<canvas class="fireworks" bind:this={canvas} aria-hidden="true" data-fireworks data-bursts={bursts}></canvas>{/if}

<div class="cele-live" role="status" aria-live="polite" data-celebrate-live>
  {#if toast}
    {#key toast.seq}
      <div class="note ok cele-toast" data-celebrate-toast onfocusin={() => holdToast(true)} onfocusout={() => holdToast(false)} onmouseenter={() => holdToast(true)} onmouseleave={() => holdToast(false)} role="group" aria-label="Completed cards">
        {#if toast.single}
          <p><b>Card done:</b> <a class="cele-link" href={cardHref(toast.project, toast.links[0].id)} onclick={e => openCard(e, toast.links[0].id)}>{toast.links[0].title}</a></p>
        {:else}
          <p><b>{toast.text}</b></p>
          <ul class="plain cele-list">
            {#each toast.links as l (l.id)}<li><a class="cele-link" href={cardHref(toast.project, l.id)} onclick={e => openCard(e, l.id)}>{l.title}</a></li>{/each}
            {#if toast.more}<li class="muted">and {toast.more} more</li>{/if}
          </ul>
        {/if}
        <button class="btn ghost small" onclick={() => { toast = null; toastHold = false; clearTimeout(toastTimer); }}>Dismiss</button>
      </div>
    {/key}
  {/if}
</div>

<style>
  .fireworks { position: fixed; inset: 0; width: 100vw; height: 100dvh; z-index: var(--z-celebrate); pointer-events: none; }
  .cele-live { position: fixed; z-index: var(--z-celebrate); top: calc(var(--chrome-h) + var(--s-2)); right: var(--s-4); max-width: min(440px, calc(100vw - 2 * var(--s-4))); max-height: 24dvh; overflow: auto; pointer-events: none; }
  @media (max-width: 760px) { .cele-live { left: var(--s-3); right: var(--s-3); max-width: none; } }
  .cele-toast { pointer-events: auto; display: grid; grid-template-columns: minmax(0, 1fr) auto; align-items: start; gap: var(--s-1) var(--s-2); border-left: 3px solid var(--ok); }
  .cele-toast p { margin: 0; overflow-wrap: anywhere; }
  .cele-list { grid-column: 1; margin: 0; display: grid; gap: 2px; font-size: var(--fs-sm); }
  .cele-toast > button { grid-column: 2; grid-row: 1; }
  .cele-link { color: var(--text); overflow-wrap: anywhere; text-decoration: underline; text-underline-offset: 2px; }
  .cele-link:hover { text-decoration-thickness: 2px; }
</style>
