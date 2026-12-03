import {chatTargetOptions, parseTarget, routesFor} from './routing.js';
import {spendLabel, usd} from './spending.js';

export function bindingOptions(providers, routes, project) {
  return [
    ...chatTargetOptions(providers).map(o => ({...o, value: `model:${o.value}`, target: parseTarget(o.value)})),
    ...routesFor(routes, project).map(r => ({value: `route:${r.key}`, label: `Route ${r.key}`, sub: r.primary.model, route: r.key})),
  ];
}

export function attemptChoices(rows, agents, bindings) {
  return rows.map(row => {
    const binding = bindings.find(o => o.value === row.binding);
    return {
      ...(agents.some(o => o.value === row.agent) ? {agent:row.agent} : {}),
      ...(binding?.target ? {model:binding.target} : binding?.route ? {route:binding.route} : {}),
    };
  });
}

export function attemptCost(spend) {
  if (spend?.unpriced_calls > 0 && !spend.priced_calls) {
    return `${spend.unpriced_calls} ${spend.unpriced_calls === 1 ? 'call' : 'calls'} unpriced`;
  }
  return spendLabel(spend) || 'Not recorded';
}

export function newBatchId() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0,8)}-${hex.slice(8,12)}-${hex.slice(12,16)}-${hex.slice(16,20)}-${hex.slice(20)}`;
}

export function sharedBudget(row) {
  const limit = row?.limits?.limit_usd;
  if (!Number.isFinite(limit)) return '';
  const spent = row?.spend?.known_usd;
  const left = Number.isFinite(spent)
    ? `${row.spend.unpriced_calls > 0 ? 'at most ' : ''}${usd(Math.max(0, limit - spent))}`
    : 'unknown';
  return `Remaining card budget: ${left}. The attempts share this limit.`;
}
