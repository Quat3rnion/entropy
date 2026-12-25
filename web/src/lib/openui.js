// openui-lang (M7.31): the small UI language agents use for data, charts, steps and choices in a reply or a render interaction.
// A program is one statement per line, `name = Component(args)`; the first statement is normally `root = Stack([...])`. Arguments are
// positional only. Values are strings ("..." with \" escapes), numbers, true, false, null, arrays [...], objects {key: value}, component
// calls and references to other names. This file parses a program into a tree of plain nodes and holds the pure helpers the renderer uses
// (values, the chat message a Button sends, decision groups, chart scales). No DOM.
// The controller checks programs with the same acceptance (crates/harness/src/openui.rs); the shared programs in
// crates/harness/tests/fixtures/openui_programs.json keep the two in step.
import {redactText} from './format.js';

/** Positional signatures. The renderer knows exactly these components; any other name renders as "unsupported component X". */
export const SIGNATURES = {
  Stack: ['children'], Row: ['children'], Card: ['title', 'children'], Tabs: ['tabs'], Tab: ['label', 'children'], Details: ['title', 'children'],
  Text: ['markdown'], Badge: ['label', 'tone'], Callout: ['markdown', 'tone', 'title'], KeyValue: ['items'], Table: ['columns', 'rows'],
  Stat: ['label', 'value', 'delta', 'tone'], Progress: ['label', 'value', 'max'], Steps: ['items', 'direction'],
  BarChart: ['labels', 'series', 'unit', 'whole'], LineChart: ['labels', 'series', 'unit'], Series: ['name', 'values'],
  Choice: ['name', 'options', 'label', 'multiple'], Input: ['name', 'label', 'placeholder', 'multiline'], DateInput: ['name', 'label', 'time', 'value'],
  Slider: ['name', 'min', 'max', 'label', 'step', 'value', 'unit'], Button: ['label', 'variant', 'value']
};
export const COMPONENTS = Object.keys(SIGNATURES);
export const TONES = ['neutral', 'info', 'success', 'warning', 'error'];
export const FIELDS = ['Choice', 'Input', 'DateInput', 'Slider'];
const MAX_SOURCE = 200000, MAX_DEPTH = 40, MAX_TREE_DEPTH = 200, MAX_NODES = 5000;

/** A tone the renderer knows, or neutral. */
export const tone = v => (TONES.includes(v) ? v : 'neutral');
/** The design system's badge tone for an openui tone. */
export const badgeTone = v => ({info: 'info', success: 'ok', warning: 'warn', error: 'bad'})[tone(v)] ?? 'unknown';

class ParseError extends Error { constructor(message, line) { super(line ? `line ${line}: ${message}` : message); this.line = line ?? 0; } }

// ---------- tokenizer ----------
function tokenize(src) {
  const out = []; let i = 0, line = 1, depth = 0;
  const push = (t, v, extra = {}) => out.push({t, v, line, ...extra});
  while (i < src.length) {
    const c = src[i];
    if (c === '\n') { if (depth === 0) push('nl'); line++; i++; continue; }
    if (c === ' ' || c === '\t' || c === '\r') { i++; continue; }
    // A comment runs to the end of the line: // or #.
    if ((c === '/' && src[i + 1] === '/') || c === '#') { while (i < src.length && src[i] !== '\n') i++; continue; }
    if (c === '"' || c === "'") {
      const q = c, start = line; let s = ''; i++;
      for (;;) {
        if (i >= src.length) throw new ParseError('the string is not closed', start);
        const d = src[i];
        if (d === '\n') throw new ParseError('the string is not closed before the end of the line', start);
        if (d === q) { i++; break; }
        if (d === '\\') {
          const e = src[i + 1]; i += 2;
          if (e === 'n') s += '\n'; else if (e === 't') s += '\t'; else if (e === 'r') s += '\r';
          else if (e === 'u') { const h = src.slice(i, i + 4); if (!/^[0-9a-fA-F]{4}$/.test(h)) throw new ParseError('bad \\u escape', line); s += String.fromCharCode(parseInt(h, 16)); i += 4; }
          else if (e === undefined) throw new ParseError('the string is not closed', start);
          else s += e; // \" \\ \' \/ and any other escaped character stand for themselves
          continue;
        }
        s += d; i++;
      }
      push('str', s); continue;
    }
    const num = /^-?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?/.exec(src.slice(i, i + 64));
    if (num && (c === '-' || c === '.' || /\d/.test(c))) { push('num', Number(num[0])); i += num[0].length; continue; }
    const id = /^[A-Za-z_][A-Za-z0-9_]*/.exec(src.slice(i, i + 256));
    if (id) { push('id', id[0]); i += id[0].length; continue; }
    if ('([{'.includes(c)) { depth++; push('p', c); i++; continue; }
    if (')]}'.includes(c)) { depth = Math.max(0, depth - 1); push('p', c); i++; continue; }
    if (',:='.includes(c)) { push('p', c); i++; continue; }
    throw new ParseError(`unexpected character ${JSON.stringify(c)}`, line);
  }
  push('nl'); push('eof');
  return out;
}

