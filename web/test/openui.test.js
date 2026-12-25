import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {parseOpenUI, askedReplies, SIGNATURES, COMPONENTS, initialValues, filledValues, valuesSummary, buttonMessage, choicesMessage, splitOpenUI, niceMax, chartScale, shortNumber, tone, badgeTone} from '../src/lib/openui.js';
import {streamTurn, applyEvent, finishTurn} from '../src/lib/chatstream.js';

// One program that uses every component, with nested references, comments and strings with escapes.
const ALL = String.raw`root = Stack([intro, row, tabs, more, chart, line, steps, form, actions, odd])
// a comment line
intro = Text("# Plan\nThe \"quoted\" word and a back\\slash.")
row = Row([Badge("ready", "success"), Stat("Tests", 42, "+3", "success"), Progress("Build", 3, 4)])
tabs = Tabs([Tab("Facts", [kv]), Tab("Rows", [table])])
kv = KeyValue([{label: "Owner", value: "ops"}, {label: "Size", value: 3}])
table = Table(["Name", "Count"], [["a", 1], ["b", 2]])
more = Details("More", [Callout("Careful **now**", "warning", "Note"), Card("Inner", ["plain string child"])])
chart = BarChart(["Mon", "Tue"], [Series("Runs", [3, 5]), Series("Fails", [1, null])], "runs", true)
line = LineChart(["a", "b", "c"], [Series("Latency", [10, 12.5, -1])], "ms")
steps = Steps([{title: "Read", status: "done"}, {title: "Edit", markdown: "now", status: "current"}, "Ship"], "horizontal")
form = Stack([Choice("size", ["S", {label: "Large", value: "L", description: "big"}], "Size"), Choice("tags", ["x", "y"], "Tags", true), Input("notes", "Notes", "type here", true), DateInput("when", "When", true, "2026-12-01T10:00"), Slider("pct", 0, 100, "Percent", 5, 20, "%")])
actions = Row([Button("Accept", "primary", "yes"), Button("Reject", "destructive")])
odd = Fancy(1, 2)`;

test('parse: every component, positional args, escapes, nested references and comments', () => {
  const r = parseOpenUI(ALL);
  assert.equal(r.ok, true, r.error);
  const types = new Set(); const walk = n => { types.add(n.type); (n.children ?? []).forEach(walk); }; walk(r.root);
  for (const c of COMPONENTS.filter(c => c !== 'Series')) assert.ok(types.has(c), `missing ${c}`);
  assert.ok(types.has('Unknown')); assert.deepEqual(r.unknown, ['Fancy']);
  const text = r.root.children[0];
  assert.equal(text.props.markdown, '# Plan\nThe "quoted" word and a back\\slash.');
  const [badge, stat, prog] = r.root.children[1].children;
  assert.deepEqual(badge.props, {label: 'ready', tone: 'success'});
  assert.deepEqual(stat.props, {label: 'Tests', value: '42', delta: '+3', tone: 'success'});
  assert.deepEqual(prog.props, {label: 'Build', value: 3, max: 4});
  const tabs = r.root.children[2]; assert.deepEqual(tabs.children.map(t => t.props.label), ['Facts', 'Rows']);
  assert.deepEqual(tabs.children[0].children[0].props.items, [{label: 'Owner', value: 'ops'}, {label: 'Size', value: '3'}]);
  assert.deepEqual(tabs.children[1].children[0].props, {columns: ['Name', 'Count'], rows: [['a', '1'], ['b', '2']]});
  const det = r.root.children[3]; assert.equal(det.type, 'Details'); assert.equal(det.children[0].props.tone, 'warning');
  assert.equal(det.children[1].children[0].type, 'Text', 'a bare string child is Text'); assert.equal(det.children[1].children[0].props.markdown, 'plain string child');
  const bar = r.root.children[4]; assert.deepEqual(bar.props.series, [{name: 'Runs', values: [3, 5]}, {name: 'Fails', values: [1, null]}]); assert.equal(bar.props.whole, true); assert.equal(bar.props.unit, 'runs');
  assert.equal(r.root.children[5].props.whole, false);
  const steps = r.root.children[6]; assert.equal(steps.props.direction, 'horizontal'); assert.deepEqual(steps.props.items.map(s => s.status), ['done', 'current', 'pending']); assert.equal(steps.props.items[2].title, 'Ship');
  assert.deepEqual(r.fields.map(f => `${f.type}:${f.props.name}`), ['Choice:size', 'Choice:tags', 'Input:notes', 'DateInput:when', 'Slider:pct']);
  assert.deepEqual(r.fields[0].props.options[1], {label: 'Large', value: 'L', description: 'big'});
  assert.equal(r.fields[2].props.multiline, true); assert.equal(r.fields[3].props.time, true);
  assert.deepEqual(r.fields[4].props, {name: 'pct', min: 0, max: 100, label: 'Percent', step: 5, value: 20, unit: '%'});
  const [acc, rej] = r.root.children[8].children; assert.deepEqual(acc.props, {label: 'Accept', variant: 'primary', value: 'yes', group: 'root'}); assert.equal(rej.props.variant, 'destructive'); assert.equal(rej.props.value, null);
  assert.equal(r.buttons.length, 2); assert.deepEqual(r.groups, [{key: 'root', title: ''}]);
});

