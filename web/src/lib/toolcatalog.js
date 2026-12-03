// Tool catalogue for the rule and allowlist pickers (M7.40), and a mirror of the controller's matchers.
// Sources, all read from the controller: GET /api/tools (built-in tools) and GET /api/mcp (MCP server records with the tools found by Connect).
// The controller has no list of other tool names, so the pickers list only these and accept any typed pattern.
import {mcpView, toolAccess} from './catalog.js';

// Exact port of `wildcard` in crates/harness/src/tool_permissions.rs: the pattern must match the whole value; `*` is zero or more
// characters and crosses path separators; `?` is exactly one character. Characters are Unicode scalar values, as in Rust.
export function wildcard(pattern, value) {
  const p = Array.from(String(pattern)), v = Array.from(String(value));
  let pi = 0, vi = 0, retry = null;
  while (vi < v.length) {
    const c = p[pi];
    if (c === '*') { pi += 1; retry = [pi, vi]; }
    else if (c !== undefined && (c === '?' || c === v[vi])) { pi += 1; vi += 1; }
    else if (retry) { pi = retry[0]; vi = retry[1] + 1; retry = [retry[0], vi]; }
    else return false;
  }
  return p.slice(pi).every(c => c === '*');
}

// LegacyRule::matches: one trailing `*` makes a prefix; anything else is an exact name.
export const legacyMatch = (pattern, tool) => (pattern.endsWith('*') ? tool.startsWith(pattern.slice(0, -1)) : pattern === tool);

// How a field compares a pattern with a name:
//   glob    ordered rule, tool or resource field (wildcard)
//   literal ordered rule saved from an approval (exact text)
//   legacy  legacy rule pattern (exact or trailing-* prefix)
//   exact   agent tool allowlist (the controller compares names exactly)
//   host    host field (wildcard, ASCII case-insensitive)
export const MATCH_MODES = ['glob', 'literal', 'legacy', 'exact', 'host'];
export function matcher(mode) {
  if (mode === 'legacy') return legacyMatch;
  if (mode === 'literal' || mode === 'exact') return (p, v) => p === v;
  if (mode === 'host') return (p, v) => wildcard(p.replace(/[A-Z]/g, c => c.toLowerCase()), v.replace(/[A-Z]/g, c => c.toLowerCase()));
  return wildcard;
}
export const isPattern = (text, mode) => (mode === 'legacy' ? String(text).endsWith('*') : mode === 'glob' || mode === 'host' ? /[*?]/.test(String(text)) : false);
export const matchingNames = (pattern, names, mode = 'glob') => {
  const s = String(pattern ?? ''); if (!s) return [];
  const m = matcher(mode); return names.filter(n => m(s, n));
};

const firstSentence = text => { const s = String(text ?? '').replace(/\s+/g, ' ').trim(); const m = /^(.+?[.!?])(\s|$)/.exec(s); const one = m ? m[1] : s; return one.length > 90 ? one.slice(0, 89) + '…' : one; };

// GET /api/tools answers the built-in tool schemas: [{name, description, input_schema}]. A plain list of names is accepted too.
export function builtinOptions(list) {
  if (!Array.isArray(list)) return [];
  const seen = new Set(), out = [];
  for (const x of list) {
    const name = typeof x === 'string' ? x : typeof x?.name === 'string' ? x.name : '';
    if (!name || seen.has(name)) continue; seen.add(name);
    out.push({value: name, label: name, sub: firstSentence(x?.description), group: 'Built-in tools', keywords: String(x?.description ?? '')});
  }
  return out.sort((a, b) => a.value.localeCompare(b.value));
}

