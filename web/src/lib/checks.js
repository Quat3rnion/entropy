export function checkState(row) {
  return row?.passed === true ? 'passed' : row?.passed === false ? 'failed' : 'not_run';
}

// The verification results of a candidate. A result the controller did not send (older records have no shared_tree) is not_run, never passed.
const CANDIDATE_CHECKS = {regression: 'Regression', base: 'Base', shared_tree: 'Shared tree'};
export const candidateChecks = checks => Object.entries(CANDIDATE_CHECKS).map(([name, label]) => {
  const state = checks?.[name];
  return {name, label, state: state === 'passed' || state === 'failed' ? state : 'not_run'};
});

/** The hint for a candidate that passed while the worker directory failed. This is evidence for the operator; it does not gate an action. */
export const sharedTreeHint = checks => checks?.regression === 'passed' && checks.shared_tree === 'failed'
  ? 'The shared tree check runs the verification command in the worker directory, which can contain files that are not in the candidate. Read its build log in Checks before approval.' : '';
