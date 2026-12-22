// Default: intercept all experiment operations. Real grants require an explicitly
// selected loopback scratch controller, two disposable sessions and ALLOW_WRITES=1.
const {suite, assert, blockWrites, BASE, Skip, ALLOW_WRITES} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');

const endpoint = '/api/projects/{project}/experiments';
const workspace = '[data-experiment-workspace]';
const loom = page => page.getByRole('region', {name: 'Loom analysis'});
const button = (scope, name) => scope.getByRole('button', {name, exact: true});
const combo = (scope, name) => scope.getByRole('combobox', {name, exact: true});
const cardUrl = (project, card, compare = false) => BASE + '?' + new URLSearchParams({
  view: 'board', project, card, tab: 'overview', ...(compare ? {experiment: card} : {})
});

async function choose(scope, name, query) {
  const input = combo(scope, name);
  await input.click();
  await input.fill(query);
  await input.press('Enter');
  assert.ok((await input.inputValue()).includes(query), `selection did not change: ${name}`);
}

async function shot(t, target, name) {
  await t.page.evaluate(() => document.fonts.ready);
  await target.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
  await t.shot(`experiments-${name}-${t.vpName}.png`);
}

async function kernelOnly(panel) {
  await button(panel, 'Correctness').click();
  await panel.getByText('Token evidence unavailable.', {exact: true}).waitFor();
  assert.equal(await panel.getByRole('table', {name: 'Top-k logits'}).count(), 0);
  assert.match(await panel.innerText(), /First divergence: Unavailable/);
}

function analysis(project, card, id) {
  const guard = {
    id: 'guard-2', kind: 'guard', workload: 'decode', shape: '1x64', evidence: 'guard.json',
    host: {baseline: {median_ns: 80}, candidate: {median_ns: 100}},
    device: {source:'measured',baseline_ns: 30, candidate_ns: 20}
  };
  const mismatch = {
    id: 'target-1', kind: 'target', workload: 'decode', shape: '1x64', evidence: 'target.json',
    host: {baseline: {median_ns: 120}, candidate: {median_ns: 90}},
    correctness: {bitwise: false, mismatches: 2},
    logits: {first_divergence: 0, tokens: [
      {step: 0, token: 'alpha', baseline: 0, candidate: -0.125, baseline_rank: 1, candidate_rank: 3}
    ]},
    telemetry: [{time_ns: 10, kind: 'measured', clock_mhz: 1742, utilization_pct:82},
      {time_ns: 20, kind:'estimated',clock_mhz:1705,utilization_pct:63}],
    isa: {source:'measured',baseline: 'v_add_f32', candidate: 'v_fma_f32'}
  };
  const sparse = {id: 'profile-3', kind: 'profile', workload: 'prefill', shape: '8x32'};
  return {project, card, id, replay_only: true, runs: [
    {id: 'run-a', baseline: 'origin', variant: 'first', revision: 'rev-a', qualifying: false,
      dispatches: [mismatch, guard, sparse]},
    {id: 'run-b', baseline: 'origin', variant: 'second', revision: 'rev-b',
      dispatches: [{...guard, id: 'other-4', evidence: 'other.json'}]}
  ]};
}

function scratch() {
  if (!ALLOW_WRITES || !process.env.EXPERIMENT_CARD) return null;
  const {BASE_URL, PROJECT_ID: project, EXPERIMENT_CARD: card,
    EXPERIMENT_OWNER_TOKEN: owner, EXPERIMENT_VIEWER_TOKEN: viewer} = process.env;
  const url = new URL(BASE);
  assert.ok(BASE_URL && url.hostname === '127.0.0.1' && url.port && !url.username && !url.password,
    'Set BASE_URL to an isolated 127.0.0.1 scratch controller with an explicit port');
  assert.ok(project && owner && viewer && owner !== viewer, 'Set PROJECT_ID and distinct scratch session tokens');
  return {project, card, owner, viewer};
}

const signIn = (ctx, value) => ctx.addCookies([{name: 'entropy_session', value, url: BASE, httpOnly: true, sameSite: 'Strict'}]);

