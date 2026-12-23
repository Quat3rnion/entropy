import {mergeEdit} from './editConflict.js';

export const PLAN_FIELDS = {steps: 'Steps', files: 'Files', checks: 'Checks'};
const mapFields = fn => Object.fromEntries(Object.keys(PLAN_FIELDS).map(key => [key, fn(key)]));
export const planFields = draft => mapFields(key => (draft?.[key] ?? []).join('\n'));
export const planDraft = fields => mapFields(key => (fields[key] ?? '').split(/\r?\n/).map(line => line.trim()).filter(Boolean));
/** Continue an edit from a newer plan. fields is the form, original what it started from. rows are for EditConflict: what the newer plan changed. */
export function adoptPlan(fields, original, plan) {
  const newer = planFields(plan.draft), {form, changes} = mergeEdit(fields, original, newer);
  return {fields: form, original: newer, revision: plan.revision, rows: changes.map(({field, value, kept}) => ({label: PLAN_FIELDS[field], value, kept}))};
}
const bytes = text => new TextEncoder().encode(text).length;
export function planProblem(draft) {
  if (!draft.steps.length) return 'Enter at least one step.';
  for (const [key, label] of Object.entries(PLAN_FIELDS)) {
    if (draft[key].length > 32) return `${label}: use at most 32 entries.`;
    if (draft[key].some(line => bytes(line) > 512 || /[\0\r\n]/.test(line))) return `${label}: use one line and at most 512 bytes per entry.`;
  }
  return '';
}
export function decisionProblem(text, reject) {
  const value = text.trim();
  if (!value && reject) return 'Enter a comment to tell the agent what to change.';
  if (bytes(value) > 2048 || value.includes('\0')) return 'Use at most 2048 bytes for the comment.';
  return '';
}
export const modeValue = mode => mode === 'inherit' ? null : mode === 'on';
export const modeChoice = value => value == null ? 'inherit' : value ? 'on' : 'off';
