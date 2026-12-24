import {redactText} from './format.js';
// A save lost to a newer version of the same record. The controller refuses it (409), so nothing is overwritten. The form then takes the
// newer values of the fields that were not changed here and keeps the changed ones; the next save carries the newer version.
const sorted = (_, v) => (v && typeof v === 'object' && !Array.isArray(v) ? Object.fromEntries(Object.keys(v).sort().map(k => [k, v[k]])) : v);
const text = v => JSON.stringify(v ?? null, sorted);
/** True when two forms have the same values. The order of the fields does not count, and a missing field equals null. */
export const sameForm = (a, b) => [...new Set([...Object.keys(a), ...Object.keys(b)])].every(name => text(a[name]) === text(b[name]));

/**
 * form is what the user sees, original what the form started from, newer the stored version as a form. joined lists fields that only make
 * sense together; as a function it gets the newer form. Returns the merged form (with the field order of newer, so an unedited form equals newer) and one change for each field
 * that the newer version changed: {field, value, kept}. kept is true when the form still has another value that a save would write.
 * normal gives a form as the controller stores it (trimmed, sorted, with defaults), so a difference that it does not store is not a change.
 */
export function mergeEdit(form, original, newer, joined = [], normal = value => value) {
  const merged = {...newer}, changes = [], mineNow = normal(form), start = normal(original), stored = normal(newer);
  const names = new Set([...Object.keys(newer), ...Object.keys(original), ...Object.keys(form)]);
  const groups = typeof joined === 'function' ? joined(newer) : joined, group = name => groups.find(fields => fields.includes(name)) ?? [name];
  for (const name of names) {
    const mine = group(name).some(field => text(mineNow[field]) !== text(start[field]));
    if (mine) { if (form[name] === undefined) delete merged[name]; else merged[name] = form[name]; }
    if (text(stored[name]) !== text(start[name])) changes.push({field: name, value: newer[name], kept: mine && text(mineNow[name]) !== text(stored[name])});
  }
  return {form: merged, changes};
}

const shown = v => (v == null || v === '' ? 'not set' : typeof v === 'boolean' ? (v ? 'on' : 'off') : typeof v === 'object' && !Object.keys(v).length ? 'none' : Array.isArray(v) && v.every(x => typeof x !== 'object') ? v.join(', ')
  : typeof v === 'object' ? JSON.stringify(v, null, 2) : String(v));
/** Changes as rows for EditConflict. labels names the fields; show returns the text of a value, or undefined for the usual text. */
export const conflictRows = (changes, labels = {}, show = () => undefined) =>
  changes.map(c => ({label: labels[c.field] ?? c.field, value: redactText(show(c) ?? shown(c.value)), kept: c.kept}));

/** The error of a save that was held back because the record changed. The form explains it, so submit() shows no second message. */
export const conflictError = (message, cause, more = {}) => Object.assign(new Error(message, {cause}), {conflict: true, ...more});

/**
 * One press of Save on a record that other forms, users and agents also write. read() gives the stored record: {form, version, ...}, or
 * null when it is gone. write() sends the save. With a version the controller refuses an old copy (400 or 409); the record is then read
 * again. Without a version the record is read before the write, because the controller cannot see that the copy is old. A write without an
 * answer is compared with the stored record. Nothing is written after a change was found: the error has `newer` (the read record with the
 * merged form, the new starting point and the changes), and the next press saves.
 * normal gives a form as the controller stores it. sent is the form that a complete save leaves in the record, when it is not form itself.
 * unsure is true when the save has a part that the record never shows, such as a new key: then an equal record does not prove the save.
 * Returns {result} after a write, or {stored} when the record already has these values.
 */
export async function saveOver({what, form, original, version, read, write, joined, normal = value => value, sent = form, unsure = false}) {
  const versioned = version !== undefined, same = (a, b) => sameForm(normal(a), normal(b));
  async function changed(cause) {
    let now;
    try { now = await read(); }
    catch (e) {
      if (cause && cause.status !== 409) throw cause;
      throw new Error(cause ? `The ${what} changed after you opened it, and the newer version could not be read. Your changes are not saved. Try again.`
        : `The current ${what} could not be read, so nothing was sent. ${e.message}`, {cause: cause ?? e});
    }
    // The controller answers 404 for a deleted record, so another refusal keeps its own reason.
    if (!now && cause?.status === 400) throw cause;
    if (!now) throw Object.assign(new Error(`The ${what} was deleted after you opened it. Your changes are not saved.`, {cause}), {gone: true});
    if (versioned ? now.version === version : same(now.form, original)) return null;
    if (same(now.form, sent)) {
      if (!unsure) return {stored: now};
      if (cause) throw cause;
      return null;
    }
    const merged = mergeEdit(form, original, now.form, joined, normal);
    throw conflictError(`The ${what} changed after you opened it. Your changes are not saved; the newer version is shown.`, cause,
      {newer: {...now, form: merged.form, original: now.form, changes: merged.changes}});
  }
  if (!versioned) { const done = await changed(); if (done) return done; }
  try { return {result: await write()}; }
  catch (e) {
    if (!e.unknown && !(versioned && (e.status === 409 || e.status === 400))) throw e;
    const done = await changed(e);
    if (done) return done;
    throw e;
  }
}