// ---------- parser ----------
function parseTokens(tokens) {
  let p = 0;
  const peek = () => tokens[p], next = () => tokens[p++];
  const is = (t, v) => peek().t === t && (v === undefined || peek().v === v);
  const expect = (t, v, what) => { if (!is(t, v)) throw new ParseError(`expected ${what ?? v ?? t}, found ${desc(peek())}`, peek().line); return next(); };
  const desc = k => (k.t === 'eof' ? 'the end' : k.t === 'nl' ? 'the end of the line' : k.t === 'str' ? 'a string' : k.t === 'num' ? 'a number' : JSON.stringify(k.v));
  function value(depth) {
    if (depth > MAX_DEPTH) throw new ParseError('the program nests too deeply', peek().line);
    const k = peek();
    if (k.t === 'str' || k.t === 'num') { next(); return k.v; }
    if (k.t === 'p' && k.v === '[') {
      next(); const arr = [];
      while (!is('p', ']')) { arr.push(value(depth + 1)); if (!is('p', ']')) expect('p', ',', '"," or "]"'); }
      next(); return arr;
    }
    if (k.t === 'p' && k.v === '{') {
      next(); const obj = {};
      while (!is('p', '}')) {
        const key = peek(); if (key.t !== 'id' && key.t !== 'str') throw new ParseError(`expected an object key, found ${desc(key)}`, key.line);
        next(); expect('p', ':', '":"'); obj[key.v] = value(depth + 1);
        if (!is('p', '}')) expect('p', ',', '"," or "}"');
      }
      next(); return obj;
    }
    if (k.t === 'id') {
      next();
      if (k.v === 'true') return true; if (k.v === 'false') return false; if (k.v === 'null') return null;
      if (is('p', '(')) {
        next(); const args = [];
        while (!is('p', ')')) {
          if (peek().t === 'id' && tokens[p + 1]?.t === 'p' && tokens[p + 1].v === ':') throw new ParseError(`named arguments are not supported (${peek().v}: ...); pass the arguments in order`, peek().line);
          args.push(value(depth + 1)); if (!is('p', ')')) expect('p', ',', '"," or ")"');
        }
        next(); return {$c: k.v, args, line: k.line};
      }
      return {$ref: k.v, line: k.line};
    }
    throw new ParseError(`expected a value, found ${desc(k)}`, k.line);
  }
  const defs = new Map(), order = [];
  while (!is('eof')) {
    if (is('nl')) { next(); continue; }
    const name = expect('id', undefined, 'a name'); expect('p', '=', '"="');
    if (defs.has(name.v)) throw new ParseError(`${name.v} is defined twice`, name.line);
    defs.set(name.v, {value: value(0), line: name.line}); order.push(name.v);
    if (!is('nl') && !is('eof')) throw new ParseError(`expected the end of the line after the statement, found ${desc(peek())}`, peek().line);
  }
  return {defs, order};
}

