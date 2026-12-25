import {chatTargetOptions, parseTarget, routesFor, targetValue} from './routing.js';

export const phaseKey = target => target?.route ? `route:${target.route}`
  : target?.provider_id && target?.model ? `model:${targetValue(target)}` : '';

export const phaseLabel = (phase, model) => ['planner', 'editor'].includes(phase) && typeof model === 'string' && model
  ? `${phase === 'planner' ? 'Planner' : 'Editor'} · ${model}` : '';

export const targetLabel = target => target?.route ? `Route ${target.route}` : target?.model ?? '';

export function phaseModelOptions(routes, providers, project) {
  return [
    ...routesFor(routes, project).map(r => ({target: {route: r.key}, label: `Route ${r.key}`, sub: r.primary?.model})),
    ...chatTargetOptions(providers).map(o => ({target: parseTarget(o.value), label: o.label, model: o.model, provider: o.provider, sub: o.sub, keywords: o.keywords})),
  ].map(o => ({...o, value: phaseKey(o.target)}));
}