// MCP servers as the `server` resource of the mcp tool: the record name is what an agent passes as `server`.
export function mcpServerOptions(records) {
  if (!Array.isArray(records)) return [];
  const seen = new Set(), out = [];
  for (const r of records) {
    if (!r || typeof r.name !== 'string' || !r.name || seen.has(r.name)) continue; seen.add(r.name);
    const v = mcpView(r), callable = v.tools.filter(t => toolAccess(v, t.name) === 'read_only').length;
    const state = [r.status || 'status unknown', r.trusted ? 'trusted' : 'not trusted', v.tools.length ? `${callable} of ${v.tools.length} tools read-only` : 'tools not known yet'];
    out.push({value: r.name, label: r.name, sub: state.join(' | '), group: 'MCP servers'});
  }
  return out.sort((a, b) => a.value.localeCompare(b.value));
}

// MCP tool names (the `name` resource), grouped by server. With a server pattern, only servers that it matches are listed.
export function mcpToolOptions(records, serverPattern = '', mode = 'glob') {
  if (!Array.isArray(records)) return [];
  const m = matcher(mode), byName = new Map();
  const servers = records.filter(r => r && typeof r.name === 'string' && r.name && (!serverPattern || m(serverPattern, r.name))).sort((a, b) => a.name.localeCompare(b.name));
  for (const r of servers) {
    const v = mcpView(r);
    for (const t of v.tools) {
      const access = toolAccess(v, t.name) === 'read_only' ? 'read-only' : 'blocked';
      const hit = byName.get(t.name);
      if (hit) { hit.servers.push(`${r.name} (${access})`); continue; }
      byName.set(t.name, {value: t.name, label: t.name, group: `MCP server ${r.name}`, servers: [`${r.name} (${access})`], keywords: `${r.name} ${t.description}`});
    }
  }
  return [...byName.values()].map(({servers, ...o}) => ({...o, sub: servers.join(', ')}));
}

// One line that says what a typed value matches among the known names. `noun` is plural ("known tools").
export function matchSummary(value, names, mode = 'glob', noun = 'known tools') {
  const s = String(value ?? '');
  if (!s) return {count: 0, names: [], text: ''};
  const hits = matchingNames(s, names, mode);
  const one = noun.replace(/s$/, '');
  if (!names.length) return {count: 0, names: [], text: `No ${noun} are listed, so matches cannot be shown.`};
  if (!hits.length) return {count: 0, names: [], text: `Matches nothing yet among the ${names.length} ${noun}.`};
  if (hits.length === 1 && hits[0] === s) return {count: 1, names: hits, text: `A ${one}.`};
  const shown = hits.slice(0, 5), more = hits.length - shown.length;
  return {count: hits.length, names: hits, text: `Matches ${hits.length} ${hits.length === 1 ? one : noun}: ${shown.join(', ')}${more ? ` and ${more} more` : ''}.`};
}

// Filter for the open list. A wildcard pattern lists what it matches; plain text filters by name, description and group.
export function pickerMatches(options, text, mode = 'glob') {
  const s = String(text ?? '').trim();
  if (!s) return options;
  if (isPattern(s, mode)) { const m = matcher(mode); return options.filter(o => m(s, o.value)); }
  const q = s.toLowerCase();
  const starts = [], has = [];
  for (const o of options) {
    const name = o.value.toLowerCase();
    if (name.startsWith(q)) starts.push(o);
    else if (name.includes(q) || `${o.label} ${o.sub ?? ''} ${o.group ?? ''} ${o.keywords ?? ''}`.toLowerCase().includes(q)) has.push(o);
  }
  return [...starts, ...has];
}

// The entry that commits typed text. Never offered for an exact known name, or for text the field cannot hold.
export function customEntry(text, names, mode = 'glob', noun = 'known tools') {
  const s = String(text ?? '').trim();
  if (!s || names.includes(s)) return null;
  const sum = matchSummary(s, names, mode, noun);
  const exact = mode === 'exact' || mode === 'literal';
  return {value: s, custom: true, label: exact ? `Use name "${s}"` : `Use pattern "${s}"`, sub: exact ? `Not one of the ${noun}.` : sum.text};
}

// Comma- or space-separated text pasted into an allowlist.
export const splitNames = text => String(text ?? '').split(/[\s,]+/).map(x => x.trim()).filter(Boolean);