// ---------- references and nodes ----------
function resolve(v, defs, stack, count, depth = 0, line = 0) {
  if (++count.n > MAX_NODES) throw new ParseError('the program is too large');
  if (depth > MAX_TREE_DEPTH) throw new ParseError('the program nests too deeply', line);
  const sub = (x, at = line, names = stack) => resolve(x, defs, names, count, depth + 1, at);
  if (Array.isArray(v)) return v.map(x => sub(x));
  if (v && typeof v === 'object') {
    if ('$ref' in v) {
      const d = defs.get(v.$ref);
      if (!d) throw new ParseError(`unknown name ${v.$ref}`, v.line);
      if (stack.includes(v.$ref)) throw new ParseError(`${v.$ref} refers to itself (${[...stack, v.$ref].join(' -> ')})`, v.line);
      return sub(d.value, v.line, [...stack, v.$ref]);
    }
    if ('$c' in v) return {$c: v.$c, args: v.args.map(x => sub(x, v.line)), line: v.line};
    const o = {}; for (const [k, x] of Object.entries(v)) o[k] = sub(x); return o;
  }
  return v;
}

// ---------- redaction ----------
// Redaction runs on the parsed values. A rule that runs on the source can change the program and stop the parse.
const CREDENTIAL = /(api[_-]?key|access[_-]?key|token|secret|passw(or)?d|authorization|credential|cookie)\w*$/i;
const HIDDEN = '[redacted]';
// Numbers and booleans pass. Each string under a hidden entry goes.
function hide(v) {
  if (typeof v === 'string') return HIDDEN;
  if (Array.isArray(v)) return v.map(hide);
  if (!v || typeof v !== 'object') return v;
  if ('$c' in v) return {...v, args: v.args.map(hide)};
  return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, hide(x)]));
}
const VALUE_COMPONENTS = ['Text', 'Badge', 'Stat', 'Callout'];
// A token or password, not a sentence or a label.
const looksLikeValue = v => typeof v === 'string' && !/\s/.test(v) && v.length >= 6 && (/\d/.test(v) || v.length >= 12);
function mask(v) {
  if (typeof v === 'string') return redactText(v);
  if (Array.isArray(v)) return v.map(mask);
  if (!v || typeof v !== 'object') return v;
  if ('$c' in v) return {...v, args: v.args.map(mask)};
  return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, CREDENTIAL.test(k) ? hide(x) : mask(x)]));
}
// A statement such as password = "..." or password = Text("...") holds the value itself. Other components draw as usual.
function maskNamed(defs) {
  for (const [name, d] of defs) {
    if (!CREDENTIAL.test(name)) continue;
    const v = d.value;
    if (typeof v === 'string') d.value = HIDDEN;
    else if (Array.isArray(v)) d.value = v.map(x => (typeof x === 'string' ? HIDDEN : x));
    else if (VALUE_COMPONENTS.includes(v?.$c)) d.value = {...v, args: v.args.map(x => (looksLikeValue(x) ? HIDDEN : x))};
  }
}

const isCall = v => !!v && typeof v === 'object' && !Array.isArray(v) && typeof v.$c === 'string';
const text = v => (v === null || v === undefined ? '' : typeof v === 'string' ? v : typeof v === 'number' || typeof v === 'boolean' ? String(v) : JSON.stringify(v));
const num = (v, d = null) => (typeof v === 'number' && Number.isFinite(v) ? v : typeof v === 'string' && v.trim() !== '' && Number.isFinite(Number(v)) ? Number(v) : d);
const list = v => (Array.isArray(v) ? v : v === null || v === undefined ? [] : [v]);

