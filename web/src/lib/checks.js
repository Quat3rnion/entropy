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

/** The way out for a project folder without a Git base. */
export const gitWayOut = settings => settings?.git_subfolder
  ? 'this folder is a subfolder of a repository, so import the repository root'
  : 'commit the project folder first';

// The check names that Entropy records for a verified candidate. A published pull request adds the names of the forge checks that passed.
export const RECORDED_CHECKS = ['regression', 'base'];
/** The check names that the contract editor offers: the names that Entropy records come first, also before a card has a check. */
export const contractOptions = (draft, required, recorded) => [...new Set([...RECORDED_CHECKS, ...draft, ...required, ...recorded])].map(name => {
  const from = required.includes(name) ? 'in the contract' : recorded.includes(name) ? 'recorded on this card' : '';
  return {value: name, label: name, sub: RECORDED_CHECKS.includes(name) ? `Entropy records it${from && `, ${from}`}` : from || 'new name'};
});
/** Required names without a recorded pass that Entropy does not record: they block completion until a forge check with the same name passes. */
export const uncountedChecks = (names, recorded) => (names ?? []).filter(n => !RECORDED_CHECKS.includes(n) && !recorded?.some(r => r.name === n && r.passed === true));