async function fixture(t) {
  const {page} = t;
  const seed = scratch();
  const project = seed?.project ?? t.data.projectId;
  const card = seed?.card ?? t.data.cards[0]?.id;
  if (!project || !card) throw new Skip('needs a project with a card');
  if (seed) await signIn(t.ctx, seed.owner);
  const fake = controller(page, 'experiments');
  const principal = {id: 'fixture-owner', role: 'owner', name: 'fixture-owner'};
  await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal}));
  let enabled = false;
  const operations = [];
  await fake.route(`GET ${endpoint}`, r => json(r, {enabled, role: enabled ? 'owner' : null,
    can_enable: true, can_approve: enabled, can_edit: enabled}));
  await fake.route(`POST ${endpoint}`, (r, req) => {
    const body = req.postDataJSON();
    operations.push(body);
    if (body.op === 'enable') {
      enabled = body.enabled;
      return json(r, {enabled});
    }
    if (body.op === 'inspect') return json(r, {card, attempts: [], agents: [], speedup: 'not_run',
      experiment: {hypothesis: 'Check paired measurements', imports: ['replay-one'], variants: {}, comments: []}});
    if (body.op === 'analysis') return json(r, analysis(project, card, body.id));
    if (body.op === 'providers_view') return json(r, {providers: []});
    return json(r, {error: 'Unexpected experiment operation'}, 403);
  });
  await page.goto(cardUrl(project, card));
  const summary = page.locator('[data-experiment-card]');
  await summary.locator('summary').filter({hasText: /^Experiments$/}).click();
  assert.deepEqual(operations, [], 'no evidence reads before opt-in');
  await button(summary, 'Enable experiments').click();
  await page.locator('[data-experiment-open]').click();
  const panel = loom(page);
  await panel.getByText('Host: Faster · -25%', {exact: true}).waitFor();
  assert.deepEqual(operations[0], {op: 'enable', enabled: true, card});
  assert.ok(operations.some(o => o.op === 'analysis' && o.card === card && o.id === 'replay-one'));
  await panel.getByText('Bitwise: Mismatch', {exact: true}).waitFor();
  await button(panel, 'Correctness').press('Enter');
  await panel.getByText(/First divergence: 0/).waitFor();
  const tokens = panel.getByRole('table', {name: 'Top-k logits'});
  assert.ok(await tokens.locator('thead').evaluate(el => el.offsetHeight > 10), 'Keep mobile comparison headers visible');
  await panel.getByLabel('Top-k cutoff').selectOption({label: 'Top 1'});
  assert.deepEqual(await tokens.locator('tbody td').allTextContents(), ['0', 'alpha', 'Left', '0', '-0.125', '0.125', '1', '3', '2']);
  await shot(t, tokens, 'divergence');
  await button(panel, 'GPU timeline').click();
  await panel.getByRole('table', {name: 'GPU timeline'}).getByText('1742').waitFor();
  await panel.getByLabel('GPU metric').selectOption({label:'Clock MHz'});
  const sample=panel.getByRole('slider',{name:'GPU sample'});
  await sample.press('ArrowRight');
  assert.match(await sample.getAttribute('aria-valuetext'),/Elapsed: 10 ns · Clock MHz: 1705 · Source: estimated/);
  assert.match(await panel.locator('tr[aria-current=true]').innerText(),/1705/);
  await shot(t,sample,'timeline');
  await button(panel, 'Compiler & ISA').click();
  await panel.getByRole('table', {name: 'ISA line comparison'}).getByText('v_fma_f32').waitFor();
  await choose(panel, 'Dispatch', 'guard-2');
  await panel.getByText('ISA evidence unavailable.').waitFor();
  assert.doesNotMatch(await panel.innerText(), /v_fma_f32|target\.json/);
  await panel.getByText('Host: Guard regression · +25%', {exact: true}).waitFor();
  await button(panel, 'Timing').click();
  const latency = panel.getByRole('table', {name: 'Host latency'});
  assert.deepEqual(await latency.locator('tbody tr').first().locator('td').allTextContents(), ['80', '100']);
  await shot(t, latency, 'guard');
  await kernelOnly(panel);
  await button(panel, 'GPU timeline').click();
  await panel.getByText('GPU telemetry unavailable.').waitFor();
  await choose(panel, 'Workload / shape', 'prefill');
  await panel.getByText('Profile · nonqualifying', {exact: true}).waitFor();
  assert.match(await combo(panel, 'Dispatch').inputValue(), /profile-3/);
  await choose(panel, 'Run', 'run-b');
  assert.match(await combo(panel, 'Workload / shape').inputValue(), /decode/);
  assert.match(await combo(panel, 'Dispatch').inputValue(), /other-4/);
  await panel.getByText(/Dispatch evidence · other\.json/).waitFor();
  await kernelOnly(panel);
  await shot(t, panel, 'unavailable');
}

