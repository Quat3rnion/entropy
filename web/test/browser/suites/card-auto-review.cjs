const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json} = require('./_shared.cjs');
const H = require('./orchestrator.cjs').helpers;

const revision = '0123456789abcdef0123456789abcdef01234567';
const claim = {attempt_id: 'attempt-2', candidate_revision: revision, reviewer_profile: 'prof-audit', reviewer_session: 'ses-review-2'};
const event = (kind, detail) => ({kind: `auto_review.${kind}`, detail: JSON.stringify(detail)});
const approval = {decision: 'approve', rationale: 'The candidate passes the required checks.', findings: []};
const finished = (result, verdict, extra = {}) => event('finished', {...claim, result, verdict, reason: 'Recorded outcome.', ...extra});

async function open(t, rows, run = null, checks = {}) {
  const fake = controller(t.page, 'card-auto-review');
  const card = {...t.data.cards[0], title: 'Check the release candidate', status: 'review'};
  await fake.json('GET /api/board', {cards: [card], decisions: []});
  await fake.json('GET /api/projects/{project}/cards', [card]);
  await fake.json('GET /api/cards/{card}', card);
  const review = {attempt_id: 'attempt-2', attempts: [{id: 'attempt-1', number: 1}, {id: 'attempt-2', number: 2}],
    history: [], comments: [], checks: {regression: 'passed', base: 'passed', ...checks}, patch: '', publish_policy: 'patch_only'};
  if (run) {
    review.checks.candidate_revision = revision;
    review.publish_policy = 'auto_merge';
    run.review = review;
    await fake.route('GET /api/auth/state', r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'rae', name: 'Rae', role: run.role ?? 'operator'}}));
    await fake.json('GET /api/projects/{project}/settings', {project_id: card.project_id, publish_policy: review.publish_policy,
      enforced_by: 'controller', auto_triage: false, auto_review_profile: run.unconfigured ? null : claim.reviewer_profile});
    await fake.route('POST /api/cards/{card}/review/run', r => {
      run.calls.push(r.request().postDataJSON());
      return run.respond(r);
    });
  }
  await fake.json('GET /api/cards/{card}/review/comments', review);
  await fake.route('GET /api/cards/{card}/events', r => rows === null ? json(r, {error: 'Unavailable'}, 503)
    : json(r, rows.map((row, i) => ({seq: i + 1, at: card.created_at, card_id: card.id, ...row}))));
  await t.open(); await t.openDrawer(card.title);
  await t.page.getByRole('tab', {name: 'Execution'}).press('Enter');
  await t.page.getByRole('tab', {name: 'Workflow'}).press('Enter');
  return t.page.getByRole('region', {name: 'Adversarial review records'});
}

