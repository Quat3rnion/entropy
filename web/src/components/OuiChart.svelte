<script>
  // A bar or line chart of an openui-lang block (M7.31): inline SVG drawn in pixels at the measured width, so text never scales. Series use the
  // chart tokens (--chart-1 .. --chart-6). The SVG has a title and a description; the numbers are also in a data table under "Data table".
  import {chartScale, shortNumber} from '../lib/openui.js';
  let {kind = 'bar', labels = [], series = [], unit = '', whole = false, label = ''} = $props();
  const uid = 'ch-' + Math.random().toString(36).slice(2, 8);
  const H = 200, PAD = {l: 44, r: 8, t: 10, b: 28};
  let w = $state(0);
  const W = $derived(Math.max(200, w || 320));
  const sc = $derived(chartScale(series, {whole: kind === 'bar' && whole}));
  const n = $derived(Math.max(labels.length, ...series.map(s => s.values.length), 0));
  const pw = $derived(W - PAD.l - PAD.r), ph = H - PAD.t - PAD.b;
  const y = v => PAD.t + ph - ((v - sc.min) / (sc.max - sc.min || 1)) * ph;
  const band = $derived(n ? pw / n : pw);
  const every = $derived(Math.max(1, Math.ceil((n * 64) / Math.max(pw, 1))));
  const color = i => `var(--chart-${(i % 6) + 1})`;
  const fmt = v => (Number.isFinite(v) ? `${shortNumber(v)}${unit ? ' ' + unit : ''}` : 'no value');
  const cut = s => (s.length > 12 ? s.slice(0, 11) + '\u2026' : s);
  const desc = $derived(`${kind === 'bar' ? (whole ? 'Stacked bar' : 'Bar') : 'Line'} chart of ${series.map(s => s.name).join(', ') || 'no series'} over ${n} ${n === 1 ? 'point' : 'points'}${unit ? `, in ${unit}` : ''}. Range ${fmt(sc.min)} to ${fmt(sc.max)}.`);
  // Bars: grouped side by side, or stacked when whole.
  const bars = $derived.by(() => {
    if (kind !== 'bar') return [];
    const out = [], k = Math.max(series.length, 1), inner = band * 0.72, gap = band * 0.14;
    for (let i = 0; i < n; i++) {
      let pos = 0, neg = 0;
      series.forEach((s, si) => {
        const v = s.values[i]; if (!Number.isFinite(v)) return;
        if (whole) { const from = v >= 0 ? pos : neg, to = from + v; if (v >= 0) pos = to; else neg = to; out.push({si, i, v, x: PAD.l + i * band + gap, w: inner, y: Math.min(y(from), y(to)), h: Math.abs(y(from) - y(to))}); }
        else { const bw = inner / k; out.push({si, i, v, x: PAD.l + i * band + gap + si * bw, w: Math.max(1, bw - 1), y: Math.min(y(0), y(v)), h: Math.abs(y(v) - y(0))}); }
      });
    }
    return out;
  });
  const lines = $derived(kind === 'line' ? series.map((s, si) => ({si, pts: s.values.map((v, i) => (Number.isFinite(v) ? {i, v, x: PAD.l + i * band + band / 2, y: y(v)} : null))})) : []);
  const path = pts => { let d = '', pen = false; for (const p of pts) { if (!p) { pen = false; continue; } d += `${pen ? 'L' : 'M'}${p.x.toFixed(1)},${p.y.toFixed(1)} `; pen = true; } return d.trim(); };
</script>

<figure class="oui-chart" data-oui-chart={kind}>
  {#if label}<figcaption class="oui-chart-cap">{label}</figcaption>{/if}
  <div class="oui-chart-box" bind:clientWidth={w}>
    <svg width={W} height={H} viewBox="0 0 {W} {H}" role="img" aria-labelledby="{uid}-t {uid}-d" focusable="false">
      <title id="{uid}-t">{label || (kind === 'bar' ? 'Bar chart' : 'Line chart')}</title>
      <desc id="{uid}-d">{desc}</desc>
      {#each sc.ticks as tk (tk)}
        <line x1={PAD.l} x2={W - PAD.r} y1={y(tk)} y2={y(tk)} class="oui-grid" data-zero={tk === 0 ? 'true' : undefined} />
        <text x={PAD.l - 6} y={y(tk) + 4} text-anchor="end" class="oui-axis">{shortNumber(tk)}</text>
      {/each}
      {#each bars as b (b.si + ':' + b.i)}<rect x={b.x} y={b.y} width={b.w} height={Math.max(b.h, 0.5)} rx="2" fill={color(b.si)}><title>{series[b.si].name}, {labels[b.i] ?? `#${b.i + 1}`}: {fmt(b.v)}</title></rect>{/each}
      {#each lines as l (l.si)}
        <path d={path(l.pts)} fill="none" stroke={color(l.si)} stroke-width="2" stroke-linejoin="round" />
        {#each l.pts as p, k (k)}{#if p}<circle cx={p.x} cy={p.y} r="3" fill={color(l.si)}><title>{series[l.si].name}, {labels[p.i] ?? `#${p.i + 1}`}: {fmt(p.v)}</title></circle>{/if}{/each}
      {/each}
      {#each Array.from({length: n}, (_, i) => i) as i (i)}
        {#if i % every === 0}<text x={PAD.l + i * band + band / 2} y={H - 8} text-anchor="middle" class="oui-axis">{cut(labels[i] ?? `#${i + 1}`)}</text>{/if}
      {/each}
    </svg>
  </div>
  {#if series.length > 1 || series[0]?.name}
    <ul class="plain oui-legend" aria-label="Series">{#each series as s, si (si)}<li><span class="oui-dot" style="background:{color(si)}" aria-hidden="true"></span>{s.name}</li>{/each}</ul>
  {/if}
  <details class="disclosure flat oui-data"><summary>Data table</summary>
    <div class="dbody"><div class="table-wrap"><table class="data"><thead><tr><th>Label</th>{#each series as s, si (si)}<th class="num">{s.name}</th>{/each}</tr></thead>
      <tbody>{#each Array.from({length: n}, (_, i) => i) as i (i)}<tr><td data-label="Label">{labels[i] ?? `#${i + 1}`}</td>{#each series as s, si (si)}<td data-label={s.name} class="num">{fmt(s.values[i])}</td>{/each}</tr>{/each}</tbody></table></div></div>
  </details>
</figure>