/** Turn a resolved value into a node {type, props, id}. ctx carries the counter, the current decision group and the field names. */
function toNode(v, ctx) {
  const id = ctx.next++;
  if (!isCall(v)) {
    // A bare string in a children list is Markdown text; anything else is shown as text.
    return {type: 'Text', id, props: {markdown: text(v)}};
  }
  const name = v.$c, sig = SIGNATURES[name];
  if (!sig) return {type: 'Unknown', id, props: {name}};
  const a = {}; sig.forEach((k, i) => { a[k] = v.args[i]; });
  const kids = (x, g = ctx.group) => { const saved = ctx.group; ctx.group = g; const out = list(x).map(c => toNode(c, ctx)); ctx.group = saved; return out; };
  switch (name) {
    case 'Stack': case 'Row': return {type: name, id, props: {}, children: kids(a.children)};
    case 'Card': case 'Details': {
      const title = text(a.title);
      // A Card is a decision group: its Buttons are one decision (OpenChamber's per-card buttons).
      const g = name === 'Card' ? {key: `g${id}`, title} : ctx.group;
      return {type: name, id, props: {title}, children: kids(a.children, g)};
    }
    case 'Tabs': return {type: 'Tabs', id, props: {}, children: list(a.tabs).map(t => (isCall(t) && t.$c === 'Tab' ? toNode(t, ctx) : toNode({$c: 'Tab', args: ['Tab', [t]]}, ctx)))};
    case 'Tab': return {type: 'Tab', id, props: {label: text(a.label) || 'Tab'}, children: kids(a.children)};
    case 'Text': return {type: 'Text', id, props: {markdown: text(a.markdown)}};
    case 'Badge': return {type: 'Badge', id, props: {label: text(a.label), tone: tone(a.tone)}};
    case 'Callout': return {type: 'Callout', id, props: {markdown: text(a.markdown), tone: tone(a.tone), title: text(a.title)}};
    case 'KeyValue': return {type: 'KeyValue', id, props: {items: list(a.items).map(x => (x && typeof x === 'object' && !Array.isArray(x) ? {label: text(x.label), value: text(x.value)} : Array.isArray(x) ? {label: text(x[0]), value: text(x[1])} : {label: '', value: text(x)}))}};
    case 'Table': {
      const columns = list(a.columns).map(text);
      const rows = list(a.rows).map(r => (Array.isArray(r) ? r.map(text) : r && typeof r === 'object' ? columns.map(c => text(r[c])) : [text(r)]));
      return {type: 'Table', id, props: {columns, rows}};
    }
    case 'Stat': return {type: 'Stat', id, props: {label: text(a.label), value: text(a.value), delta: text(a.delta), tone: tone(a.tone)}};
    case 'Progress': { const max = num(a.max, 100) || 100, value = Math.max(0, Math.min(max, num(a.value, 0))); return {type: 'Progress', id, props: {label: text(a.label), value, max}}; }
    case 'Steps': return {type: 'Steps', id, props: {direction: a.direction === 'horizontal' ? 'horizontal' : 'vertical', items: list(a.items).map(x => (x && typeof x === 'object' ? {title: text(x.title), markdown: text(x.markdown), status: stepStatus(x.status)} : {title: text(x), markdown: '', status: 'pending'}))}};
    case 'BarChart': case 'LineChart': {
      const labels = list(a.labels).map(text);
      const series = list(a.series).map((s, i) => (isCall(s) && s.$c === 'Series' ? {name: text(s.args[0]) || `Series ${i + 1}`, values: list(s.args[1]).map(x => num(x))}
        : s && typeof s === 'object' && !Array.isArray(s) ? {name: text(s.name) || `Series ${i + 1}`, values: list(s.values).map(x => num(x))}
        : Array.isArray(s) ? {name: `Series ${i + 1}`, values: s.map(x => num(x))} : null)).filter(Boolean);
      return {type: name, id, props: {labels, series, unit: text(a.unit), whole: name === 'BarChart' && a.whole === true}};
    }
    case 'Series': return {type: 'Series', id, props: {name: text(a.name), values: list(a.values).map(x => num(x))}};
    case 'Choice': {
      const options = list(a.options).map(o => (o && typeof o === 'object' && !Array.isArray(o) ? {label: text(o.label ?? o.value), value: text(o.value ?? o.label), description: text(o.description)} : {label: text(o), value: text(o), description: ''}));
      return field(ctx, {type: 'Choice', id, props: {name: fieldName(a.name, id), options, label: text(a.label), multiple: a.multiple === true}});
    }
    case 'Input': return field(ctx, {type: 'Input', id, props: {name: fieldName(a.name, id), label: text(a.label), placeholder: text(a.placeholder), multiline: a.multiline === true}});
    case 'DateInput': return field(ctx, {type: 'DateInput', id, props: {name: fieldName(a.name, id), label: text(a.label), time: a.time === true, value: text(a.value)}});
    case 'Slider': {
      const min = num(a.min, 0), max = Math.max(num(a.max, 100), min), step = num(a.step, 1) > 0 ? num(a.step, 1) : 1, value = Math.max(min, Math.min(max, num(a.value, min)));
      return field(ctx, {type: 'Slider', id, props: {name: fieldName(a.name, id), min, max, label: text(a.label), step, value, unit: text(a.unit)}});
    }
    case 'Button': {
      const g = ctx.group ?? {key: 'root', title: ''};
      ctx.buttons.push({id, group: g.key, label: text(a.label) || 'Button', value: a.value === undefined ? null : a.value});
      if (!ctx.groups.some(x => x.key === g.key)) ctx.groups.push({key: g.key, title: g.title});
      return {type: 'Button', id, props: {label: text(a.label) || 'Button', variant: ['primary', 'secondary', 'outline', 'destructive', 'ghost'].includes(a.variant) ? a.variant : 'secondary', value: a.value === undefined ? null : a.value, group: g.key}};
    }
  }
  return {type: 'Unknown', id, props: {name}};
}
const fieldName = (v, id) => text(v).trim() || `field${id}`;
function field(ctx, node) { ctx.fields.push(node); return node; }
export const STEP_STATUS = ['done', 'current', 'pending', 'error', 'skipped'];
function stepStatus(s) {
  const v = String(s ?? '').toLowerCase();
  if (['done', 'complete', 'completed', 'success'].includes(v)) return 'done';
  if (['current', 'active', 'running', 'in_progress'].includes(v)) return 'current';
  if (['error', 'failed', 'blocked'].includes(v)) return 'error';
  if (v === 'skipped') return 'skipped';
  return 'pending';
}

