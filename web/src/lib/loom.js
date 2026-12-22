// Compare like-for-like host medians, not the direction of a supplied speedup ratio.
export function latencyChange(dispatch) {
  if (dispatch.kind === 'profile') return 'Profile · nonqualifying';
  const a = dispatch.host?.baseline?.median_ns;
  const b = dispatch.host?.candidate?.median_ns;
  if (!Number.isFinite(a) || !Number.isFinite(b) || a <= 0 || b < 0) return 'Unavailable';
  if (a === b) return 'Unchanged';
  const delta = Number((100 * ((b - a) / a)).toPrecision(4));
  if (b < a) return `Faster · ${delta}%`;
  const regression = dispatch.kind === 'guard' && b > a * 1.03;
  return `${regression ? 'Guard regression' : 'Slower'} · +${delta}%`;
}

function difference(a, b) {
  return Number.isFinite(a) && Number.isFinite(b) ? b - a : null;
}

function bounds(values) {
  let low = Infinity, high = -Infinity;
  for (const value of values) {
    if (!Number.isFinite(value)) continue;
    low = Math.min(low, value);
    high = Math.max(high, value);
  }
  return low <= high ? [low, high] : [];
}

export function position(value, [low, high]) {
  return high === low ? 50 : 100 * ((value - low) / (high - low));
}

export function timeline(samples, metric) {
  const times = bounds(samples.map(sample => sample.time_ns));
  const domain = bounds(samples.map(sample => Number.isFinite(sample.time_ns) ? sample[metric] : null));
  const points = samples.map((sample, index) => {
    if (!Number.isFinite(sample.time_ns) || !Number.isFinite(sample[metric])) return null;
    const prev = samples[index - 1];
    return {
      x: position(sample.time_ns, times),
      y: 100 - position(sample[metric], domain),
      connected: Number.isFinite(prev?.time_ns) && Number.isFinite(prev[metric])
        && prev.time_ns < sample.time_ns && prev.kind === sample.kind
    };
  });
  return {points, domain, start: times[0], duration: times.length ? times[1] - times[0] : null};
}

export function distribution(host) {
  const rows = ['baseline', 'candidate'].map(key => {
    const stats = host?.[key];
    const samples = (stats?.trials_ns ?? []).filter(Number.isFinite);
    const median = Number.isFinite(stats?.median_ns) ? stats.median_ns : null;
    const range = stats?.range_ns;
    const reported = Array.isArray(range) && range.length === 2 && range.every(Number.isFinite) && range[0] <= range[1];
    return {key, samples, median, range: reported ? range : bounds(samples), reported};
  });
  return {rows, domain: bounds(rows.flatMap(row => [...row.samples, ...row.range, row.median]))};
}

export function selectRun(runs, runId) {
  return runs.find(run => run.id === runId) ?? runs.find(run => run.dispatches?.length) ?? runs[0];
}

function membership(a, b, k) {
  if (![a, b].every(rank => Number.isInteger(rank) && rank > 0)) return 'Unavailable';
  if (a <= k) return b <= k ? 'In both' : 'Left';
  return b <= k ? 'Entered' : 'Outside both';
}

export function numerics(dispatch, k = 5) {
  const exact = dispatch.correctness?.bitwise;
  const tokens = (dispatch.logits?.tokens ?? []).map(token => {
    const delta = difference(token.baseline, token.candidate);
    return {...token, error: delta === null ? null : Math.abs(delta),
      membership: membership(token.baseline_rank, token.candidate_rank, k),
      rankChange: difference(token.baseline_rank, token.candidate_rank)};
  });
  return {
    bitwise: exact === false ? 'Mismatch' : exact === true ? 'Match' : 'Unavailable',
    compared: tokens.filter(t => t.error !== null).length,
    mismatches: tokens.filter(t => t.error > 0).length,
    tokens
  };
}