test('parse: statements may span lines inside brackets; trailing commas; single-quoted strings; \\u escapes; numbers', () => {
  const r = parseOpenUI("root = Stack([\n  Text('it\\'s \\u00e9'),\n  Progress(\"p\", -2.5e1, 10),\n])\n");
  assert.equal(r.ok, true, r.error);
  assert.equal(r.root.children[0].props.markdown, "it's \u00e9");
  assert.equal(r.root.children[1].props.value, 0, 'progress is clamped to 0..max');
});

test('parse errors carry a line number and never throw', () => {
  const cases = {
    '': /empty/, 'x = Text("a")': /no root statement/, 'root = Stack([a])': /unknown name a/, 'root = Stack([a])\na = Stack([root])': /refers to itself/,
    'root = Text("open': /line 1: the string is not closed/, 'root = Stack([Text("a")': /expected/, 'root = Text("a")\nroot = Text("b")': /line 2: root is defined twice/,
    'root = Text(label: "a")': /named arguments are not supported/, 'root = Stack([]) extra': /expected the end of the line/, 'root = @': /unexpected character/,
    'root = Stack([Input("a"), Input("a")])': /field name a is used twice/
  };
  for (const [src, re] of Object.entries(cases)) { const r = parseOpenUI(src); assert.equal(r.ok, false, src); assert.match(r.error, re, src); }
  assert.equal(parseOpenUI('root = Stack([])\n\nx = @').line, 3);
  assert.equal(parseOpenUI(null).ok, false);
  // Exponential sharing is capped.
  let src = 'root = Stack([a0, a0])\n'; for (let i = 0; i < 30; i++) src += `a${i} = Stack([a${i + 1}, a${i + 1}])\n`; src += 'a30 = Text("x")';
  assert.match(parseOpenUI(src).error, /too large/);
});

test('signatures: exactly the agreed components with their positional names', () => {
  assert.deepEqual(SIGNATURES.Slider, ['name', 'min', 'max', 'label', 'step', 'value', 'unit']);
  assert.deepEqual(SIGNATURES.BarChart, ['labels', 'series', 'unit', 'whole']);
  assert.equal(COMPONENTS.length, 22);
  assert.equal(tone('bogus'), 'neutral'); assert.equal(badgeTone('success'), 'ok'); assert.equal(badgeTone('neutral'), 'unknown');
});

test('values: initial, filled and summarised in program order; Button and choices messages', () => {
  const r = parseOpenUI(ALL), v = initialValues(r.fields);
  assert.deepEqual(v, {size: '', tags: [], notes: '', when: '2026-12-01T10:00', pct: 20});
  v.size = 'L'; v.tags = ['x', 'y']; v.notes = '  ';
  assert.deepEqual(filledValues(v, r.fields), {size: 'L', tags: ['x', 'y'], when: '2026-12-01T10:00', pct: 20});
  assert.equal(valuesSummary(v, r.fields), 'Size: L; Tags: x, y; When: 2026-12-01T10:00; Percent: 20 %');
  assert.equal(buttonMessage({label: 'Accept', value: 'yes'}, v, r.fields), '[Accept] yes\nSize: L; Tags: x, y; When: 2026-12-01T10:00; Percent: 20 %');
  assert.equal(buttonMessage({label: 'Go', value: null}, {}, []), '[Go]');
  assert.equal(buttonMessage({label: 'Go', value: {n: 1}}, {}, []), '[Go] {"n":1}');
  assert.equal(choicesMessage([{title: 'Colour', label: 'Blue', value: 'b'}, {title: '', label: 'Fast', value: null}], [{values: {a: 'x'}, fields: [{type: 'Input', props: {name: 'a', label: 'A'}}]}]), 'Colour: [Blue] b\n[Fast]\nA: x');
});