/**
 * Parse a program. Returns {ok: true, root, fields, groups, buttons} or {ok: false, error, line}. root is a node tree; fields are the Choice,
 * Input, DateInput and Slider nodes in order; groups are the decision groups (one per Card that holds a Button, or 'root').
 * redact: hide secrets in every value and in the error. The panel uses it for all that it shows or sends.
 */
export function parseOpenUI(source, {redact = false} = {}) {
  const src = String(source ?? '');
  try {
    if (!src.trim()) throw new ParseError('the program is empty');
    if (src.length > MAX_SOURCE) throw new ParseError('the program is larger than 200,000 characters');
    const {defs, order} = parseTokens(tokenize(src));
    const rootName = defs.has('root') ? 'root' : null;
    if (!rootName) throw new ParseError(`no root statement; start with root = Stack([...])${order.length ? ` (found ${order.slice(0, 3).join(', ')})` : ''}`);
    if (redact) maskNamed(defs);
    let value = resolve(defs.get('root').value, defs, ['root'], {n: 0});
    if (redact) value = mask(value);
    const ctx = {next: 0, group: null, fields: [], groups: [], buttons: []};
    const root = toNode(value, ctx);
    const names = new Set(), dup = ctx.fields.find(f => (names.has(f.props.name) ? true : (names.add(f.props.name), false)));
    if (dup) throw new ParseError(`the field name ${dup.props.name} is used twice`);
    return {ok: true, root, fields: ctx.fields, groups: ctx.groups, buttons: ctx.buttons, unknown: unknownNames(root)};
  } catch (e) {
    if (!(e instanceof ParseError)) return {ok: false, error: `could not read the program: ${redact ? redactText(e.message) : e.message}`, line: 0};
    return {ok: false, error: redact ? redactText(e.message) : e.message, line: e.line};
  }
}
function unknownNames(node, out = new Set()) {
  if (node.type === 'Unknown') out.add(node.props.name);
  for (const c of node.children ?? []) unknownNames(c, out);
  return [...out];
}

