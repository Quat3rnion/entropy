const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, NO_SPEND} = require('./_shared.cjs');

const panel = t => t.page.getByRole('region', {name: 'Automatic triage', exact: true});
const history = (card, rows) => rows.map(([kind, detail, cardId], i) => ({
  kind: kind.includes('.') ? kind : `auto_triage.${kind}`, detail, seq: i + 1, card_id: cardId ?? card.id, at: card.created_at,
}));

async function fixture(t, events, listError = false, sourceStatus = 'triage') {
  const fake = controller(t.page, 'card-auto-triage');
  const source = {...t.data.cards[0], status: sourceStatus, title: 'Track the release'};
  const child = {...source, id: 'card-audit', title: 'Verify the release', status: 'ready'};
  const foreign = {...child, id: 'card-foreign', project_id: 'other-project', title: 'Private other project'};
  await fake.json('GET /api/board', {cards: [source], decisions: []});
  await fake.route('GET /api/projects/{project}/cards', r => listError ? json(r, {error: 'Unavailable'}, 503) : json(r, [source, child, foreign]));
  await fake.route('GET /api/cards/{card}', r => json(r, r.params.card === child.id ? child : source));
  await fake.route('GET /api/cards/{card}/events', r => {
    if (r.params.card === child.id) return json(r, history(child, [['child', source.id]]));
    return events === null ? json(r, {error: 'Unavailable'}, 503) : json(r, history(source, events));
  });
  for (const [path, body] of Object.entries({
    children: [], attempts: [], patch: [], workspace: {card_id: child.id, file_owner: null, mode: 'shared_tree'},
    budget: {card_id: child.id, status: 'unavailable'}, spending: NO_SPEND, 'best-of': null, transcript: null,
  })) await fake.json(`GET /api/cards/${child.id}/${path}`, body);
  await fake.json(`GET /api/checks/${child.id}`, []);
  await t.open(); await t.openDrawer(source.title);
  return {source, child};
}

