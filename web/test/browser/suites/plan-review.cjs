// Ultra-plan mode (card t_91ba88ec): the plan review surface and the card-graph preview.
// The read-only tests drive the real scratch controller (empty state) and mocked roles (route-hint
// gating plus plans with sections filled, a ghost graph, and the honest no-steps state). The WRITE
// tests run on the real controller: the full review loop (create + draft against a loopback swarm
// model, edit, stale-edit conflict, request revision naming a role, re-draft, reject, re-draft,
// approve) and the card-graph loop (preview, a stale-revision 409 that adopts the server copy,
// confirm-generate with provenance and the cards verified on the board).
const {suite, assert, BASE, getJson} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const http = require('node:http');

const MARKDOWN = '# Bridge rebuild plan\n\n## Steps\n- Inspect the deck\n- Replace the deck\n\n## Acceptance criteria\n- The deck carries the load rating\n';
const TITLE = 'Rebuild the bridge deck';
const CG_TITLE = 'Certify the bridge repair';
const iso = () => new Date().toISOString();

// A plan artifact shaped exactly like the controller's GET /api/projects/:id/plans rows.
const artifact = over => ({
  id: 'plan-fixture-1', project_id: 'prj-fixture', title: TITLE, source_prompt: 'Write a plan to rebuild the bridge deck.',
  markdown: MARKDOWN, revision: 'a1'.padEnd(64, '0'), state: 'ready_for_review',
  sections: {research_refs: ['https://example.invalid/deck-report'], stats: ['42 deck segments measured'], acceptance_criteria: ['The deck carries the load rating']},
  steps: [{id: 's1', title: 'Inspect the deck', description: 'Look for damage before replacing it.', deps: []}],
  provenance: [{card: 'card-fixture1', session: 'ses-fixture1', model: 'fixture:plan-model', outcome: 'completed', at: iso()}],
  review: null, cost_ceiling_usd: 0.5, spend: {known_usd: 0.01, priced_calls: 3, unpriced_calls: 0},
  created_at: iso(), updated_at: iso(), ...over
});

// The swarm merge contract (plans_swarm.rs): one JSON object with the deliverable and validated
// steps. s2 depends on s1; s3 depends on both, so the ghost graph has real edges.
const MERGE_PLAN = {
  markdown: MARKDOWN,
  research_refs: ['https://example.invalid/deck-report'],
  stats: ['42 deck segments measured'],
  acceptance_criteria: ['The deck carries the load rating'],
  steps: [
    {id: 's1', title: 'Inspect the deck', description: 'Look for damage before replacing it.', deps: []},
    {id: 's2', title: 'Replace the deck', description: 'Swap the damaged segments.', deps: ['s1']},
    {id: 's3', title: 'Certify the repair', description: 'Sign off the repaired deck.', deps: ['s1', 's2']}
  ]
};
// One deterministic answer per swarm role, matched on the role's system-prompt marker. The
// coordinating planner must get the merge JSON or the draft fails honestly.
const ROLE_REPLIES = [
  ['You are the coordinating planner', () => JSON.stringify(MERGE_PLAN)],
  ['You are the builder', () => '# Bridge rebuild plan\n\nA draft of the rebuild with steps, risks and acceptance criteria.\n'],
  ['You are the critic', () => 'The draft misses the winter load figures; the steps need owners.\n'],
  ['You are the acceptance writer', () => 'The deck carries the load rating.\n'],
  ['You are the researcher', () => 'https://example.invalid/deck-report\n']
];

// A loopback OpenAI-compatible model for the swarm draft. Every POST gets one deterministic
// answer; GETs (model discovery) get the same shape.
async function startModelServer() {
  let posts = 0;
  const server = http.createServer((req, res) => {
    let body = '';
    req.on('data', c => { body += c; });
    req.on('end', () => {
      if (req.method === 'POST') posts++; // the chat completion path; model discovery is a GET
      const hit = ROLE_REPLIES.find(([marker]) => body.includes(marker));
      const content = hit ? hit[1]() : 'Fixture answer.';
      res.setHeader('Content-Type', 'application/json');
      res.end(JSON.stringify({choices: [{message: {content}}], usage: {prompt_tokens: 1000, completion_tokens: 10}}));
    });
  });
  await new Promise(r => server.listen(0, '127.0.0.1', r));
  return {server, port: server.address().port, posts: () => posts};
}

// Pin every swarm role key (builder, critic, acceptance, researcher, planner) at the loopback
// provider, so a draft is deterministic even when another suite left a usable provider behind.
const ROLE_KEYS = ['builder', 'critic', 'acceptance', 'researcher', 'planner'];
async function pinRoles(api, port) {
  const pr = await fetch(BASE + 'api/providers', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({name: `plan-fixture-${Date.now()}`, kind: 'local', model: 'plan-model', endpoint: `http://127.0.0.1:${port}`, auth: {type: 'none'}, protocol: 'openai'})});
  if (!pr.ok) throw new Error('provider setup failed: ' + await pr.text());
  const providerId = (await pr.json()).id;
  for (const key of ROLE_KEYS) {
    const r = await api('POST', '/model-routes', {key, project_id: null, primary: {provider_id: providerId, model: 'plan-model'}, fallbacks: []});
    if (!r) throw new Error(`model route ${key} failed`);
  }
  return providerId;
}
async function unpinRoles(api, providerId) {
  for (const key of ROLE_KEYS) await fetch(BASE + `api/model-routes/${key}`, {method: 'DELETE'}).catch(() => {});
  if (providerId) await fetch(BASE + `api/providers/${providerId}`, {method: 'DELETE'}).catch(() => {});
}
// The api helper used by the WRITE tests: throws with the controller's text on any failure.
const writeApi = async (method, path, body) => {
  const r = await fetch(BASE + 'api' + path, {method, headers: {'Content-Type': 'application/json'}, body: body ? JSON.stringify(body) : undefined});
  const text = await r.text();
  if (!r.ok) throw new Error(`${method} ${path}: HTTP ${r.status} ${text}`);
  return text ? JSON.parse(text) : null;
};