// ---------- values ----------
/** The starting value of every field, by name. */
export function initialValues(fields) {
  const v = {};
  for (const f of fields ?? []) {
    const p = f.props;
    v[p.name] = f.type === 'Choice' ? (p.multiple ? [] : '') : f.type === 'Slider' ? p.value : f.type === 'DateInput' ? p.value : '';
  }
  return v;
}
const shown = v => (Array.isArray(v) ? v.join(', ') : v === null || v === undefined ? '' : String(v));
/** Values worth sending: the fields that have a value. {name: value}. */
export function filledValues(values, fields) {
  const out = {};
  for (const f of fields ?? []) { const v = values?.[f.props.name]; if (shown(v).trim() !== '') out[f.props.name] = v; }
  return out;
}
/** "Size: Large; Notes: ship it": each filled field by its label (or name), in program order. */
export function valuesSummary(values, fields) {
  return (fields ?? []).filter(f => shown(values?.[f.props.name]).trim() !== '').map(f => `${f.props.label || f.props.name}: ${shown(values[f.props.name])}${f.type === 'Slider' && f.props.unit ? ' ' + f.props.unit : ''}`).join('; ');
}
const valueText = v => (v === null || v === undefined || v === '' ? '' : typeof v === 'string' ? v : JSON.stringify(v));
/** The chat message one Button sends: "[Label] value" and, on the next line, the block's values. */
export function buttonMessage(button, values, fields) {
  const head = `[${button.label}]${valueText(button.value) ? ' ' + valueText(button.value) : ''}`;
  const sum = valuesSummary(values, fields);
  return sum ? `${head}\n${sum}` : head;
}
/**
 * True when an operator message is the answer of one of the block's Buttons: a line is "[Label] value", or "Title: [Label] value" for a card
 * decision. A recorded transcript uses this so that a block that was answered before a reload does not take actions again.
 */
export function answeredBy(parsed, message) {
  if (!parsed?.ok || !message) return false;
  const lines = String(message).split('\n').map(l => l.trim());
  return (parsed.buttons ?? []).some(b => {
    const head = `[${b.label}]${valueText(b.value) ? ' ' + valueText(b.value) : ''}`;
    return lines.some(l => l === head || l.endsWith(': ' + head));
  });
}
/** Several decisions at once (one per card): one line per decision, then the values of every block. */
export function choicesMessage(choices, blocks) {
  const lines = choices.map(c => `${c.title ? c.title + ': ' : ''}[${c.label}]${valueText(c.value) ? ' ' + valueText(c.value) : ''}`);
  const sums = (blocks ?? []).map(b => valuesSummary(b.values, b.fields)).filter(Boolean);
  return [...lines, ...sums].join('\n');
}

// ---------- fenced blocks in a reply ----------
/**
 * Split Markdown into parts: {kind: 'md', text} and {kind: 'openui', source}. Only a closed ```openui-lang (or ~~~openui-lang) fence is a
 * block; a fence still streaming stays Markdown until it closes. openui-lang inside another code fence is left alone.
 */
