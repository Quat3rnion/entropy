export function checkState(row) {
  return row?.passed === true ? 'passed' : row?.passed === false ? 'failed' : 'not_run';
}