// Wait until the open plan's state pill reads `text` (the controller decides; the test never guesses).
const waitState = async (t, text) => {
  await t.page.waitForFunction(tx => {
    const pill = document.querySelector('[data-plan-detail] .pill');
    return !!pill && pill.textContent.trim() === tx;
  }, text, {timeout: 30000});
};

const openPlanRow = async (t, title = TITLE) => {
  await t.page.getByRole('button', {name: new RegExp('^' + title)}).first().click();
  await t.page.locator('[data-plan-detail]').waitFor();
};

// 2.01: Work → Plans and Knowledge → Plans are two different workflows. Each list names who writes the plan, names the creation
// action for that workflow, and links to the other list. The link moves focus to the other list's heading.
const focusedId = t => t.page.evaluate(() => document.activeElement?.id ?? '');
async function twoPlanLists(t, {work = [], knowledge = []} = {}) {
  const fake = controller(t.page, 'plan-review');
  await fake.json('GET /api/projects/{project}/plans', work);
  await fake.json('GET /api/knowledge/plans', knowledge);
  for (const key of ['notes', 'todos', 'artifacts']) await fake.json(`GET /api/knowledge/${key}`, []);
}

module.exports = suite('plan-review', [
  ...[
    ['plans', 'Draft a plan with agents', '[data-plan-new]', 'Title', 'Source prompt'],
    ['board', 'New goal', '[data-goals] form', 'Goal title', 'Objective'],
    ['memory', 'New entry', 'form[aria-label="New memory entry"]', /^Title/, /^Memory/],
  ].map(([view, action, selector, first, second]) => ({
    name: `5.10 ${view}: keyboard reaches neutral requirements and required fields`,
    viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
      await t.open({view});
      await t.page.getByRole('button', {name: action, exact: true}).first().click();
      const form = t.page.locator(selector), reason = form.locator('[data-problem]');
      await reason.scrollIntoViewIfNeeded(); await t.shot(`requirements-${view}-${t.vpName}.png`);
      assert.equal(await reason.evaluate(el => el.classList.contains('bad-t')), false);
      const title = form.getByLabel(first, {exact: typeof first === 'string'});
      await title.focus(); await t.page.keyboard.press('Shift+Tab');
      assert.ok(await reason.evaluate(el => el === document.activeElement));
      await t.page.keyboard.press('Enter');
      assert.ok(await form.locator('details[open]').isVisible());
      await t.shot(`requirements-${view}-expanded-${t.vpName}.png`);
      await t.page.keyboard.press('Tab'); assert.ok(await title.evaluate(el => el === document.activeElement));
      await title.fill('Fixture'); await t.page.keyboard.press('Tab');
      assert.ok(await form.getByLabel(second, {exact: typeof second === 'string'}).evaluate(el => el === document.activeElement));
      assert.match(await reason.innerText(), /prompt|objective|body/i);
    }
  })),
  {name: '5.10 generated card opens and closes on the same review with its draft intact', viewports: ['desktop', 'mobile'], needs: ['cards'], fn: async t => {
    const card = t.data.cards[0];
    await twoPlanLists(t, {work: [artifact({id: 'other', title: 'Other plan'}), artifact({project_id: t.data.projectId, state: 'approved',
      generation: {cards: [card.id], revision: 'a1', at: iso()}})]});
    await t.open({view: 'plans'}); await openPlanRow(t);
    await t.page.getByRole('button', {name: 'Draft a plan with agents'}).click();
    const title = t.page.locator('[data-plan-new]').getByLabel('Title', {exact: true});
    await title.fill('Unfinished draft');
    const generated = t.page.locator('[data-plan-generated]');
    await generated.scrollIntoViewIfNeeded(); await t.shot(`generated-${t.vpName}.png`);
    const link = generated.getByRole('link', {name: card.title, exact: true});
    assert.equal(await link.count(), 1);
    const target = new URL(await link.getAttribute('href'), t.page.url());
    assert.equal(target.searchParams.get('project'), t.data.projectId); assert.equal(target.searchParams.get('card'), card.id);
    await generated.getByRole('button', {name: 'Open the board'}).focus(); await t.page.keyboard.press('Shift+Tab');
    assert.ok(await link.evaluate(el => el === document.activeElement)); await t.page.keyboard.press('Enter');
    await t.page.locator('#inspector').getByRole('heading', {name: card.title, exact: true}).waitFor();
    assert.ok(await t.page.locator('#inspector').evaluate(el => el.contains(document.activeElement)));
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await t.shot(`generated-inspector-${t.vpName}.png`);
    if (t.vpName === 'desktop') await t.page.locator('#inspector').getByRole('button', {name: 'Close inspector'}).press('Enter');
    else await t.page.keyboard.press('Escape');
    await t.page.locator('#inspector').waitFor({state: 'hidden'});
    assert.ok(await link.evaluate(el => el === document.activeElement));
    assert.equal(await title.inputValue(), 'Unfinished draft'); assert.equal(await t.page.locator('#plan-title').innerText(), TITLE);
  }},
  ...['plans', 'knowledge'].map(view => ({
    name: `2.02 ${view}: open plan 30 and return to the same row`, viewports: ['mobile', 'desktop'], needs: ['project'], fn: async t => {
      const rows = Array.from({length: 35}, (_, i) => ({id: `plan-${i}`, title: `Plan ${i + 1}`, project_id: t.data.projectId}));
      await twoPlanLists(t, {work: rows.map(artifact), knowledge: rows.map(row => ({...row, markdown: MARKDOWN,
        status: 'draft', revision: 'r1', created_at: iso(), updated_at: iso()}))});
      await t.open({view});
      if (view === 'knowledge') await t.page.getByRole('tab', {name: /^Plans/}).click();
      const row = t.page.locator('.rowbtn').filter({hasText: 'Plan 30'}).first();
      await row.focus();
      const before = (await row.boundingBox()).y;
      await row.press('Enter');
      await t.page.locator('#plan-title').waitFor();
      const back = t.page.getByRole('button', {name: 'Back to plans', exact: true});
      if (t.vpName === 'desktop') {
        assert.equal(await back.count(), 0);
        assert.ok(await row.evaluate(el => el === document.activeElement));
        return;
      }
      assert.equal(await focusedId(t), 'plan-title');
      const heading = await t.page.locator('#plan-title').boundingBox();
      assert.ok(heading.y > 0 && heading.y + heading.height < t.vp.height);
      await t.shot(`detail-${view}-30.png`);
      await back.press('Enter');
      assert.ok(await row.evaluate(el => el === document.activeElement));
      assert.ok(Math.abs((await row.boundingBox()).y - before) < 3);
    }
  })),
  {name: '2.01 empty plan lists: each names its workflow and creation action and links to the other list', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    await twoPlanLists(t);
    await t.open({view: 'plans'});
    const work = t.page.locator('[data-plan-list]');
    await work.getByRole('heading', {name: /^Agent-drafted plans/}).waitFor();
    const workEmpty = work.locator('[data-plans-empty]'); await workEmpty.waitFor();
    assert.match(await workEmpty.innerText(), /No agent-drafted plans/);
    assert.match(await workEmpty.innerText(), /planning agents write/i, 'the Work empty state must say that agents draft the plan');
    await work.getByRole('button', {name: 'Draft a plan with agents'}).click();
    const form = t.page.locator('[data-plan-new]');
    assert.ok(await form.getByRole('button', {name: 'Create and draft'}).isVisible());
    assert.match(await form.innerText(), /planner agent/);
    await work.getByRole('button', {name: 'Draft a plan with agents'}).click();
    await t.shot(`plans-2.01-work-empty-${t.vpName}.png`);

    await work.getByRole('button', {name: 'Open handwritten plans in Knowledge'}).click();
    const kn = t.page.locator('[data-kn-plans]');
    await kn.getByRole('heading', {name: /^Handwritten plans/}).waitFor();
    assert.match(t.page.url(), /view=knowledge/);
    await t.page.waitForFunction(() => document.activeElement?.id === 'pl-h');
    const knEmpty = kn.locator('.empty'); await knEmpty.waitFor();
    assert.match(await knEmpty.innerText(), /No handwritten plans/);
    assert.match(await knEmpty.innerText(), /no agent runs/i, 'the Knowledge empty state must say that no agent drafts it');
    await kn.getByRole('button', {name: 'Write a plan'}).click();
    assert.ok(await kn.getByRole('button', {name: 'Create plan', exact: true}).isVisible());
    assert.equal(await kn.getByRole('button', {name: 'Create and draft'}).count(), 0);
    assert.equal(await t.page.getByRole('button', {name: 'New plan', exact: true}).count(), 0, 'the ambiguous "New plan" name must not return');
    await kn.getByRole('button', {name: 'Write a plan'}).click();
    await t.shot(`plans-2.01-knowledge-empty-${t.vpName}.png`);

    await kn.getByRole('button', {name: 'Open agent-drafted plans in Work'}).click();
    await t.page.locator('[data-plan-list]').getByRole('heading', {name: /^Agent-drafted plans/}).waitFor();
    assert.match(t.page.url(), /view=plans/);
    await t.page.waitForFunction(() => document.activeElement?.id === 'pl-h');
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
  }},
  {name: '2.01 filled plan lists keep the cross-links, and the keyboard reaches them', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const P = t.data.projectId;
    await twoPlanLists(t, {work: [artifact({project_id: P})],
      knowledge: [{id: 'plan-kn-1', project_id: P, title: 'Handwritten rollout', markdown: '## Steps\n- [ ] Ship\n', status: 'draft', revision: 'r1', created_at: iso(), updated_at: iso()}]});
    await t.open({view: 'knowledge'});
    const kn = t.page.locator('[data-kn-plans]');
    await kn.getByRole('button', {name: /^Handwritten rollout/}).waitFor();
    assert.match(await kn.getByRole('heading', {name: /^Handwritten plans/}).innerText(), /1/);
    const toWork = kn.getByRole('button', {name: 'Open agent-drafted plans in Work'});
    await toWork.focus(); await t.page.keyboard.press('Enter');
    const work = t.page.locator('[data-plan-list]');
    await work.getByRole('button', {name: new RegExp('^' + TITLE)}).waitFor();
    await t.page.waitForFunction(() => document.activeElement?.id === 'pl-h');
    assert.equal(await focusedId(t), 'pl-h');
    const toKn = work.getByRole('button', {name: 'Open handwritten plans in Knowledge'});
    await toKn.focus(); await t.page.keyboard.press('Enter');
    await t.page.waitForFunction(() => document.activeElement?.id === 'pl-h' && !!document.querySelector('[data-kn-plans]'));
    await t.shot('plans-2.01-knowledge-filled-desktop.png');
  }},
  {name: '2.01 a cross-link asks before it leaves an unsaved plan draft; Cancel keeps the text and the view', viewports: ['desktop'], needs: ['project'], fn: async t => {
    await twoPlanLists(t);
    const seen = []; t.page.on('dialog', d => { seen.push(d.message()); d.dismiss(); });
    await t.open({view: 'plans'});
    const work = t.page.locator('[data-plan-list]');
    await work.getByRole('button', {name: 'Draft a plan with agents'}).click();
    const title = t.page.locator('[data-plan-new] input').first();
    await title.fill('unsaved-201');
    await work.getByRole('button', {name: 'Open handwritten plans in Knowledge'}).click(); await t.page.waitForTimeout(200);
    assert.equal(seen.length, 1, 'the cross-link did not ask'); assert.match(seen[0], /new plan/);
    assert.match(t.page.url(), /view=plans/); assert.equal(await title.inputValue(), 'unsaved-201');
  }},
  ...['create', 'draft'].map(stage => ({name: `scope guard: late plan ${stage} stays in the original project`, needs: ['multiproject'], fn: async t => {
    const page = t.page, fake = controller(page, 'plan-review'), gate = Promise.withResolvers();
    const next = t.data.projects.find(p => p.id !== t.data.projectId).id;
    const created = artifact({project_id: t.data.projectId, state: 'drafting'});
    let drafts = 0;
    await fake.route('GET /api/projects/{project}/plans', r => json(r, r.params.project === next ? [artifact({project_id: next, id: 'other', title: 'Next project'})] : []));
    await fake.route('POST /api/projects/{project}/plans', async r => {
      if (stage === 'create') await gate.promise;
      return json(r, created);
    });
    await fake.route('POST /api/plans/{id}/draft', async r => {
      drafts++; await gate.promise;
      return json(r, artifact({project_id: t.data.projectId}));
    });
    await t.open({view: 'plans'});
    await page.getByRole('button', {name: 'Draft a plan with agents'}).click();
    await page.locator('[data-plan-new] input').first().fill(TITLE);
    await page.locator('[data-plan-new] textarea').fill('Write the plan');
    const pending = page.waitForRequest(q => q.method() === 'POST' && q.url().endsWith(stage === 'create' ? '/plans' : '/draft'));
    await page.getByRole('button', {name: 'Create and draft'}).click(); await pending;
    if (stage === 'create') page.once('dialog', dialog => dialog.accept());
    await t.rail().locator(`[data-project="${next}"]`).click();
    await openPlanRow(t, 'Next project');
    gate.resolve();
    await page.locator('[data-plan-review] textarea:enabled').waitFor();
    assert.equal(await page.locator('[data-plan-list] .rowbtn').count(), 1);
    assert.match(await page.locator('[data-plan-detail]').innerText(), /Next project/);
    assert.equal(drafts, stage === 'create' ? 0 : 1);
  }})),
  {name: 'plans view with no project open: the NoProject panel shows and the rail does not repeat the Get started list', viewports: ['desktop'], fn: async t => {
    await t.open({view: 'plans', project: ''});
    await t.page.getByRole('heading', {name: 'No project open'}).waitFor();
    assert.equal(await t.page.locator('nav.rail [data-readiness="card"]').count(), 0, 'the rail repeats the Get started list the main panel already shows');
    await t.shot('plans-noproject-desktop.png');
  }},
  {name: 'plans view: the honest empty state or the loaded list, with no horizontal overflow at desktop and mobile', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const existing = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/plans`);
    await t.open({view: 'plans'});
    await t.page.locator('[data-plan-list]').waitFor();
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
    if (!existing.length) {
      await t.page.getByRole('heading', {name: 'No agent-drafted plans'}).waitFor();
      assert.match(await t.page.locator('[data-plan-list] .empty').innerText(), /Draft a plan with agents/);
      await t.shot(`plans-empty-${t.vpName}.png`);
    } else {
      assert.equal(await t.page.locator('[data-plan-list] .rowbtn').count(), existing.length, 'the list must show exactly the controller plans');
      await t.shot(`plans-list-${t.vpName}.png`);
    }
  }},
  {name: 'plans view for a Viewer: the plan renders with its sections, steps, spend and provenance, and every plan action is disabled with the route-hint reason', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'plan-review');
    await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'u-viewer', name: 'viewer', role: 'viewer'}}));
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [artifact()]));
    await t.open({view: 'plans'});
    await openPlanRow(t);
    const detail = t.page.locator('[data-plan-detail]');
    const review = t.page.locator('[data-plan-review]');
    const text = await detail.innerText();
    assert.match(text, /Ready for review/);
    assert.match(text, /https:\/\/example\.invalid\/deck-report/, 'research references');
    assert.match(text, /42 deck segments measured/, 'stats');
    assert.match(text, /Inspect the deck/, 'steps render read-only');
    assert.match(text, /\$0\.50 per draft run\./, 'the cost ceiling');
    assert.match(text, /\$0\.01 across 3 calls\./, 'the recorded spend');
    assert.match(await review.innerText(), /Completed/, 'the recorded draft run');
    assert.match(await review.innerText(), /Your decision is recorded against revision/, 'the decision form states what it records');
    for (const name of ['Approve', 'Reject', 'Request revision']) {
      assert.ok(await review.getByRole('button', {name, exact: true}).isDisabled(), `${name} must be disabled for a Viewer`);
    }
    assert.ok(await review.locator('textarea').isDisabled(), 'the reason field must be disabled for a Viewer');
    assert.ok(await review.locator('[data-role-need]').count() >= 1, 'no reason shown for the disabled actions');
    assert.ok(await detail.getByRole('button', {name: 'Edit markdown'}).isDisabled(), 'Edit must be disabled for a Viewer');
    await t.page.getByRole('button', {name: 'Draft a plan with agents'}).click();
    const create = t.page.locator('[data-plan-new]');
    assert.ok(await create.getByRole('button', {name: 'Create and draft'}).isDisabled(), 'create must be disabled for a Viewer');
    assert.ok(await create.locator('[data-role-need]').count() >= 1, 'no reason shown for the disabled create');
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
    await t.shot(`plans-viewer-${t.vpName}.png`);
  }},
  {name: 'card-graph for a Viewer: the ghost graph previews read-only and generation stays disabled with the route-hint reason', viewports: ['desktop', 'mobile'], needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'plan-review');
    const hints = require('../../../../target/entropy-contracts/controller-route-hints.json').roles.viewer.hints;
    await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'u-viewer', name: 'viewer', role: 'viewer'}, route_hints: hints}));
    const plan = artifact({state: 'approved', review: {action: 'approve', reviewer: 'operator', rationale: null, revision: 'a1'.padEnd(64, '0'), at: iso()},
      steps: [
        {id: 's1', title: 'Inspect the deck', description: 'Look for damage before replacing it.', deps: []},
        {id: 's2', title: 'Replace the deck', description: 'Swap the damaged segments.', deps: ['s1']}
      ]});
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [plan]));
    // The controller's preview payload for that plan: two proposed cards, one dependency edge.
    const graph = {
      plan_id: plan.id, project_id: 'prj-fixture', revision: plan.revision, state: 'approved',
      nodes: [
        {id: `plan-${plan.id}-s1`, step_id: 's1', title: 'Inspect the deck', body: 'Look for damage before replacing it.', priority: 0, status: 'draft'},
        {id: `plan-${plan.id}-s2`, step_id: 's2', title: 'Replace the deck', body: 'Swap the damaged segments.', priority: 0, status: 'draft'}
      ],
      edges: [{card: `plan-${plan.id}-s2`, depends_on: `plan-${plan.id}-s1`}]
    };
    await fake.route('GET /api/plans/{id}/card-graph', r => json(r, graph));
    await t.open({view: 'plans'});
    await openPlanRow(t);
    const detail = t.page.locator('[data-plan-detail]');
    // The preview is a read: a Viewer may run it.
    await detail.getByRole('button', {name: 'Preview card graph'}).click();
    const ghost = detail.locator('[data-cardgraph]');
    await ghost.waitFor();
    assert.equal(await ghost.locator('[data-node]').count(), 2, 'one ghost node per step');
    assert.equal(await ghost.locator('[data-edge]').count(), 1, 'one connector per step dependency');
    const sub = await ghost.locator('[data-node] .t-sub').first().textContent(); // SVG text: textContent, not innerText
    assert.equal((sub ?? '').trim(), 'proposed', 'ghost nodes never claim a real card status');
    const dash = await ghost.locator('[data-node] .nbox').first().evaluate(el => getComputedStyle(el).strokeDasharray);
    assert.match(dash, /^[3-9]/, 'ghost boxes are dashed: nothing is written yet');
    assert.match(await ghost.locator('.graph-box').getAttribute('aria-label') ?? '', /Proposed card graph/);
    // 2.05: proposed cards stay read-only: no button role, no tab stop, and the list names them without controls.
    assert.equal(await ghost.getByRole('button', {name: /Inspect the deck|Replace the deck/}).count(), 0, 'a proposed card is offered as a control');
    assert.equal(await ghost.locator('[data-node][tabindex="0"]').count(), 0, 'a proposed card is a tab stop');
    assert.match(await ghost.getByRole('list', {name: 'Dependencies'}).innerText(), /Replace the deck\s+waits for\s+Inspect the deck/);
    assert.match(await detail.innerText(), /None of these cards exists yet\./);
    const generate = detail.getByRole('button', {name: 'Confirm & generate'});
    assert.ok(await generate.isDisabled(), 'generation must be disabled for a Viewer');
    assert.ok(await detail.locator('[data-role-need="operator"]').count() >= 1, 'the route-hint reason must show for the disabled generation');
    const w = await t.page.evaluate(() => document.documentElement.scrollWidth);
    assert.ok(w <= t.vp.width, 'page overflows horizontally');
    await t.shot(`plans-cardgraph-viewer-${t.vpName}.png`);
  }},
  // allowResourceErrors: the test deliberately triggers the controller's 400, and the browser
  // logs every failed resource load as a console error.
  {name: 'card-graph for a refused preview: a 400 shows the controller reason and nothing renders as a graph', viewports: ['desktop'], needs: ['project'], allowResourceErrors: true, fn: async t => {
    const fake = controller(t.page, 'plan-review');
    const plan = artifact({state: 'ready_for_review',
      steps: [
        {id: 's1', title: 'Inspect the deck', description: 'Look for damage before replacing it.', deps: ['s2']},
        {id: 's2', title: 'Replace the deck', description: 'Swap the damaged segments.', deps: ['s1']}
      ]});
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [plan]));
    // The controller refuses a cyclic step graph with its reason (400), in preview and in generation.
    await fake.route('GET /api/plans/{id}/card-graph', r => json(r, {error: 'The plan steps form a dependency cycle: s1, s2.'}, 400));
    await t.open({view: 'plans'});
    await openPlanRow(t);
    const detail = t.page.locator('[data-plan-detail]');
    await detail.getByRole('button', {name: 'Preview card graph'}).click();
    const err = detail.locator('[data-cardgraph-error]');
    await err.waitFor();
    assert.match(await err.innerText(), /The plan steps form a dependency cycle: s1, s2\./);
    assert.equal(await detail.locator('[data-cardgraph]').count(), 0, 'a refused preview renders no graph');
    assert.ok(await detail.getByRole('button', {name: 'Preview card graph'}).isVisible(), 'the operator may preview again');
    await t.shot('plans-cardgraph-cycle-400-desktop.png');
  }},
  {name: 'card-graph honest states: a non-approved plan says generation unlocks at approval, and a plan without steps says generation would write nothing', viewports: ['desktop'], needs: ['project'], fn: async t => {
    const fake = controller(t.page, 'plan-review');
    const pending = artifact({state: 'ready_for_review'});
    const stepless = artifact({id: 'plan-fixture-2', title: 'Empty deck plan', state: 'approved', review: {action: 'approve', reviewer: 'operator', rationale: null, revision: 'a1'.padEnd(64, '0'), at: iso()}, steps: []});
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [pending, stepless]));
    await t.open({view: 'plans'});
    await openPlanRow(t, pending.title);
    const detail = t.page.locator('[data-plan-detail]');
    assert.ok(await detail.getByRole('button', {name: 'Preview card graph'}).isVisible(), 'the preview is a read and stays available');
    assert.equal(await detail.getByRole('button', {name: 'Confirm & generate'}).count(), 0, 'no generation control before approval');
    assert.match(await detail.innerText(), /Card generation unlocks when the plan is approved\./);
    await t.shot('plans-cardgraph-not-approved-desktop.png');
    await openPlanRow(t, stepless.title);
    assert.match(await detail.innerText(), /This plan records no steps, so generating cards would write nothing\./);
    assert.equal(await detail.locator('[data-cardgraph]').count(), 0, 'no graph for a plan without steps');
    assert.equal(await detail.getByRole('button', {name: 'Preview card graph'}).count(), 0, 'nothing to preview');
    await t.shot('plans-cardgraph-no-steps-desktop.png');
  }},
  {name: 'a plan conflict keeps the editor open with the typed text beside the newer version, and the operator chooses', viewports: ['desktop', 'mobile'], needs: ['project'], allowResourceErrors: true, noWaitRows: true, fn: async t => {
    const fake = controller(t.page, 'plan-review'), posts = [], asked = []; let plan = artifact(), n = 1, readFails = false;
    const newer = over => { plan = {...plan, revision: String(++n).padEnd(64, '0'), ...over}; };
    await fake.route('GET /api/projects/{project}/plans', r => json(r, [plan]));
    await fake.route('GET /api/plans/{id}', r => (readFails ? json(r, {error: 'busy'}, 503) : json(r, plan)));
    await fake.route('POST /api/plans/{id}/edit', r => {
      const body = r.request().postDataJSON(); posts.push(body);
      if (body.revision !== plan.revision) return json(r, {error: 'the plan revision changed'}, 409);
      newer({markdown: body.markdown}); return json(r, plan);
    });
    let mode = 'dismiss'; t.page.on('dialog', d => { asked.push(d.message()); return d[mode](); });
    await t.open({view: 'plans'}); await openPlanRow(t);
    const detail = t.page.locator('[data-plan-detail]'), form = t.page.locator('[data-plan-edit]'), box = form.locator('textarea'), save = form.getByRole('button', {name: 'Save plan'}), note = form.locator('[data-plan-conflict]');
    const edit = async () => detail.getByRole('button', {name: 'Edit markdown'}).click();
    await edit(); await form.getByRole('button', {name: 'Cancel edit'}).click(); assert.equal(await form.count(), 0); assert.deepEqual(asked, [], 'an unchanged edit asked');
    await edit(); await box.fill('# My text\n\nTyped for minutes.'); await form.getByRole('button', {name: 'Cancel edit'}).click(); assert.equal(asked.length, 1, 'Cancel edit did not ask'); assert.match(await box.inputValue(), /Typed for minutes/);
    const old = plan.revision; newer({markdown: '# Newer plan\n\nServer side change marker.\n'});
    await save.click(); await note.waitFor(); assert.match(await box.inputValue(), /Typed for minutes/, 'the conflict dropped the typed text');
    assert.match(await form.locator('[data-plan-newer]').innerText(), /Server side change marker/); assert.equal(posts.at(-1).revision, old);
    assert.ok(await note.evaluate(e => e === document.activeElement), 'focus did not move to the conflict');
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways overflow');
    await note.evaluate(e => e.scrollIntoView({block: 'start', behavior: 'instant'})); await t.page.evaluate(() => scrollBy(0, -140)); await t.shot(`plans-conflict-${t.vpName}.png`);
    await form.locator('[data-plan-newer]').evaluate(e => e.scrollIntoView({block: 'center', behavior: 'instant'})); await t.shot(`plans-conflict-newer-${t.vpName}.png`);
    await form.getByRole('button', {name: 'Use the newer version'}).click(); assert.equal(asked.length, 2); assert.match(await box.inputValue(), /Typed for minutes/);
    await save.click(); await form.waitFor({state: 'detached'}); assert.equal(posts.length, 2); assert.equal(plan.markdown, '# My text\n\nTyped for minutes.');
    // The newer copy cannot be read: the text stays, and the next save tries again.
    await edit(); await box.fill('Second text'); newer({markdown: 'Third version'}); readFails = true; await save.click(); await t.page.locator('[data-plan-error]').waitFor(); assert.equal(await box.inputValue(), 'Second text');
    readFails = false; await save.click(); await note.waitFor(); assert.equal(await box.inputValue(), 'Second text');
    mode = 'accept'; await form.getByRole('button', {name: 'Use the newer version'}).click(); await detail.getByText('Third version').waitFor(); assert.equal(await form.count(), 0);
    // A plan that cannot be edited any more: the text stays readable and Save is off.
    mode = 'dismiss'; await edit(); await box.fill('Too late'); newer({state: 'approved', markdown: 'Approved version'}); await save.click(); await t.page.locator('[data-plan-error]').waitFor();
    assert.equal(await box.inputValue(), 'Too late'); assert.ok(await save.isDisabled()); assert.match(await form.innerText(), /An approved plan is final/); await t.shot(`plans-conflict-final-${t.vpName}.png`);
  }},
  {name: 'WRITE plans on the real controller: create and draft against the loopback swarm, edit, a stale-revision conflict keeps the text and shows the server copy, request revision, re-draft, reject, re-draft and approve, with every decision recorded', writes: true, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const model = await startModelServer();
    let providerId = '';
    try {
      providerId = await pinRoles(writeApi, model.port);
      await t.open({view: 'plans'});
      // 1. Create and draft through the UI. The draft is one swarm launch on the controller:
      // builder, three review roles, then the coordinating planner merge.
      await t.page.getByRole('button', {name: 'Draft a plan with agents'}).click();
      const form = t.page.locator('[data-plan-new]');
      await form.getByRole('textbox', {name: 'Title'}).fill(TITLE);
      await form.getByRole('textbox', {name: 'Source prompt'}).fill('Write a plan to rebuild the bridge deck before winter.');
      await form.getByRole('button', {name: 'Create and draft'}).click();
      const detail = t.page.locator('[data-plan-detail]');
      await detail.waitFor();
      await t.page.getByText('Bridge rebuild plan').first().waitFor({timeout: 60000});
      await waitState(t, 'Ready for review');
      assert.ok(model.posts() >= 5, 'the swarm never called the model: ' + model.posts());
      const text = await detail.innerText();
      assert.match(text, /No cost ceiling set\./, 'the plan was created without a ceiling');
      assert.match(text, /At least \$0\.00; 5 calls unpriced/, 'the unpriced draft spend is stated honestly (five role runs)');
      await t.shot('plans-drafted-desktop.png');

      // 2. A successful edit carries the current revision and moves the plan on.
      await detail.getByRole('button', {name: 'Edit markdown'}).click();
      const editForm = t.page.locator('[data-plan-edit]');
      await editForm.waitFor();
      const mdBox = editForm.locator('textarea');
      await mdBox.fill((await mdBox.inputValue()) + '\n## Notes\n- Operator edit marker\n');
      await editForm.getByRole('button', {name: 'Save plan'}).click();
      await t.page.getByText('Operator edit marker').first().waitFor({timeout: 20000});
      assert.equal(await editForm.count(), 0, 'the edit form closes after a save');

      // 3. A stale save loses the revision race: another writer moves the plan on first.
      await detail.getByRole('button', {name: 'Edit markdown'}).click();
      await editForm.waitFor();
      await mdBox.fill((await mdBox.inputValue()) + '\n- Local edit that must lose\n');
      const rows = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/plans`);
      const mine = rows.find(p => p.title === TITLE);
      if (!mine) throw new Error('the created plan is not in the controller list');
      await writeApi('POST', `/plans/${mine.id}/edit`, {markdown: mine.markdown + '\n## Server note\n- server side change marker\n', revision: mine.revision});
      await editForm.getByRole('button', {name: 'Save plan'}).click();
      await t.page.locator('[data-plan-error]').waitFor({timeout: 20000});
      assert.match(await t.page.locator('[data-plan-error]').innerText(), /changed while you edited it[\s\S]*server copy is shown/);
      assert.match(await mdBox.inputValue(), /Local edit that must lose/, 'a conflict must keep the typed text');
      await editForm.locator('[data-plan-newer]').getByText('server side change marker').first().waitFor({timeout: 20000});
      await t.shot('plans-conflict-desktop.png');
      t.page.once('dialog', d => d.accept());
      await editForm.getByRole('button', {name: 'Use the newer version'}).click();
      await t.page.getByText('server side change marker').first().waitFor();
      assert.equal(await t.page.getByText('Local edit that must lose').count(), 0, 'the discarded edit must not show');

      // 4. Request revision needs a recorded reason; the feedback must name the role to re-run,
      // because drafting from revision_requested is revision mode.
      const review = t.page.locator('[data-plan-review]');
      await review.locator('textarea').fill('The critic missed the winter load figures; re-check the deck report.');
      await review.getByRole('button', {name: 'Request revision'}).click();
      await waitState(t, 'Revision requested');
      assert.match(await review.innerText(), /Request revision[\s\S]*by operator[\s\S]*winter load figures/);
      assert.match(await review.innerText(), /the plan changed after this review|Reviewed revision/);
      await t.shot('plans-revision-requested-desktop.png');

      // 5. Re-draft (the named critic runs again with the recorded feedback), then reject with a reason.
      await detail.getByRole('button', {name: 'Draft again'}).click();
      await waitState(t, 'Ready for review');
      await review.locator('textarea').fill('Scope is wrong: the bridge must stay open during the work.');
      await review.getByRole('button', {name: 'Reject'}).click();
      await review.getByRole('button', {name: 'Confirm rejection'}).click();
      await waitState(t, 'Rejected');
      assert.match(await review.innerText(), /Reject[\s\S]*by operator[\s\S]*bridge must stay open/);
      await t.shot('plans-rejected-desktop.png');

      // 6. Re-draft and approve: the terminal state. Provenance records every role run:
      // 5 (initial) + 2 (critic + merge revision) + 5 (final full draft).
      await detail.getByRole('button', {name: 'Draft again'}).click();
      await waitState(t, 'Ready for review');
      await review.getByRole('button', {name: 'Approve'}).click();
      await waitState(t, 'Approved');
      assert.match(await review.innerText(), /Approve[\s\S]*by operator/);
      assert.equal(await review.locator('ul.plain li').count(), 12, 'every role run must be recorded');
      const editBtn = detail.getByRole('button', {name: 'Edit markdown'});
      assert.ok(await editBtn.isDisabled(), 'an approved plan cannot be edited');
      assert.match(await t.page.locator('#plan-lock').innerText(), /final/i);
      await t.shot('plans-approved-desktop.png');
    } finally {
      model.server.close();
      await unpinRoles(writeApi, providerId);
    }
  }},
  {name: 'WRITE card-graph on the real controller: preview the ghost graph, a stale preview is refused with a 409 and adopts the server copy, confirm-generate writes the previewed tree with provenance', writes: true, needs: ['project'], allowResourceErrors: true, fn: async t => {
    const model = await startModelServer();
    let providerId = '';
    try {
      providerId = await pinRoles(writeApi, model.port);
      await t.open({view: 'plans'});
      await t.page.getByRole('button', {name: 'Draft a plan with agents'}).click();
      const form = t.page.locator('[data-plan-new]');
      await form.getByRole('textbox', {name: 'Title'}).fill(CG_TITLE);
      await form.getByRole('textbox', {name: 'Source prompt'}).fill('Write a plan to certify the bridge repair.');
      await form.getByRole('button', {name: 'Create and draft'}).click();
      const detail = t.page.locator('[data-plan-detail]');
      await detail.waitFor();
      await t.page.getByText('Bridge rebuild plan').first().waitFor({timeout: 60000});
      await waitState(t, 'Ready for review');
      await t.shot('plans-cardgraph-drafted-desktop.png');

      // 1. Preview before approval: the ghost graph reads, the plan is not approved yet.
      await detail.getByRole('button', {name: 'Preview card graph'}).click();
      const ghost = detail.locator('[data-cardgraph]');
      await ghost.waitFor();
      assert.equal(await ghost.locator('[data-node]').count(), 3, 'one ghost node per step');
      assert.equal(await ghost.locator('[data-edge]').count(), 3, 'one connector per step dependency');
      assert.match(await detail.innerText(), /Card generation unlocks when the plan is approved\./);
      await t.shot('plans-cardgraph-ghost-desktop.png');

      // 2. Move the plan under the open preview: an edit through the API takes the revision on.
      const rows = await getJson(`${BASE}api/projects/${encodeURIComponent(t.data.projectId)}/plans`);
      const mine = rows.find(p => p.title === CG_TITLE);
      if (!mine) throw new Error('the created plan is not in the controller list');
      await writeApi('POST', `/plans/${mine.id}/edit`, {markdown: mine.markdown + '\n## Server note\n- server side change marker\n', revision: mine.revision});
      // The 5s list poll adopts the server copy; the preview must admit it is stale.
      await detail.locator('[data-cardgraph-stale]').waitFor({timeout: 30000});
      assert.match(await detail.locator('[data-cardgraph-stale]').innerText(), /preview again first/);

      // 3. Approve at the new revision, then generate with the stale preview: the controller
      // refuses with a 409, the panel adopts the server copy and says why.
      const review = t.page.locator('[data-plan-review]');
      await review.getByRole('button', {name: 'Approve'}).click();
      await waitState(t, 'Approved');
      await detail.getByRole('button', {name: 'Confirm & generate'}).click();
      await t.page.locator('[data-plan-error]').waitFor({timeout: 20000});
      assert.match(await t.page.locator('[data-plan-error]').innerText(), /refused generation[\s\S]*preview the card graph again/);
      assert.equal(await detail.locator('[data-cardgraph]').count(), 0, 'the stale preview is gone');
      assert.equal(await detail.locator('[data-plan-generated]').count(), 0, 'nothing was generated');
      await t.shot('plans-cardgraph-stale-409-desktop.png');

      // 4. Preview again (now at the current revision) and generate for real.
      await detail.getByRole('button', {name: 'Preview card graph'}).click();
      await ghost.waitFor();
      assert.equal(await detail.locator('[data-cardgraph-stale]').count(), 0, 'the fresh preview is not stale');
      await detail.getByRole('button', {name: 'Confirm & generate'}).click();
      const generated = detail.locator('[data-plan-generated]');
      await generated.waitFor({timeout: 20000});
      const gtext = await generated.innerText();
      assert.match(gtext, /Generated\. 3 cards from reviewed revision/);
      assert.match(gtext, /Generating again changes nothing/);
      assert.ok(await generated.getByRole('button', {name: 'Open the board'}).isVisible(), 'the provenance links to the board');

      // 5. The controller wrote exactly the previewed tree: three draft cards with the step
      // dependencies, and nothing else carrying a plan- id.
      const board = await getJson(`${BASE}api/board?project=${encodeURIComponent(t.data.projectId)}`);
      const cards = board.cards ?? [];
      const expected = MERGE_PLAN.steps.map(s => `plan-${mine.id}-${s.id}`);
      const byId = new Map(cards.map(c => [c.id, c]));
      for (const s of MERGE_PLAN.steps) {
        const id = `plan-${mine.id}-${s.id}`;
        const card = byId.get(id);
        assert.ok(card, `the generated card ${id} is missing from the board`);
        assert.equal(card.title, s.title);
        assert.equal(card.status, 'draft', 'generated cards land as drafts');
        const deps = (card.dependencies ?? []).slice().sort();
        const want = s.deps.map(d => `plan-${mine.id}-${d}`).sort();
        assert.deepEqual(deps, want, 'card dependencies mirror the step dependencies');
      }
      assert.equal(cards.filter(c => String(c.id).startsWith('plan-')).length, 3, 'no card beyond the previewed tree');
      // The provenance names exactly those ids.
      const targets = await generated.getByRole('link').evaluateAll(links => links.map(link => new URL(link.href).searchParams.get('card')));
      assert.deepEqual(targets.sort(), expected.sort());
      await t.shot('plans-cardgraph-generated-desktop.png');
    } finally {
      model.server.close();
      await unpinRoles(writeApi, providerId);
    }
  }}
]);