module.exports = suite('card-auto-review', [
  {name: 'Retry review confirms a new request, renews consent and retains each session', needs: ['cards'], viewports: ['desktop','mobile'], allowResourceErrors: true, fn: async t => {
    const reason = 'The reviewer did not return a valid verdict.';
    const rows = [event('claimed', claim), finished('needs_operator', null, {reason})];
    const next = {...claim, reviewer_session: 'ses-review-3'};
    const run = {calls: [], respond: r => {
      if (run.calls.length <= 2) return json(r, {error: 'Possible credentials.', credential_warning: {
        provider: 'Example provider', model: 'Review model', hosted: true, confirmation: `opaque-${run.calls.length}`,
        locations: [{path: 'test.env', line: 42}],
      }}, 409);
      rows.push({...event('claimed', {...next, reviewer_session: 'ses-review-4'}), kind: 'manual_review.claimed'});
      return json(r, {status: 'needs_operator', message: 'Review claimed.'});
    }};
    const records = await open(t, rows, run);
    const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
    const retry = panel.getByRole('button', {name: 'Retry review', exact: true});
    const confirm = panel.getByRole('button', {name: 'Confirm and apply verdict'});
    const consent = panel.getByRole('checkbox', {name: /I checked every match/});
    const once = panel.getByRole('button', {name: 'Review once', exact: true});
    await retry.waitFor({timeout: 2000});
    await retry.press('Enter');
    assert.match(await panel.innerText(), /may have been billed[\s\S]*new request[\s\S]*Auto-merge:[\s\S]*rework/i);
    await panel.getByText(reason, {exact: false}).waitFor();
    assert.equal(run.calls.length, 0);
    await panel.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`retry-review-${t.vpName}.png`);
    await confirm.press('Enter');
    await consent.press('Space');
    assert.ok(await once.isEnabled());
    rows.push({...finished('needs_operator', null, {...next, reason: 'Review timed out.'}), kind: 'manual_review.finished'});
    await retry.waitFor({timeout: 12000});
    assert.equal(await consent.count(), 0);
    await retry.press('Enter');
    await confirm.press('Enter');
    await consent.waitFor();
    assert.ok(!await consent.isChecked() && await once.isDisabled());
    await consent.press('Space');
    await once.press('Enter');
    await panel.getByText('Review claimed.', {exact: true}).waitFor();
    assert.equal(await panel.getByRole('button').count(), 0);
    const body = {attempt_id: claim.attempt_id, candidate_revision: revision, publish_policy: 'auto_merge', retry_session_id: claim.reviewer_session};
    const renewed = {...body, retry_session_id: next.reviewer_session};
    assert.deepEqual(run.calls, [body, renewed, {...renewed, credential_confirmation: 'opaque-2'}]);
    const history = records.locator('details');
    assert.equal(await history.count(), 3);
    await history.nth(1).locator('summary').press('Enter');
    await history.nth(1).getByText('Review timed out.', {exact: true}).waitFor();
    await history.nth(2).locator('summary').press('Enter');
    await history.nth(2).getByText(reason, {exact: true}).waitFor();
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }},
  ...[
    ['stale revision', finished('needs_operator', null, {candidate_revision: 'a'.repeat(40)})],
    ['stale outcome', finished('stale', null)],
    ['valid verdict', finished('needs_operator', approval)],
    ['empty session', finished('needs_operator', null, {reviewer_session: ''})],
    ['new claim', event('claimed', {...claim, reviewer_session: 'ses-review-3'})],
  ].map(([name, latest]) => ({
    name: `Retry review is unavailable after ${name}`, needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
      const records = await open(t, [finished('needs_operator', null), latest], {calls: []});
      await records.locator('summary').first().waitFor();
      assert.equal(await t.page.getByRole('button', {name: /^(Retry|Run) review$/}).count(), 0);
    },
  })),
  {name: 'Review once requires fresh consent to send the unchanged patch after a sensitive stop', needs: ['cards'], viewports: ['desktop','mobile'], allowResourceErrors: true, fn: async t => {
    const hosted = t.vpName === 'desktop';
    const file = `fixtures/${'example-'.repeat(8)}settings.txt`;
    const run = {calls: [], respond: r => {
      if (run.calls.length === 3) return json(r, {error: 'Confirmation expired.'}, 409);
      return json(r, {error: 'Possible credentials.', credential_warning: {
        provider: 'Example provider', model: 'Review model', hosted, confirmation: `opaque-${run.calls.length}`,
        locations: [{path: file, line: 17}, {path: 'test.env', line: 42}],
      }}, 409);
    }};
    await open(t, [event('stopped', {attempt_id: claim.attempt_id, candidate_revision: revision,
      reviewer_profile: claim.reviewer_profile, result: 'needs_operator', reason_code: 'sensitive_evidence',
      reason: 'Possible credentials.'})], run);
    const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
    const start = panel.getByRole('button', {name: 'Run review', exact: true});
    const once = panel.getByRole('button', {name: 'Review once', exact: true});
    const consent = panel.getByRole('checkbox', {name: /I checked every match/});
    for (let i = 1; i <= 2; i++) {
      await start.press('Enter');
      await panel.getByRole('button', {name: 'Confirm and apply verdict'}).press('Enter');
      await consent.waitFor();
      assert.equal(run.calls.length, i);
      assert.ok(!await consent.isChecked() && await once.isDisabled());
      const text = await panel.innerText();
      assert.match(text, hosted ? /Hosted/ : /Local/);
      assert.match(text, /Example provider.*Review model/);
      assert.ok(text.includes(file) && text.includes('test.env'));
      assert.match(text, /diff line 17[\s\S]*diff line 42/i);
      assert.match(text, /full,? unchanged patch[\s\S]*publication[\s\S]*rework/i);
      assert.doesNotMatch(text, /PRIVATE-MATCH|opaque-/);
      assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      await consent.press('Space');
      assert.ok(await once.isEnabled());
      if (i === 1) {
        await panel.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
        await t.shot(`review-once-${t.vpName}.png`);
        await panel.getByRole('button', {name: 'Cancel'}).press('Enter');
        assert.equal(run.calls.length, 1);
      }
    }
    await once.press('Enter');
    await panel.getByRole('alert').filter({hasText: 'Confirmation expired.'}).waitFor();
    assert.equal(await consent.count(), 0);
    const body = {attempt_id: claim.attempt_id, candidate_revision: revision, publish_policy: 'auto_merge'};
    assert.deepEqual(run.calls, [body, body, {...body, credential_confirmation: 'opaque-2'}]);
  }},
  ...[['reviewer_unavailable', true], ['incomplete_evidence', false]].map(([reason_code, offered]) => ({
    name: `Run review ${offered ? 'stays available' : 'is unavailable'} after the automatic review stopped with ${reason_code}`, needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
      const run = {calls: [], respond: r => json(r, {status: 'needs_operator', message: 'Review finished.'})};
      const records = await open(t, [event('stopped', {attempt_id: claim.attempt_id, candidate_revision: revision,
        reviewer_profile: claim.reviewer_profile, result: 'needs_operator', reason_code, reason: 'The automatic review did not start.'})], run);
      await records.locator('summary').first().waitFor();
      const start = t.page.getByRole('button', {name: 'Run review', exact: true});
      if (!offered) { assert.equal(await start.count(), 0); return; }
      const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
      await start.press('Enter');
      assert.doesNotMatch(await panel.innerText(), /credential|billed|Previous review/i);
      await panel.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
      await t.shot(`review-after-unavailable-${t.vpName}.png`);
      await panel.getByRole('button', {name: 'Confirm and apply verdict'}).press('Enter');
      await panel.getByText('Review finished.', {exact: true}).waitFor();
      assert.deepEqual(run.calls, [{attempt_id: claim.attempt_id, candidate_revision: revision, publish_policy: 'auto_merge'}]);
    },
  })),
  {name: 'Run review is available after an automatic review request was not sent', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const second = {...claim, reviewer_session: 'ses-review-3'};
    const unsent = ({attempt_id, reviewer_session}) => event('unsent', {attempt_id, reviewer_session});
    const rows = [event('claimed', claim)];
    const run = {calls: [], respond: r => json(r, {status: 'needs_operator', message: 'Review finished.'})};
    const records = await open(t, rows, run);
    const start = t.page.getByRole('button', {name: 'Run review', exact: true});
    await records.getByText('Claim recorded', {exact: true}).waitFor();
    assert.equal(await start.count(), 0, 'an open claim keeps Run review off');
    rows.push(unsent(claim), event('claimed', second), unsent(second));
    await start.waitFor({timeout: 12000});
    assert.ok(await start.isEnabled());
    const row = records.locator('details');
    assert.equal(await row.count(), 1);
    await row.locator('summary').getByText('Not sent. Automatic review tries again', {exact: true}).waitFor();
    await row.locator('summary').press('Enter');
    await row.getByText(second.reviewer_session, {exact: true}).waitFor();
    assert.doesNotMatch(await records.innerText(), /unknown|Claim recorded/i);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await start.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`review-unsent-${t.vpName}.png`);
    await start.press('Enter');
    const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
    assert.doesNotMatch(await panel.innerText(), /billed|Previous review/i);
    await panel.getByRole('button', {name: 'Confirm and apply verdict'}).press('Enter');
    await panel.getByText('Review finished.', {exact: true}).waitFor();
    assert.deepEqual(run.calls, [{attempt_id: claim.attempt_id, candidate_revision: revision, publish_policy: 'auto_merge'}]);
  }},
  {name: 'operator review receipt shows the verdict and prevents a duplicate request', needs: ['cards'], fn: async t => {
    const run = {calls: []};
    const panel = await open(t, [{...finished('needs_operator', approval), kind: 'manual_review.finished'}], run);
    await panel.getByText('Operator needed', {exact: true}).click();
    await panel.getByText(approval.rationale).waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Run review', exact: true}).count(), 0);
  }},
  {name: 'Run review confirms and applies the current verdict once, then reloads publication', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    let release;
    const gate = new Promise(resolve => { release = resolve; });
    const run = {calls: [], respond: async r => {
      await gate;
      run.review.publish_requested = {attempt_id: claim.attempt_id, policy: 'auto_merge'};
      return json(r, {status: 'publication_requested', message: 'Publication requested.'});
    }};
    await open(t, [], run);
    const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
    const start = panel.getByRole('button', {name: 'Run review', exact: true});
    await start.waitFor();
    assert.equal(await t.page.locator('[data-autorun-go]').count(), 0);
    await start.focus(); await t.page.keyboard.press('Enter');
    const confirm = panel.getByRole('button', {name: 'Confirm and apply verdict'});
    await confirm.waitFor();
    assert.match(await panel.innerText(), /Auto-merge:[\s\S]*rework/);
    assert.equal(run.calls.length, 0);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await panel.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`run-review-confirm-${t.vpName}.png`);
    try {
      await t.page.keyboard.press('Enter');
      await panel.getByText(/Review in progress/).waitFor();
      assert.equal(await panel.getByRole('button').count(), 0);
    } finally { release(); }
    await panel.getByText('Publication requested.', {exact: true}).waitFor();
    await t.page.locator('[data-publish-requested]').waitFor();
    assert.equal(await start.count(), 0);
    assert.deepEqual(run.calls, [{attempt_id: claim.attempt_id, candidate_revision: revision, publish_policy: 'auto_merge'}]);
  }},
  {name: 'Run review drops confirmation on candidate change and shows controller conflicts', needs: ['cards'], allowResourceErrors: true, fn: async t => {
    const run = {calls: [], respond: r => json(r, {error: 'Candidate is no longer current.'}, 409)};
    await open(t, [], run);
    const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
    const start = panel.getByRole('button', {name: 'Run review', exact: true});
    await start.press('Enter');
    await panel.getByRole('button', {name: 'Confirm and apply verdict'}).waitFor();
    run.review.checks.candidate_revision = 'b'.repeat(40);
    await panel.getByText('b'.repeat(12), {exact: true}).waitFor({timeout: 12000});
    assert.equal(run.calls.length, 0);
    await start.press('Enter');
    await panel.getByRole('button', {name: 'Confirm and apply verdict'}).press('Enter');
    await panel.getByRole('alert').filter({hasText: 'Candidate is no longer current'}).waitFor();
    assert.equal(run.calls.length, 1);
  }},
  ...[{role: 'viewer'}, {unconfigured: true}].map(options => ({
    name: `Run review is disabled for ${options.role ?? 'missing reviewer'}`, needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
      const run = {...options, calls: []};
      await open(t, [], run);
      const panel = t.page.getByRole('region', {name: 'Run adversarial review'});
      assert.ok(await panel.getByRole('button', {name: 'Run review', exact: true}).isDisabled());
      if (options.role) await panel.locator('[data-role-need="operator"]').waitFor();
      else await panel.getByText(/No reviewer configured/).waitFor();
      assert.equal(run.calls.length, 0);
    },
  })),
  {name: 'rework receipts attach only to the preceding rejection and preserve its findings', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const rejected = {decision: 'request_changes', rationale: 'Handle missing input.', findings: ['Add a missing-input test.']};
    const reason = 'The verified predecessor could not be opened exactly. Review it manually.';
    const panel = await open(t, [
      event('rework_dispatched', {predecessor: 'attempt-1', attempt_id: 'too-early'}),
      finished('rework_pending', rejected, {attempt_id: 'attempt-1'}),
      event('rework_dispatched', {predecessor: 'attempt-1', attempt_id: 'attempt-2'}),
      finished('rework_pending', rejected),
      event('rework_needs_operator', {attempt_id: 'attempt-2', reason}),
      finished('publication_requested', approval, {attempt_id: 'attempt-other'}),
      event('rework_dispatched', {predecessor: 'attempt-other', attempt_id: 'not-a-rejection'}),
      event('rework_needs_operator', {attempt_id: 'unknown-attempt', reason: 'No matching receipt.'}),
    ]);
    const records = panel.locator('details');
    assert.equal(await records.count(), 3);
    const source = id => records.filter({has: t.page.locator('summary', {hasText: id})});
    const first = source('attempt-1'), next = source('attempt-2'), published = source('attempt-other');
    assert.match(await first.locator('summary').innerText(), /Replacement reserved/);
    assert.match(await next.locator('summary').innerText(), /Operator needed/);
    await first.locator('summary').press('Enter');
    await first.getByText('Replacement attempt reserved', {exact: true}).waitFor({timeout: 1800});
    await first.getByText('attempt-2', {exact: true}).waitFor();
    await first.getByText('Requested changes', {exact: true}).waitFor();
    await first.getByText('Rework pending', {exact: true}).waitFor();
    await first.getByText(rejected.findings[0], {exact: true}).waitFor();
    await next.locator('summary').press('Enter');
    await next.getByText('Rework needs an operator', {exact: true}).waitFor();
    await next.getByText(reason, {exact: true}).waitFor();
    await next.getByText('Requested changes', {exact: true}).waitFor();
    await published.locator('summary').press('Enter');
    await published.getByText('Signed off', {exact: true}).waitFor();
    assert.doesNotMatch(await published.innerText(), /Replacement attempt reserved|Rework needs an operator/);
    assert.doesNotMatch(await panel.innerText(), /No matching receipt|not-a-rejection|too-early|currently running/i);
    await next.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`rework-followup-${t.vpName}.png`);
  }},
  {name: 'a rework that was stopped and started again shows the replacement attempt', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const rejected = {decision: 'request_changes', rationale: 'Handle missing input.', findings: ['Add a missing-input test.']};
    const reason = 'The worker sandbox is unavailable.';
    const rows = [
      finished('rework_pending', rejected),
      event('rework_needs_operator', {attempt_id: 'attempt-2', reason}),
      {kind: 'card.blocked', detail: JSON.stringify({kind: 'capability', source_phase: 'ready', reason: `${reason} Unblock this card to make the rework eligible again.`})},
      {kind: 'card.unblocked', detail: 'ready'},
    ];
    const panel = await open(t, rows);
    const record = panel.locator('details');
    await record.locator('summary').press('Enter');
    await record.getByText('Rework needs an operator', {exact: true}).waitFor();
    await record.getByText(reason, {exact: true}).waitFor();
    rows.push(event('rework_dispatched', {predecessor: 'attempt-2', attempt_id: 'attempt-3'}));
    await record.getByText('Replacement attempt reserved', {exact: true}).waitFor({timeout: 12000});
    await record.getByText('attempt-3', {exact: true}).waitFor();
    assert.match(await record.locator('summary').innerText(), /Replacement reserved/);
    assert.doesNotMatch(await panel.innerText(), /needs an operator|Operator needed|could not be read/);
    assert.ok(!(await panel.innerText()).includes(reason));
    assert.equal(await record.count(), 1);
    await record.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`rework-restarted-${t.vpName}.png`);
  }},
  {name: 'a failed shared tree check shows beside the passed checks and changes no action', needs: ['cards'], viewports: ['desktop','phone'], fn: async t => {
    await open(t, [], {calls: []}, {shared_tree: 'failed'});
    const line = t.page.getByText('Candidate checks: regression passed, base passed, shared tree failed.', {exact: true});
    await line.waitFor();
    const hint = t.page.locator('[data-shared-tree-hint]');
    assert.match(await hint.innerText(), /files that are not in the candidate.*build log.*before approval/);
    assert.ok(await t.page.getByRole('button', {name: 'Run review', exact: true}).isEnabled());
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await line.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`shared-tree-${t.vpName}.png`);
  }},
  {name: 'an older record without a shared tree result shows not_run and no hint', needs: ['cards'], fn: async t => {
    await open(t, []);
    await t.page.getByText('Candidate checks: regression passed, base passed, shared tree not_run.', {exact: true}).waitFor();
    assert.equal(await t.page.locator('[data-shared-tree-hint]').count(), 0);
    assert.ok(await t.page.getByRole('button', {name: 'Approve', exact: true}).isEnabled());
  }},
  {name: 'unknown reviewer reconciliation never offers completed; ordinary unknown sessions still do', needs: ['project'], fn: async t => {
    const special = {...H.SESS('ses-review-2cfd7de1-2e78-432f-aabb-419074742848', 'Unknown internal review', 'unknown'), project: t.data.projectId};
    const ordinary = {...special, id: 'ses-other', goal: 'Ordinary unknown session'};
    const fake = controller(t.page, 'card-auto-review');
    await fake.json('GET /api/sessions', [special, ordinary]);
    await fake.json(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], []);
    await t.open({view: 'sessions'});
    const group = t.page.getByRole('group', {name: 'Reconcile as'});
    for (const [s, names] of [[special, ['failed', 'stopped']], [ordinary, ['completed', 'failed', 'stopped']]]) {
      await t.page.locator(`[data-session-row="${s.id}"]`).getByRole('button', {name: new RegExp(`^${s.goal}`)}).click();
      await t.page.getByRole('heading', {name: s.goal, exact: true}).waitFor();
      assert.deepEqual(await group.getByRole('button').allTextContents(), names);
      assert.ok(await group.getByRole('button', {name: 'failed', exact: true}).isEnabled());
      assert.ok(await group.getByRole('button', {name: 'stopped', exact: true}).isEnabled());
    }
  }},
  {name: 'pre-start stop reports the reason without inventing a session', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const stopped = {attempt_id: claim.attempt_id, candidate_revision: revision, reviewer_profile: claim.reviewer_profile,
      result: 'needs_operator', reason_code: 'incomplete_evidence', reason: 'The verified candidate lacks complete review evidence.'};
    const panel = await open(t, [event('stopped', stopped)], {calls: []});
    const summary = panel.locator('summary', {hasText: 'Operator needed'});
    await summary.waitFor({timeout: 1800});
    await summary.press('Enter');
    await panel.getByText('No session started', {exact: true}).waitFor();
    await panel.getByText('No verdict recorded', {exact: true}).waitFor();
    await panel.getByText(stopped.reason, {exact: true}).waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Run review', exact: true}).count(), 0);
    assert.equal(await panel.getByRole('button', {name: /reviewer session/i}).count(), 0);
    await panel.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`stopped-review-${t.vpName}.png`);
  }},
  {name: 'pre-start stop rejects a claimed session or verdict', needs: ['cards'], fn: async t => {
    const panel = await open(t, [event('stopped', {...claim, result: 'needs_operator', verdict: approval})]);
    await panel.getByText('A reviewer record could not be read.').waitFor({timeout: 1800});
    assert.equal(await panel.locator('details').count(), 0);
  }},
  {name: 'purpose-marked reviewer sessions can be read but not guided or rewritten', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const session = {...H.SESS('ses-review-2cfd7de1-2e78-432f-aabb-419074742848', 'Independent review transcript', 'running'),
      project: t.data.projectId, profile_id: claim.reviewer_profile};
    const ordinary = {...session, id: 'ses-review-not-an-internal-uuid', goal: 'Ordinary reviewer conversation'};
    const entry = {role: 'assistant', at: session.created_at, text: 'Candidate examined.'};
    H.fakeChat(t, {sessions: [session, ordinary], transcript: {[session.id]: [entry, {...entry, role: 'user', text: 'Earlier turn.', reverted: true, redoable: true}]}});
    const fake = controller(t.page, 'card-auto-review');
    await fake.json('GET /api/projects/{project}/profiles', {profiles: [{id: 'general', name: 'General', skill_ids: []},
      {id: session.profile_id, name: 'Auditor', skill_ids: []}], schedules: []});
    await fake.json('GET /api/sessions/{session}/injections', []);
    const panel = await open(t, [event('claimed', {...claim, reviewer_session: session.id})]);
    await panel.locator('summary').press('Enter');
    await panel.getByRole('button', {name: `Open reviewer session ${session.id}`}).press('Enter');
    await t.page.getByRole('heading', {name: session.goal}).waitFor();
    await t.page.getByText('Reviewer session: read-only transcript.', {exact: true}).waitFor({timeout: 1800});
    await t.page.getByText(entry.text, {exact: true}).waitFor();
    assert.equal(await t.page.getByRole('main').getByRole('button', {name: /^(Stop session|Steer|Queue)$/}).count(), 0);
    assert.equal(await t.page.getByText('Send file to agent', {exact: true}).count(), 0);
    await t.page.getByRole('tab', {name: 'Conversations', exact: true}).click();
    assert.equal(await t.page.getByRole('button', {name: 'New message'}).count(), 0);
    await t.go('chat');
    await H.pick(t, 'Record in session', /Independent review transcript/);
    await H.conv(t).getByText(entry.text, {exact: true}).waitFor();
    await t.page.getByText('Reviewer session: read-only transcript.', {exact: true}).waitFor();
    assert.equal(await t.page.getByRole('button', {name: 'Send', exact: true}).count(), 0);
    assert.equal(await t.page.getByRole('button', {name: /^Profile: /}).count(), 0);
    assert.equal(await t.page.getByRole('button', {name: /^(Redo|Restore to before this)$/}).count(), 0);
    await t.shot(`readonly-review-${t.vpName}.png`);
    await H.pick(t, 'Record in session', /Ordinary reviewer conversation/);
    await t.page.getByRole('button', {name: 'Send', exact: true}).waitFor();
    await t.page.getByRole('button', {name: /^Profile: /}).waitFor();
  }},
  {name: 'review evidence separates sign-off from publication and retains attempt-specific findings', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const prior = {attempt_id: 'attempt-1', reviewer_session: 'ses-review-1', candidate_revision: 'a'.repeat(40)};
    const panel = await open(t, [
      finished('rework_pending', {decision: 'request_changes', rationale: 'Check error handling.', findings: ['Handle the empty list.']}, prior),
      event('claimed', claim), finished('publication_requested', approval, {patch: 'PRIVATE-DIFF', credentials: 'PRIVATE-AUTH'}),
      {...finished('done', approval), card_id: 'foreign-card'},
    ]);
    await panel.waitFor({timeout: 2000});
    const latest = panel.locator('details').filter({has: t.page.locator('summary', {hasText: 'attempt-2'})});
    const first = panel.locator('details').filter({has: t.page.locator('summary', {hasText: 'attempt-1'})});
    await latest.locator('summary').focus(); await latest.locator('summary').press('Enter');
    await latest.getByText('Signed off', {exact: true}).waitFor();
    await latest.getByText(/Publication was requested.*not.*Done/i).waitFor();
    await latest.getByText(revision, {exact: true}).waitFor();
    await latest.getByText(claim.reviewer_profile, {exact: true}).waitFor();
    assert.equal(await latest.getByRole('button', {name: /Open reviewer session/}).count(), 0);
    assert.doesNotMatch(await latest.innerText(), /Handle the empty list|PRIVATE-DIFF|PRIVATE-AUTH|Marked Done/);
    assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await latest.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    await t.shot(`review-record-${t.vpName}.png`);
    await first.locator('summary').press('Enter');
    await first.getByText('Rework pending', {exact: true}).waitFor();
    await first.getByRole('listitem').getByText('Handle the empty list.').waitFor();
    assert.equal(await t.page.getByRole('region', {name: 'Review', exact: true}).getByRole('button', {name: 'Approve', exact: true}).count(), 1);
  }},
  ...[
    ['done', finished('done', approval), 'Marked Done', 'Signed off', /local patch policy/],
    ['exhausted', finished('needs_operator', {decision: 'request_changes', rationale: 'More changes needed.', findings: ['Missing test.']}, {reason: 'The automatic rework limit was reached.'}), 'Operator needed', 'Requested changes', /rework limit was reached/],
    ['blocked sign-off', finished('needs_operator', approval, {reason: 'Resolve open human review comments first.'}), 'Operator needed', 'Recommended approval', /Resolve open human review comments/],
    ['reviewer asks for evidence', finished('needs_operator', {decision: 'needs_input', rationale: 'No test report.', findings: ['Include the report.']}), 'Operator needed', 'Needs more evidence', /Include the report/],
    ['stale', finished('stale', null), 'Result not applied', 'No verdict recorded', /no longer matched/],
    ['historical claim', event('claimed', claim), 'Claim recorded', 'No verdict recorded', /Current reviewer activity is unknown/],
  ].map(([name, row, label, verdict, text]) => ({
    name: `review evidence: ${name}`, needs: ['cards'], fn: async t => {
      const panel = await open(t, [row]);
      await panel.locator('summary').getByText(label, {exact: true}).click();
      await panel.getByText(verdict, {exact: true}).waitFor();
      await panel.getByText(text).waitFor();
      assert.doesNotMatch(await panel.innerText(), /review underway|review in progress|currently running/i);
    },
  })),
  ...[
    ['older controller without events', [], 'No adversarial review recorded.'],
    ['unavailable events', null, 'Card events unavailable. Reviewer sign-off is unknown.'],
    ['malformed event', [{kind: 'auto_review.finished', detail: '{"credentials":"PRIVATE-AUTH"}'}], 'A reviewer record could not be read.'],
  ].map(([name, rows, text]) => ({
    name: `review evidence: ${name}`, needs: ['cards'], allowResourceErrors: rows === null, fn: async t => {
      const panel = await open(t, rows);
      await panel.getByText(text, {exact: true}).waitFor();
      assert.equal(await panel.locator('details').count(), 0);
      assert.doesNotMatch(await panel.innerText(), /PRIVATE-AUTH|Signed off/);
    },
  })),
  {name: 'review evidence opens only the known reviewer session for this project and profile', needs: ['cards'], fn: async t => {
    const fake = controller(t.page, 'card-auto-review');
    const at = '2026-12-05T12:00:00Z';
    await fake.json('GET /api/sessions', [{id: claim.reviewer_session, profile_id: claim.reviewer_profile, project: t.data.projectId,
      goal: 'Inspect candidate two', agent: 'critic', created_at: at, updated_at: at, status: 'completed'}]);
    await fake.json(['GET /api/sessions/{session}/injections', 'GET /api/sessions/{session}/transcript'], []);
    const panel = await open(t, [finished('done', approval)]);
    await panel.locator('summary').press('Enter');
    await panel.getByRole('button', {name: `Open reviewer session ${claim.reviewer_session}`}).press('Enter');
    await t.page.getByRole('heading', {name: 'Inspect candidate two'}).waitFor();
  }},
  {name: 'review evidence shows escaped, redacted prose rather than embedded payloads', needs: ['cards'], fn: async t => {
    const panel = await open(t, [finished('rework_pending', {decision: 'request_changes',
      rationale: 'Check API_TOKEN=test-fixture-token in <em>settings</em>.',
      findings: ['{"password":"private-value"}', 'diff --git a/private b/private', 'A normal finding.'],
    })]);
    await panel.locator('summary').press('Enter');
    await panel.getByText('A normal finding.').waitFor();
    assert.match(await panel.innerText(), /API_TOKEN=\[redacted\].*<em>settings<\/em>/);
    assert.doesNotMatch(await panel.innerText(), /test-fixture-token|private-value|diff --git/);
    assert.equal(await panel.locator('em, pre').count(), 0);
  }},
]);
