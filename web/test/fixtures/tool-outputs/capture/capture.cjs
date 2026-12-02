// Capture real tool outputs through a scratch controller's chat (M7.34). Run setup.sh first. Usage:
//   API=http://127.0.0.1:18096/api node capture.cjs [only-name ...]
// Each call is one POST /api/chat/stream turn: the scripted model calls the tool once, the controller runs it, and the stream's
// tool_call and tool_result frames are written to ../<file>.json together with the request that produced them.
const fs = require('fs'), path = require('path');
const API = process.env.API || 'http://127.0.0.1:18096/api', OUT = path.join(__dirname, '..'), CAP = process.env.CAP || '/arboretum/entropy-m734/cap';
const call = async (m, p, b) => { const r = await fetch(API + p, {method: m, headers: {'Content-Type': 'application/json'}, body: b === undefined ? undefined : JSON.stringify(b)}); const t = await r.text(); let j; try { j = JSON.parse(t); } catch { j = t; } if (!r.ok) throw new Error(`${m} ${p} ${r.status} ${t}`); return j; };
const PLAN = require('./plan.cjs');
async function setup() {
  const projects = await call('GET', '/projects'); let p = projects.find(x => x.name === 'capture');
  if (!p) { p = await call('POST', '/projects', {name: 'capture'}); await call('POST', `/projects/${p.id}/location`, {directory: `${CAP}/fs/demo`}); }
  const provs = await call('GET', '/providers'); let pv = provs.find(x => x.name === 'capture-mock');
  if (!pv) pv = await call('POST', '/providers', {name: 'capture-mock', kind: 'local', model: 'capture-1', endpoint: `http://127.0.0.1:${process.env.MOCK_PORT || 18097}/v1`, auth: {type: 'none'}, protocol: 'openai'});
  await call('PUT', '/permissions/orchestrator', {default: 'allow', rules: []});
  return {project: p.id, provider: pv.id, cap: CAP};
}
async function turn(ctx, spec) {
  const r = await fetch(API + '/chat/stream', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({project_id: ctx.project, provider_id: ctx.provider, input: `capture\nCALL ${JSON.stringify({name: spec.name, arguments: spec.arguments})}`})});
  const text = await r.text(); const frames = [];
  for (const block of text.split(/\n\n/)) { const ev = /^event: (.*)$/m.exec(block)?.[1]; const data = block.split('\n').filter(l => l.startsWith('data: ')).map(l => l.slice(6)).join('\n'); if (ev) { let d; try { d = JSON.parse(data); } catch { d = data; } frames.push({event: ev, data: d}); } }
  return frames;
}
(async () => {
  const ctx = await setup(); const only = process.argv.slice(2);
  for (const spec of PLAN(ctx)) {
    if (only.length && !only.includes(spec.file)) continue;
    if (spec.before) await spec.before(call, ctx, spec);
    if (spec.skip) continue;
    // A tool that waits for the operator (question, secret_request, render await=now) is answered through the interactions API while the turn runs.
    let stop = false; const answering = spec.answer ? (async () => { while (!stop) { const rows = await call('GET', `/interactions?project=${ctx.project}`); for (const r of rows) await spec.answer(call, r).catch(() => {}); await new Promise(r => setTimeout(r, 300)); } })() : null;
    const frames = await turn(ctx, spec); stop = true; await answering;
    const res = frames.find(f => f.event === 'tool_result')?.data, tc = frames.find(f => f.event === 'tool_call')?.data;
    const other = frames.filter(f => !['delta', 'thinking', 'context', 'instructions', 'done', 'tool_call', 'tool_result'].includes(f.event));
    const rec = {file: spec.file, name: spec.name, arguments: tc?.arguments ?? spec.arguments, output: res?.output ?? null, truncated: res?.truncated ?? null,
      source: 'captured', captured_with: `POST /api/chat/stream on a scratch controller (entropy-server built from this tree), scripted model calls ${spec.name}; web/test/fixtures/tool-outputs/capture/capture.cjs ${spec.file}`,
      note: spec.note ?? '', ...(other.length ? {other_events: other} : {})};
    fs.writeFileSync(path.join(OUT, `${spec.file}.json`), JSON.stringify(rec, null, 2) + '\n');
    console.log(spec.file, res ? JSON.stringify(res.output).slice(0, 140) : `NO RESULT ${JSON.stringify(frames.map(f => f.event))}`);
  }
})().catch(e => { console.error(e); process.exit(1); });
