// One unsaved project setting (1.11). A field remembers the saved value it was edited from (base), the value in the
// control (value) and the project it belongs to. The board polls the settings every 5 seconds, so every read goes
// through rebase(): an untouched field follows the saved value, an edited field keeps the edit, and a field never
// carries an edit into another project. Equality is strict, so use primitive values (null is a value).

/** A clean field that shows the saved value. */
export const track = (saved, project) => ({base: saved, value: saved, project});

/** Apply one settings read to a field. */
export function rebase(field, saved, project) {
  // A field with no saved value yet has no edit: a checkbox that mounts early writes false into it.
  if (!field || field.project !== project || field.base === undefined || field.value === field.base || field.value === saved) return track(saved, project);
  return field;
}

/** Apply a choice in the control. Choosing the current saved value by hand accepts it: the field is clean and its base
 * is that value, also when no new read follows. Any other choice keeps the base. */
export function accept(field, saved, project) {
  if (!field || field.project !== project || field.value === saved) return track(saved, project);
  return field;
}

/** The control differs from the saved value: Save and Discard are offered. */
export const isDirty = (field, saved) => !!field && field.value !== saved;

/** Someone else saved a different value while this field was edited, or undefined. */
export const conflictOf = (field, saved) => isDirty(field, saved) && field.base !== saved ? {saved} : undefined;
