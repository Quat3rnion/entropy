// A save lost to a newer version of the same record. The controller refuses it (409), so nothing is overwritten. The form then takes the
// newer values of the fields that were not changed here and keeps the changed ones; the next save carries the newer version.
const text = v => JSON.stringify(v ?? null);

/**
 * form is what the user sees, original what the form started from, newer the stored version as a form. joined lists fields that only make
 * sense together. Returns the merged form (with the field order of newer, so an unedited form equals newer) and one change for each field
 * that the newer version changed: {field, value, kept}. kept is true when the form still has another value that a save would write.
 */
export function mergeEdit(form, original, newer, joined = []) {
  const merged = {...newer}, changes = [];
  const names = new Set([...Object.keys(newer), ...Object.keys(original), ...Object.keys(form)]);
  const group = name => joined.find(fields => fields.includes(name)) ?? [name];
  for (const name of names) {
    const mine = group(name).some(field => text(form[field]) !== text(original[field]));
    if (mine) { if (form[name] === undefined) delete merged[name]; else merged[name] = form[name]; }
    if (text(newer[name]) !== text(original[name])) changes.push({field: name, value: newer[name], kept: text(merged[name]) !== text(newer[name])});
  }
  return {form: merged, changes};
}
