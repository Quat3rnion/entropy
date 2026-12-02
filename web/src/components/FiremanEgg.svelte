<script>
  // Hidden fun. Opens only on the Konami code or 7 quick clicks on the header logo; closes on Escape, any click, or after 8 s.
  import {tick} from 'svelte';
  import {konami, clickCounter} from '../lib/egg.js';
  import {activeTheme} from '../lib/store.svelte.js';
  // M7.35: with a Firehouse theme the spray and the stage take the theme's own accents (red, siren blue, hose yellow, reflective tape).
  const fire = $derived(activeTheme().id.startsWith('firehouse'));
  const FIRE = ['var(--info)', 'var(--accent)', 'var(--chart-6)', 'var(--warn)', 'var(--info)', 'var(--review)'];

  const keys = konami(), clicks = clickCounter();
  let open = $state(false), returnTo = null, closeBtn = $state();

  async function show() {
    if (open) return;
    returnTo = document.activeElement;
    open = true;
    await tick();
    closeBtn?.focus();
  }
  function hide() {
    if (!open) return;
    open = false;
    const el = returnTo; returnTo = null;
    if (el && typeof el.focus === 'function' && el.isConnected) el.focus();
  }
  function keydown(e) {
    if (open) { if (e.key === 'Escape') { e.preventDefault(); hide(); } else if (e.key === 'Tab') e.preventDefault(); return; }
    if (keys.key(e, performance.now())) show();
  }
  function click(e) {
    if (open) return;
    if (e.target?.closest?.('.topbar .brand') && clicks.click(performance.now())) show();
  }
  $effect(() => { if (!open) return; const t = setTimeout(hide, 8000); return () => clearTimeout(t); });

  // Fixed spray pattern: water drops and confetti fanning up and left from the nozzle.
  const colours = ['#7fd3ff', '#ff5fa2', '#b5f5ff', '#ffd23f', '#7fd3ff', '#5ff2a6'];
  const drops = Array.from({length: 18}, (_, i) => {
    const a = (200 + (i * 37) % 60) * Math.PI / 180, r = 60 + (i * 23) % 50;
    return {dx: Math.round(Math.cos(a) * r), dy: Math.round(Math.sin(a) * r), d: (i * 0.067).toFixed(2), c: colours[i % colours.length], r: 2.4 + (i % 3)};
  });
</script>