const waiting = ['auto_dispatch.integration_waiting', JSON.stringify({status: 'waiting_on_integration', reason: 'INTERNAL DETAIL'})];
const ready = ['auto_dispatch.integration_ready', JSON.stringify({status: 'integration_ready', reason: 'INTERNAL DETAIL'})];
const childOf = ['child', 'card-audit'];
const waitHeading = 'Waiting for prerequisite integration';
module.exports = suite('card-auto-triage', [
  {name: 'an integration wait on a split child gives fixed guidance and keeps keyboard access to its source', needs: ['cards'], viewports: ['desktop','mobile'], fn: async t => {
    const {child} = await fixture(t, [childOf, waiting, [...ready, 'another-card']], false, t.vpName === 'desktop' ? 'todo' : 'ready');
    const result = panel(t);
    await result.getByText(waitHeading, {exact: true}).waitFor({timeout: 1800});
    const source = result.getByRole('button', {name: child.title});
    await t.page.getByRole('tab', {name: 'Overview', exact: true}).focus();
    await t.page.keyboard.press('Tab');
    assert.ok(await t.page.getByRole('tab', {name: 'Details', exact: true}).evaluate(el => el === document.activeElement));
    await t.page.keyboard.press('Tab');
    assert.ok(await source.evaluate(el => el === document.activeElement));
    assert.doesNotMatch(await result.innerText(), /INTERNAL DETAIL|waiting_on_integration|worker is running/i);
    await result.evaluate(el => el.scrollIntoView({block: 'center', behavior: 'instant'}));
    assert.ok(await result.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth));
    await t.shot(`child-integration-wait-${t.vpName}.png`);
    await t.page.keyboard.press('Enter');
    await t.page.getByRole('heading', {name: child.title, exact: true}).waitFor();
  }},
  ...[
    ['cleared', [childOf, waiting, ready], 'ready'],
    ['foreign', [childOf, [...waiting, 'another-card']], 'todo'],
    ['malformed latest', [childOf, waiting, [waiting[0], '{']], 'ready'],
    ['mismatched status', [childOf, [waiting[0], ready[1]]], 'ready'],
    ['missing reason', [childOf, [waiting[0], '{"status":"waiting_on_integration"}']], 'todo'],
    ['left the queue', [childOf, waiting], 'done'],
    ['not a split child', [['single', 'One Todo'], waiting], 'todo'],
    ['before child creation', [waiting, childOf], 'ready'],
  ].map(([name, events, status]) => ({
    name: `integration wait omitted: ${name}`, needs: ['cards'], fn: async t => {
      await fixture(t, events, false, status);
      await panel(t).waitFor();
      assert.doesNotMatch(await panel(t).innerText(), /Waiting for prerequisite integration|INTERNAL DETAIL/);
    },
  })),
  {name: 'split links open the child and its source by keyboard, never missing or foreign cards',
    needs: ['cards'], viewports: ['desktop', 'mobile'], fn: async t => {
      const {source, child} = await fixture(t, [
        ['claimed', 'Automatic triage started.'], ['split', '{"card_ids":["card-audit","card-missing","card-foreign"]}'],
      ]);
      const result = panel(t);
      await result.waitFor({timeout: 2000});
      assert.deepEqual(await result.getByRole('button').allTextContents(), [child.title]);
      const items = await result.getByRole('listitem').allTextContents();
      assert.match(items[0], /Verify the release.*Ready/i);
      assert.match(items[1], /card-missing.*not in the loaded project/i);
      assert.match(items[2], /card-foreign.*not in the loaded project/i);
      const open = result.getByRole('button', {name: child.title});
      await t.page.getByRole('tab', {name: 'Overview', exact: true}).focus();
      await t.page.keyboard.press('Tab');
      assert.ok(await t.page.getByRole('tab', {name: 'Details', exact: true}).evaluate(el => el === document.activeElement));
      await t.page.keyboard.press('Tab');
      assert.ok(await open.evaluate(el => el === document.activeElement));
      assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      await t.shot(`card-triage-${t.vpName}.png`);
      await t.page.keyboard.press('Enter');
      await t.page.getByRole('heading', {name: child.title, exact: true}).waitFor();
      assert.ok(await t.page.getByRole('heading', {name: child.title}).evaluate(el => el === document.activeElement));
      await result.getByRole('button', {name: source.title}).press('Enter');
      await result.getByRole('button', {name: child.title}).waitFor();
    }},
  ...[
    ['single', 'One Todo', 'Automatic triage specified this card as one Todo.'],
    ['clarification', 'Clarification needed', 'Clarify the scope: <em>which target?</em>'],
    ['failed', 'Planning failed', 'Automatic triage did not return a result. Specify this card manually.'],
    ['stale', 'Result not applied', 'The source changed. Specify the card manually if it is still in triage.'],
    ['claimed', 'No result recorded', 'Automatic triage started. If no result arrives, specify this card manually.'],
  ].map(([kind, label, detail]) => ({
    name: `${kind} shows the recorded outcome, not current activity`, needs: ['cards'], fn: async t => {
      await fixture(t, [['claimed', 'Earlier claim'], [kind, detail], ['future', 'Unrecognized event']]);
      const result = panel(t);
      await result.getByText(label, {exact: true}).waitFor({timeout: 1800});
      await result.getByText(detail, {exact: true}).waitFor();
      assert.equal(await result.locator('em').count(), 0);
      assert.doesNotMatch(await result.innerText(), /Earlier claim|Unrecognized event|Planning in progress/i);
    },
  })),
  ...[
    ['event read failed', null, false, 'Card events unavailable.'],
    ['split result unreadable', [['split', '{']], false, 'Card references unavailable in the recorded result.'],
    ['project cards not fetched', [['split', '{"card_ids":["card-audit"]}']], true, 'Could not load project cards.'],
    ['tracker needs input', [['split', '{"card_ids":["card-audit","card-missing"]}'],
      ['tracker_needs_input', 'Review the tracker before clearing its completion contract.']], false,
      'Review the tracker before clearing its completion contract.'],
  ].map(([name, events, listError, text]) => ({
    name, needs: ['cards'], allowResourceErrors: listError || !events, fn: async t => {
      const {child} = await fixture(t, events, listError);
      const result = panel(t);
      await result.getByText(text, {exact: true}).waitFor({timeout: 1800});
      assert.deepEqual(await result.getByRole('button').allTextContents(), name === 'tracker needs input' ? [child.title] : []);
    },
  })),
  {name: 'ordinary card history does not imply automatic triage', needs: ['cards'], fn: async t => {
    await fixture(t, [['unrecognized', 'Automatic triage was mentioned in a different event.']]);
    await t.page.getByRole('heading', {name: 'Track the release'}).waitFor();
    assert.equal(await panel(t).count(), 0);
  }},
  {name: 'long clarification wraps and redacts credentials without rendering markup',
    needs: ['cards'], viewports: ['mobile'], fn: async t => {
      await fixture(t, [['clarification', `Clarify token=private-value <em>target</em> ${'x'.repeat(440)}`]]);
      const result = panel(t);
      await result.getByText(/Clarify token=\[redacted\] <em>target<\/em>/).waitFor();
      assert.doesNotMatch(await result.innerText(), /private-value/);
      assert.ok(await result.evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth));
    }},
]);
