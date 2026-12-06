// A minimal valid recipe for the New library recipe editor. The format is in docs/recipes.md.
export const RECIPE_DOC_URL = 'https://github.com/Quat3rnion/entropy/blob/main/docs/recipes.md';
export const RECIPE_TEMPLATE = `name = "review-report"
version = 1
description = "Inspect and summarize a report."
agent = "orchestrator"
prompt = "Inspect the report named {{report}}. Give a {{detail}} assessment."

[parameters.report]
type = "string"

[parameters.detail]
type = "enum"
choices = ["brief", "full"]
default = "brief"
`;

export function initialParameters(schema) {
  return Object.fromEntries(Object.entries(schema ?? {}).flatMap(([key, spec]) =>
    spec.default == null ? [] : [[key, spec.default]]));
}

export function parameterOptions(spec, refs) {
  const values = spec.type === 'enum' ? spec.choices :
    spec.type === 'host' ? refs?.hosts :
    spec.type === 'secret' ? refs?.secrets :
    spec.type === 'bool' ? ['true', 'false'] : [];
  return (values ?? []).map(value => ({value, label: value}));
}

export function parameterInput(schema, fields, refs) {
  const parameters = {};
  for (const [key, spec] of Object.entries(schema ?? {})) {
    const v = Object.hasOwn(fields, key) ? fields[key] : spec.default;
    let value = v;
    let valid = false;
    switch (spec.type) {
      case 'string': valid = typeof v === 'string' && !v.includes('\0') && new TextEncoder().encode(v).length <= 4096; break;
      case 'number':
        value = typeof v === 'string' && v.trim() ? Number(v) : v;
        valid = typeof value === 'number' && Number.isFinite(value);
        break;
      case 'bool':
        value = v === 'true' ? true : v === 'false' ? false : v;
        valid = typeof value === 'boolean';
        break;
      case 'enum': case 'host': case 'secret':
        valid = parameterOptions(spec, refs).some(option => option.value === v);
        break;
    }
    if (!valid) return {parameters: null, problem: `Give a valid value for ${key}.`};
    Object.defineProperty(parameters, key, {value, enumerable: true});
  }
  return {parameters, problem: ''};
}