test('decision groups: each Card with Buttons is one decision; buttons outside cards are root', () => {
  const r = parseOpenUI('root = Stack([Card("Colour", [Button("Red"), Button("Blue")]), Card("Speed", [Row([Button("Fast")])]), Card("Info", [Text("x")]), Button("Skip")])');
  assert.equal(r.ok, true);
  assert.deepEqual(r.groups.map(g => g.title), ['Colour', 'Speed', '']);
  const btns = []; const walk = n => { if (n.type === 'Button') btns.push(`${n.props.label}@${r.groups.find(g => g.key === n.props.group).title || 'root'}`); (n.children ?? []).forEach(walk); }; walk(r.root);
  assert.deepEqual(btns, ['Red@Colour', 'Blue@Colour', 'Fast@Speed', 'Skip@root']);
});

test('splitOpenUI: closed openui-lang fences become blocks; other fences and an open fence stay Markdown', () => {
  const md = 'Intro\n```openui-lang\nroot = Stack([])\n```\nMiddle\n```js\n```openui-lang\n```\n~~~openui-lang\nroot = Text("t")\n~~~\nEnd';
  const p = splitOpenUI(md);
  assert.deepEqual(p.map(x => x.kind), ['md', 'openui', 'md', 'openui', 'md']);
  assert.equal(p[1].source, 'root = Stack([])'); assert.equal(p[3].source, 'root = Text("t")');
  assert.match(p[2].text, /```js\n```openui-lang\n```/);
  const streaming = splitOpenUI('Hi\n```openui-lang\nroot = Stack([');
  assert.deepEqual(streaming.map(x => x.kind), ['md']); assert.match(streaming[0].text, /root = Stack/);
  assert.deepEqual(splitOpenUI('plain'), [{kind: 'md', text: 'plain'}]); assert.deepEqual(splitOpenUI(''), []);
});

test('chart scale: nice bounds, stacked totals, negatives and gaps', () => {
  assert.equal(niceMax(0), 1); assert.equal(niceMax(7), 10); assert.equal(niceMax(23), 25); assert.equal(niceMax(140), 200); assert.equal(niceMax(0.3), 0.5);
  assert.deepEqual(chartScale([{name: 'a', values: [3, 5]}, {name: 'b', values: [1, null]}]), {min: 0, max: 5, ticks: [0, 1.25, 2.5, 3.75, 5]});
  assert.equal(chartScale([{name: 'a', values: [3, 5]}, {name: 'b', values: [4, null]}], {whole: true}).max, 10);
  const neg = chartScale([{name: 'a', values: [-3, 8]}]); assert.equal(neg.min, -5); assert.equal(neg.max, 10);
  assert.deepEqual(chartScale([]), {min: 0, max: 1, ticks: [0, 0.25, 0.5, 0.75, 1]});
  assert.equal(shortNumber(12500), '12.5k'); assert.equal(shortNumber(2.5e6), '2.5M'); assert.equal(shortNumber(0.125), '0.13'); assert.equal(shortNumber(NaN), '');
});

const shared = JSON.parse(readFileSync(new URL('../../crates/harness/tests/fixtures/openui_programs.json', import.meta.url), 'utf8'));
const OWNER = shared.programs[0].program;
const drawn = (source) => { const r = parseOpenUI(source, {redact: true}); assert.equal(r.ok, true, r.error); return JSON.stringify(r.root); };

test('parse: agrees with the programs that the controller checks', () => {
  for (const c of shared.programs) {
    const r = parseOpenUI(c.program);
    if (c.error !== null) assert.deepEqual([r.ok, r.error, r.line], [false, c.error, c.line], c.name);
    else { assert.equal(r.ok, true, `${c.name}: ${r.error}`); assert.deepEqual(r.unknown, c.unsupported ? [c.unsupported] : [], c.name); }
  }
  for (const c of shared.replies) {
    const bad = splitOpenUI(c.reply).filter(p => p.kind === 'openui').map((p, i) => ({r: parseOpenUI(p.source), block: i + 1}))
      .filter(x => !x.r.ok || x.r.unknown.length).map(x => x.block);
    assert.deepEqual(bad, c.bad.map(b => b.block), c.name);
  }
});

test('redaction: statement names that look like secrets draw', () => {
  const out = drawn(OWNER);
  for (const text of ['Planned secret references', 'PVE1_API_TOKEN', 'pve2 read-only API authentication']) assert.ok(out.includes(text), text);
  drawn(shared.programs[1].program);
});

test('redaction: each shown value stays hidden', () => {
  const secret = 'hunter2zz';
  const token = 'ghp_abcdefghij1234567890';
  for (const source of [
    `root = Text("password: ${secret}")`,
    `root = Text("use ${token} now")`,
    `root = Text("\`\`\`\\napi_key = ${secret}\\n\`\`\`")`,
    `root = Table(["a"], [["token=${secret}"], [{a: "${token}"}]])`,
    `root = Table(["name", "token"], [{name: "x", token: "${secret}"}])`,
    `root = Text({token: "${secret}"})`,
    `root = KeyValue([{label: "password: ${secret}", value: "${token}"}])`,
    `root = Button("Go ${token}", "primary", {api_key: "${secret}"})`,
    `root = Stack([Input("n", "l", "secret = ${secret}"), DateInput("d", "l", false, "${token}"), Choice("c", [{label: "a", value: "${token}"}])])`,
    `password = "${secret}"\nroot = Stack([Text(password)])`,
    `token = ["${secret}"]\nroot = Stack(token)`,
    `root = Stack([Gauge("${token}")])`,
  ]) {
    const r = parseOpenUI(source, {redact: true});
    assert.equal(r.ok, true, `${source}: ${r.error}`);
    const shown = JSON.stringify([r.root, r.buttons, r.buttons.map(b => buttonMessage(b, {}, r.fields))]);
    assert.ok(!shown.includes(secret) && !shown.includes(token), `${source} -> ${shown}`);
  }
  const bad = parseOpenUI(`root = Stack([${token}])`, {redact: true});
  assert.equal(bad.ok, false); assert.ok(!bad.error.includes(token), bad.error);
});

test('each reply that a correction request followed is marked, also when no reply was right', () => {
  const wrong = {role: 'assistant', text: 'x'}, right = {role: 'assistant', text: 'y'};
  const ask = {role: 'system', text: 'Interface block check: block 1.'};
  assert.deepEqual([...askedReplies([wrong, ask, wrong])], [0]);
  assert.deepEqual([...askedReplies([wrong, ask, wrong, ask, wrong])].sort(), [0, 2]);
  assert.deepEqual([...askedReplies([wrong, ask])], [0]);
  assert.deepEqual([...askedReplies([wrong, {role: 'user', text: 'no'}, wrong])], []);
  assert.deepEqual([...askedReplies([wrong, {role: 'system', text: 'goal: ship'}, wrong])], []);
  // The live turn holds parts, not transcript rows.
  assert.deepEqual([...askedReplies([{kind: 'text', text: wrong.text}, {kind: 'guidance', ...ask}, {kind: 'text', text: right.text}])], [0]);
});

test('the live stream keeps the first reply when the controller asks for a correction', () => {
  const turn = streamTurn('hi', 0, 1);
  applyEvent(turn, 'delta', 'first');
  applyEvent(turn, 'delta', '\n\n');
  applyEvent(turn, 'correction', {text: 'Interface block check: block 1.'});
  applyEvent(turn, 'delta', 'second');
  finishTurn(turn, {text: 'second'});
  assert.deepEqual(turn.parts.map(p => [p.kind, p.role ?? '', p.text.trim()]), [['text', '', 'first'], ['guidance', 'system', 'Interface block check: block 1.'], ['text', '', 'second']]);
});

test('redaction: numbers and booleans draw, also under credential-like names', () => {
  for (const source of [
    'tokens = [1200, 3400]\nroot = BarChart(["a", "b"], [Series("t", tokens)])',
    'root = BarChart(["a", "b"], [{name: "t", values: [1200, 3400]}])\n',
    'root = Table(["input_tokens", "token_limit"], [{input_tokens: 1200, token_limit: 3400}])',
    'root = Stack([KeyValue([{label: "a", value: {input_tokens: 1200, secret: true, cookie: 3400}}])])',
  ]) {
    const out = drawn(source);
    assert.ok(out.includes('1200') && !out.includes('[redacted]'), `${source} -> ${out}`);
  }
});

test('redaction: a value in a text component under a credential-like name stays hidden', () => {
  for (const source of [
    'password = Text("hunter2")', 'api_key = Stat("Key", "abc123")', 'secret = Callout("hunter2")', 'token = Badge("abcdefghijkl")',
  ]) {
    const name = source.split(' ')[0];
    const out = drawn(`root = Stack([${name}])\n${source}`);
    assert.ok(!/hunter2|abc123|abcdefghijkl/.test(out), out);
  }
  const out = drawn('root = Stack([password, token, secret])\npassword = Text("Set the password in the vault")\ntoken = Stat("API tokens", "3 of 5")\nsecret = Card("PVE1_API_TOKEN", [Text("hunter22")])');
  for (const text of ['Set the password in the vault', 'API tokens', '3 of 5', 'PVE1_API_TOKEN', 'hunter22']) assert.ok(out.includes(text), `${text}: ${out}`);
});