export function splitOpenUI(markdown) {
  const lines = String(markdown ?? '').split('\n'), out = []; let md = [], i = 0;
  const flush = () => { if (md.length) { const t = md.join('\n'); if (t.trim()) out.push({kind: 'md', text: t}); md = []; } };
  while (i < lines.length) {
    const open = /^ {0,3}(`{3,}|~{3,})\s*([^\s`]*)[^`]*$/.exec(lines[i]);
    if (!open) { md.push(lines[i++]); continue; }
    const fence = open[1], info = open[2].toLowerCase();
    const close = new RegExp(`^ {0,3}${fence[0] === '`' ? '`' : '~'}{${fence.length},}\\s*$`);
    let j = i + 1; while (j < lines.length && !close.test(lines[j])) j++;
    if (info === 'openui-lang' && j < lines.length) { flush(); out.push({kind: 'openui', source: lines.slice(i + 1, j).join('\n')}); i = j + 1; continue; }
    // Any other fence (or an unclosed one) is Markdown, copied as it is.
    const end = Math.min(j, lines.length - 1); md.push(...lines.slice(i, end + 1)); i = end + 1;
  }
  flush();
  return out;
}

// ---------- corrections ----------
/** Start of the controller message that asks the agent to correct a block (crates/harness/src/openui.rs). */
export const CORRECTION_PREFIX = 'Interface block check: ';
/** Start of the controller row for a correction request that failed. The reply before it stays as it is. */
export const FAILED_PREFIX = 'Interface block correction failed: ';
/**
 * The replies that a correction request followed. Their failed blocks need only a short line; the reply after the last request keeps the
 * warning. items are transcript rows, or the parts of a live turn. Returns a Set of indices.
 */
export function askedReplies(items) {
  const out = new Set();
  let asked = false, failed = false;
  for (let i = (items?.length ?? 0) - 1; i >= 0; i--) {
    const item = items[i], role = item?.kind === 'text' ? 'assistant' : item?.role, text = String(item?.text ?? '');
    if (role === 'system' && text.startsWith(FAILED_PREFIX)) failed = true;
    else if (role === 'system' && text.startsWith(CORRECTION_PREFIX)) { asked = !failed; failed = false; }
    else if (role === 'assistant' && text.trim()) { if (asked) out.add(i); asked = false; }
    else if (['user', 'steer', 'queued'].includes(role)) asked = false;
  }
  return out;
}

// ---------- charts ----------
/** A round upper bound for a value axis: 1, 2, 2.5 or 5 times a power of ten. */
export function niceMax(v) {
  if (!(v > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(v)), m = v / p;
  return (m <= 1 ? 1 : m <= 2 ? 2 : m <= 2.5 ? 2.5 : m <= 5 ? 5 : 10) * p;
}
/**
 * The scale of a chart: {min, max, ticks}. Stacked bars (whole) scale to the largest total. Negative values extend the axis below 0.
 * Values that are not numbers are gaps.
 */
export function chartScale(series, {whole = false} = {}) {
  const ss = series ?? [], n = Math.max(0, ...ss.map(s => s.values.length));
  let hi = 0, lo = 0;
  for (let i = 0; i < n; i++) {
    if (whole) { let pos = 0, neg = 0; for (const s of ss) { const v = s.values[i]; if (v > 0) pos += v; else if (v < 0) neg += v; } hi = Math.max(hi, pos); lo = Math.min(lo, neg); }
    else for (const s of ss) { const v = s.values[i]; if (Number.isFinite(v)) { hi = Math.max(hi, v); lo = Math.min(lo, v); } }
  }
  const max = niceMax(hi), min = lo < 0 ? -niceMax(-lo) : 0;
  const ticks = []; const step = (max - min) / 4; for (let k = 0; k <= 4; k++) ticks.push(+(min + step * k).toPrecision(6));
  return {min, max, ticks};
}
/** A short number for an axis or a label: 1200 -> 1.2k. */
export function shortNumber(v) {
  if (!Number.isFinite(v)) return '';
  const a = Math.abs(v);
  if (a >= 1e9) return +(v / 1e9).toFixed(1) + 'G';
  if (a >= 1e6) return +(v / 1e6).toFixed(1) + 'M';
  if (a >= 1e4) return +(v / 1e3).toFixed(1) + 'k';
  return String(+v.toFixed(2));
}