async function real(t) {
  const seed = scratch();
  if (!seed) throw new Skip('set EXPERIMENT_CARD and disposable scratch sessions');
  const {project, card, owner, viewer} = seed;
  const url = cardUrl(project, card, true);
  const api = `${BASE}api/projects/${encodeURIComponent(project)}/experiments`;
  const other = await t.browser.newContext({viewport: t.vp});
  const errors = [];
  try {
    await blockWrites(other, errors);
    await signIn(other, viewer);
    await signIn(t.ctx, owner);
    const reader = await other.newPage();
    reader.on('pageerror', e => errors.push(e.message));
    const state = await other.request.get(BASE + 'api/auth/state', {maxRedirects: 0});
    assert.equal(state.status(), 200);
    const {principal} = await state.json();
    assert.equal(principal?.role, 'viewer');
    const access = async role => {
      const response = await t.ctx.request.post(api, {data: {op: 'grant', principal: principal.id, role}, maxRedirects: 0});
      assert.equal(response.status(), 200, `scratch ${role}`);
    };
    const denied = reader.getByText('Experiments are disabled for this project.', {exact: true});
    await reader.goto(url);
    await denied.waitFor();
    assert.equal(await reader.locator(workspace).count(), 0);
    await t.page.goto(cardUrl(project, card));
    await t.page.locator('[data-experiment-open]').click();
    const editor = t.page.locator('[data-experiment-editor]');
    await button(editor, 'New variant').waitFor();
    const variant = combo(editor, 'Variant');
    const first = await variant.inputValue();
    await variant.click();
    const alternative = t.page.getByRole('listbox', {name: 'Variant', exact: true}).getByRole('option', {selected: false}).first();
    const next = (await alternative.innerText()).trim();
    await alternative.click();
    assert.notEqual(first, next);
    assert.equal(await variant.inputValue(), next);
    await button(editor, 'Edit patch').click();
    assert.equal(await editor.getByLabel('Variant name').inputValue(), next);
    assert.ok((await editor.getByLabel('Unified patch').inputValue()).trim());
    await shot(t, editor, 'editor');
    await button(editor, 'Cancel edit').click();
    await button(editor, 'New variant').click();
    assert.equal(await editor.getByLabel('Unified patch').inputValue(), '');
    await button(editor, 'Cancel edit').click();
    const replay = async page => {
      const source = combo(page, 'Attempt or import');
      if (!(await source.inputValue()).includes('Replay only')) await choose(page, 'Attempt or import', 'Replay only');
      await loom(page).getByText('Replay only', {exact: true}).waitFor();
      await choose(loom(page),'Run','confirm-02');
      await button(loom(page),'Timing').click();
      await loom(page).getByText('Timing distribution and paired ratios',{exact:true}).click();
      const paired=loom(page).getByRole('table',{name:'Paired trials'});
      const samples=await paired.locator('tbody tr').evaluateAll(rows=>rows.map(row=>[...row.querySelectorAll('td')].map(td=>Number(td.textContent))));
      assert.equal(samples.length,8);
      for (const [a,b,ratio] of samples) assert.ok(Math.abs(b/a-ratio)<1e-9, 'Each trial must use the original measured pair');
      if (page===t.page) await shot(t,paired,'real-trials');
      await kernelOnly(loom(page));
    };
    await replay(t.page);
    await shot(t, loom(t.page), 'kernel');
    await access('viewer');
    try {
      await reader.reload();
      await replay(reader);
      for (const name of ['Edit patch', 'New variant', 'Run revision']) assert.equal(await button(reader, name).count(), 0);
      if (process.env.EXPERIMENT_AGENT_FIXTURE === '1') {
        await button(t.page, 'Start agent').click();
        await button(t.page, 'Confirm start').click();
        await t.page.getByText('rowzero · completed', {exact:true}).first().waitFor({timeout:30000});
        for (const page of [t.page,reader]) {
          await button(page,'Preview publication').click();
          const preview=page.locator('[data-experiment-preview]');
          await preview.waitFor();
          const content=await preview.innerText();
          assert.match(content,/Publication preview · Eligible/);
          assert.match(content,/test\/loom/);
          assert.match(content,/draft_pr/);
          assert.match(content,/not_run/);
          assert.match(content,/rowzero/);
          assert.equal(await button(preview,'Finish search').count(),page===reader?0:1);
        }
        await shot(t,t.page.locator('[data-experiment-preview]'),'preview');
      }
    } finally {
      await access('revoke');
    }
    await denied.waitFor({timeout: 12000});
    assert.equal(await reader.locator(`${workspace}, [data-experiment-card]`).count(), 0);
    assert.ok(await loom(t.page).isVisible(), 'viewer revocation must not clear the owner session');
    assert.deepEqual(errors, []);
  } finally {
    await other.close();
  }
}

module.exports = suite('experiments', [
  {name: 'experiment opt-in, divergent logits, guard and synchronized evidence', viewports: ['desktop', 'mobile'], fn: fixture},
  {name: 'scratch owner and viewer: separate patches, kernel replay and revoked access', viewports: ['desktop'], writes: true, fn: real}
]);
