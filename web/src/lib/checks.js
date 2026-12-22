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

// The check names that Entropy records for a verified candidate. A published pull request adds the names of the forge checks that passed.
export const RECORDED_CHECKS = ['regression', 'base'];
/** Required names that stay not_run and block completion, unless a forge check with the same name passes. */
export const uncountedChecks = names => (names ?? []).filter(n => !RECORDED_CHECKS.includes(n));