<svelte:window onkeydown={keydown} onclick={click} />

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div class="egg" role="dialog" aria-modal="true" aria-label="Easter egg: dancing fireman" tabindex="-1" data-egg onclick={hide}>
    <div class="egg-panel">
      <div class="stage" aria-hidden="true" data-firehouse={fire || undefined}>
        <div class="beams"></div>
        <svg viewBox="-40 0 320 300" width="320" height="300" focusable="false">
          <defs>
            <radialGradient id="egg-glow"><stop offset="0" stop-color="#ff7a3d" stop-opacity=".55"/><stop offset="1" stop-color="#ff7a3d" stop-opacity="0"/></radialGradient>
          </defs>
          <ellipse cx="120" cy="170" rx="120" ry="130" fill="url(#egg-glow)" class="glow"/>
          <ellipse cx="120" cy="288" rx="46" ry="6" fill="#000" opacity=".35"/>
          <g class="legs">
            <rect x="96" y="188" width="23" height="76" rx="6" fill="#d9a73a"/>
            <rect x="121" y="188" width="23" height="76" rx="6" fill="#d9a73a"/>
            <rect x="96" y="238" width="23" height="6" fill="#e9f2f5"/><rect x="121" y="238" width="23" height="6" fill="#e9f2f5"/>
            <path d="M90 262h31v20a4 4 0 0 1-4 4H90a6 6 0 0 1-6-6v-8a10 10 0 0 1 6-10z" fill="#1d1d24"/>
            <path d="M119 262h31a10 10 0 0 1 6 10v8a6 6 0 0 1-6 6h-27a4 4 0 0 1-4-4z" fill="#1d1d24"/>
          </g>
          <g class="upper">
            <!-- hose: from the belt, round the back, to the left hand -->
            <path d="M104 188 C 70 206, 40 190, 58 160" fill="none" stroke="#c8b27a" stroke-width="9" stroke-linecap="round"/>
            <path d="M84 120 Q120 104 156 120 L148 160 L92 160 Z" fill="#e0a77a"/>
            <path d="M97 118 Q120 136 143 118 L147 188 L93 188 Z" fill="#f6f6f8"/>
            <path d="M104 118 L106 188 M136 118 L134 188" stroke="#d62828" stroke-width="6"/>
            <circle cx="106" cy="168" r="2.5" fill="#ffd23f"/><circle cx="134" cy="168" r="2.5" fill="#ffd23f"/>
            <rect x="92" y="182" width="56" height="9" rx="2" fill="#3a2a1a"/><rect x="114" y="182" width="12" height="9" rx="1" fill="#ffd23f"/>
            <!-- left arm holds the nozzle -->
            <path d="M90 126 L72 150 L60 156" fill="none" stroke="#e0a77a" stroke-width="13" stroke-linecap="round" stroke-linejoin="round"/>
            <path d="M60 158 L40 146" stroke="#8a8f99" stroke-width="8" stroke-linecap="round"/>
            <g class="spray">
              {#each drops as p, i (i)}<circle cx="38" cy="144" r={p.r} fill={p.c} style="{fire ? `fill:${FIRE[i % FIRE.length]}; ` : ''}--dx:{p.dx}px; --dy:{p.dy}px; animation-delay:{p.d}s"/>{/each}
              <path class="spark" d="M-6 104l3 7 7 3-7 3-3 7-3-7-7-3 7-3z" fill="#fff6c2"/>
              <path class="spark s2" d="M8 78l2 5 5 2-5 2-2 5-2-5-5-2 5-2z" fill="#b5f5ff"/>
            </g>
            <!-- right arm: the flex -->
            <g class="flex">
              <path d="M150 126 L178 124 L184 96" fill="none" stroke="#e0a77a" stroke-width="13" stroke-linecap="round" stroke-linejoin="round"/>
              <circle class="bicep" cx="166" cy="118" r="9" fill="#e7b088"/>
              <circle cx="184" cy="92" r="8" fill="#e0a77a"/>
            </g>
            <rect x="113" y="96" width="14" height="18" fill="#d3976a"/>
            <g class="head">
              <circle cx="97" cy="82" r="4.5" fill="#d3976a"/><circle cx="143" cy="82" r="4.5" fill="#d3976a"/>
              <circle cx="120" cy="80" r="22" fill="#e0a77a"/>
              <g class="brows"><path d="M107 70 q5 -3 10 0" stroke="#4a2d1c" stroke-width="2.6" fill="none" stroke-linecap="round"/><path d="M123 69 q5 -4 10 -1" stroke="#4a2d1c" stroke-width="2.6" fill="none" stroke-linecap="round"/></g>
              <ellipse cx="112" cy="78" rx="2.6" ry="3.2" fill="#1d1d24"/>
              <ellipse class="wink" cx="128" cy="78" rx="2.6" ry="3.2" fill="#1d1d24"/>
              <path d="M110 90 q4 -4 10 -1 q6 -3 10 1 q-5 3 -10 1 q-5 2 -10 -1z" fill="#6b3f22"/>
              <path d="M111 94 Q120 102 129 94" stroke="#7a2a2a" stroke-width="2.4" fill="none" stroke-linecap="round"/>
              <circle cx="106" cy="88" r="3" fill="#ff8a8a" opacity=".45"/><circle cx="134" cy="88" r="3" fill="#ff8a8a" opacity=".45"/>
              <path d="M95 70 Q96 44 120 42 Q144 44 145 70 Z" fill="#d62828"/>
              <path d="M120 44 L120 70" stroke="#a81e1e" stroke-width="3"/>
              <ellipse cx="120" cy="70" rx="35" ry="6" fill="#b51f1f"/>
              <path d="M113 50h14v8l-7 6-7-6z" fill="#ffd23f"/>
            </g>
          </g>
        </svg>
      </div>
      <p class="egg-cap">Did someone call 911? <span aria-hidden="true">🔥</span></p>
      <p class="egg-sub">Hot, but under control. Click anywhere or press Escape to close.</p>
      <button class="btn small" bind:this={closeBtn} onclick={hide}>Close</button>
    </div>
  </div>
{/if}

<style>
  .egg { position: fixed; inset: 0; z-index: var(--z-modal); display: grid; place-items: center; padding: var(--s-3); background: rgba(8, 5, 14, 0.72); outline: none; }
  .egg-panel { width: min(420px, 100%); display: grid; justify-items: center; gap: var(--s-2); padding: var(--s-4); background: var(--surface); border: 1px solid var(--line-strong); border-radius: var(--r-card); text-align: center; }
  .stage { position: relative; width: 100%; aspect-ratio: 320 / 300; max-height: 52vh; overflow: hidden; border-radius: var(--r-tile); background: radial-gradient(circle at 50% 35%, #3a1450 0%, #170a26 70%); }
  .stage[data-firehouse] { background: radial-gradient(circle at 50% 35%, color-mix(in srgb, var(--accent) 40%, var(--bg)) 0%, var(--bg) 72%); }
  .stage[data-firehouse] .beams { background: repeating-conic-gradient(from 0deg, color-mix(in srgb, var(--accent) 24%, transparent) 0 10deg, transparent 10deg 30deg, color-mix(in srgb, var(--info) 22%, transparent) 30deg 40deg, transparent 40deg 60deg, color-mix(in srgb, var(--warn) 20%, transparent) 60deg 70deg, transparent 70deg 90deg); }
  .stage svg { position: relative; width: 100%; height: 100%; display: block; }
  .beams { position: absolute; inset: -50%; background: repeating-conic-gradient(from 0deg, rgba(255, 95, 162, 0.22) 0 10deg, transparent 10deg 30deg, rgba(127, 211, 255, 0.2) 30deg 40deg, transparent 40deg 60deg, rgba(255, 210, 63, 0.18) 60deg 70deg, transparent 70deg 90deg); animation: egg-spin 9s linear infinite; }
  .egg-cap { margin: 0; font-size: var(--fs-lg); font-weight: 600; color: var(--text); }
  .egg-sub { margin: 0; font-size: var(--fs-xs); color: var(--text-2); }

  svg :global(*) { transform-box: fill-box; }
  .glow { animation: egg-pulse 1.2s ease-in-out infinite; transform-origin: 50% 50%; }
  .upper { transform-origin: 50% 100%; animation: egg-sway 1.2s ease-in-out infinite; filter: drop-shadow(0 0 6px rgba(255, 122, 61, 0.55)); }
  .legs { transform-origin: 50% 100%; animation: egg-hips 1.2s ease-in-out infinite; }
  .head { transform-origin: 50% 100%; animation: egg-nod 1.2s ease-in-out infinite; }
  .flex { transform-origin: 0% 100%; animation: egg-flex 2.4s ease-in-out infinite; }
  .bicep { transform-origin: 50% 50%; animation: egg-bicep 2.4s ease-in-out infinite; }
  .wink { transform-origin: 50% 50%; animation: egg-wink 2.4s ease-in-out infinite; }
  .brows { animation: egg-brow 0.6s ease-in-out infinite; }
  .spray circle { animation: egg-drop 1.2s ease-out infinite; }
  .spark { transform-origin: 50% 50%; animation: egg-twinkle 0.9s ease-in-out infinite; }
  .spark.s2 { animation-delay: 0.45s; }

  @keyframes egg-spin { to { transform: rotate(360deg); } }
  @keyframes egg-pulse { 50% { transform: scale(1.08); opacity: 0.8; } }
  @keyframes egg-sway { 0%, 100% { transform: translateX(-4px) rotate(-5deg); } 50% { transform: translateX(4px) rotate(5deg); } }
  @keyframes egg-hips { 0%, 100% { transform: translateX(3px) skewX(3deg); } 50% { transform: translateX(-3px) skewX(-3deg); } }
  @keyframes egg-nod { 0%, 100% { transform: rotate(4deg); } 50% { transform: rotate(-4deg); } }
  @keyframes egg-flex { 0%, 30%, 100% { transform: rotate(0); } 45%, 75% { transform: rotate(-10deg); } }
  @keyframes egg-bicep { 0%, 30%, 100% { transform: scale(1); } 45%, 75% { transform: scale(1.35); } }
  @keyframes egg-wink { 0%, 55%, 70%, 100% { transform: scaleY(1); } 60%, 65% { transform: scaleY(0.12); } }
  @keyframes egg-brow { 0%, 100% { transform: translateY(0); } 50% { transform: translateY(-3px); } }
  @keyframes egg-drop { 0% { transform: translate(0, 0) scale(0.6); opacity: 0; } 15% { opacity: 1; } 100% { transform: translate(var(--dx), var(--dy)) scale(1.2); opacity: 0; } }
  @keyframes egg-twinkle { 50% { transform: scale(0.4) rotate(45deg); opacity: 0.4; } }

  @media (prefers-reduced-motion: reduce) {
    .beams, .glow, .upper, .legs, .head, .flex, .bicep, .wink, .brows, .spark { animation: none; }
    .spray circle { animation: none; opacity: 1; transform: translate(calc(var(--dx) * 0.6), calc(var(--dy) * 0.6)); }
    .flex { transform: rotate(-10deg); }
    .bicep { transform: scale(1.3); }
    .wink { transform: scaleY(0.12); }
  }
</style>
