export function comparisonLink(location, project, card) {
  const params = new URLSearchParams({view:'board', project, card, tab:'overview', experiment:card});
  return `${new URL(location).pathname}?${params}`;
}

export function evidenceChoices(view) {
  return [
    ...view.attempts.map((attempt, index) => ({
      value:attempt.id, attempt,
      label:`Run ${index + 1} · ${attempt.variant} · ${attempt.state} · ${attempt.id.slice(0, 10)}`
    })).reverse(),
    ...view.experiment.imports.map(value => ({value, label:`Replay only · ${value}`})).reverse()
  ];
}

export const check = value => value === true ? 'passed' : value === false ? 'failed' : 'not_run';

export function beginRevision(name, variant, actor) {
  if (!actor || variant.author !== actor) return null;
  const latest = variant.snapshots.at(-1);
  return {name, parent:latest.revision, patch:latest.patch};
}

export function scopedAnalysis(data, project, card, id, replay) {
  if (data?.project !== project || data.card !== card || data.id !== id ||
      data.replay_only !== replay || !Array.isArray(data.runs)) {
    throw new Error('The evidence does not match this selection.');
  }
  return data;
}

export function accounts(provider, protocol, own) {
  if (!provider?.enabled || !provider.configured) return [];
  if (protocol === 'direct' && provider.auth_required === false) {
    return [{value:'none',scope:'none',label:'No authentication'}];
  }
  return (own ? ['personal','project'] : ['project']).flatMap(scope => {
    if (protocol === 'direct') {
      return provider.credentials?.[scope] === 'current' ? [{value:scope,scope,label:`${scope} credential`}] : [];
    }
    const value = provider.credentials_info?.[scope]?.account;
    return value ? [{value,scope,label:`${scope} · ${value}`}] : [];
  });
}

export function finishRequest(winner, preview) {
  const reviewed = preview?.winner;
  if (!winner || !reviewed || preview.eligible !== true || !preview.patch || !preview.pin ||
      reviewed.variant !== winner.variant || reviewed.revision !== winner.revision ||
      reviewed.baseline !== winner.baseline || !Array.isArray(winner.attempts) ||
      JSON.stringify(reviewed.attempts) !== JSON.stringify(winner.attempts)) return null;
  return {preview:preview.pin};
}
