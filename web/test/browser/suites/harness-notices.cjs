const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const H = require('./orchestrator.cjs').helpers;

const compaction = {kind: 'compaction', id: 'n1', before_tokens: 4200, after_tokens: 900};
const plugin = {kind: 'plugin', id: 'n2', event: 'tool_call', outcome: 'blocked', reason: '[private reason](https://example.invalid)'};
const session = H.SESS('ses-notices', 'Notice history', 'completed');
const entries = [
  ['system', 'Earlier system entry.'], ['harness_notice', JSON.stringify(compaction)],
  ['harness_notice', JSON.stringify(plugin)], ['harness_notice', 'private malformed notice'],
  ['assistant', 'Finished.']
].map(([role, text]) => ({at: session.created_at, role, text}));
const spec = {viewports: ['desktop', 'mobile'], needs: ['project'], noWaitRows: true, allowResourceErrors: true};
async function recorded(list) {
  await list.getByText('Finished.', {exact: true}).first().waitFor();
  const text = await list.innerText();
  assert.match(text, /Earlier system entry\.[\s\S]*Harness[\s\S]*4,200 to 900 tokens[\s\S]*Harness[\s\S]*Plugin blocked the tool call[\s\S]*Notice details unavailable[\s\S]*Finished\./);
  assert.doesNotMatch(text, /private|harness_notice|before_tokens/);
}
module.exports = suite('harness-notices', [
  {...spec, name: 'Live harness notices stay inline without exposing plugin text or repeating an answer', fn: async t => {
    H.fakeChat(t);
    await t.page.addInitScript(() => {
      const real = window.fetch.bind(window);
      window.fetch = (url, opts) => String(url).endsWith('/api/chat/stream') ? Promise.resolve(new Response(new ReadableStream({
        start(ctl) { window.sendFrame = (name, data) => ctl.enqueue(new TextEncoder().encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`)); }
      }), {headers: {'Content-Type': 'text/event-stream'}})) : real(url, opts);
    });
    await H.chatOpen(t); await H.send(t, 'Run the check.');
    const frames = data => t.page.evaluate(rows => rows.forEach(([n, d]) => window.sendFrame(n, d)), data);
    await frames([['harness_notice', compaction], ['delta', 'First. '], ['harness_notice', plugin], ['harness_notice', plugin], ['delta', 'Last.']]);
    const list = H.conv(t);
    await list.getByText(/Last\./).first().waitFor();
    await t.shot(`live-${t.vpName}.png`);
    assert.match(await list.innerText(), /Harness[\s\S]*4,200 to 900 tokens[\s\S]*First\.[\s\S]*Harness[\s\S]*Plugin blocked the tool call[\s\S]*Last\./);
    await frames([['done', {text: 'First. Last.', model: 'fixture'}]]);
    await t.page.waitForFunction(() => !document.querySelector('[data-streaming]'));
    assert.equal(await list.locator('[data-harness-notice]').count(), 2);
    assert.equal((await list.innerText()).match(/First\./g).length, 1);
    assert.doesNotMatch(await list.innerText(), /private/);
    await H.noOverflow(t);
  }},
  {...spec, needs: ['project', 'cards'], name: 'Reloaded Chat, Sessions and card transcripts show the same safe notices in Compact and Zen', fn: async t => {
    H.fakeChat(t, {sessions: [session], transcript: {[session.id]: entries}});
    await controller(t.page, 'harness-notices').json('GET /api/cards/{card}/transcript',
      {session: {...session, project: t.data.projectId}, runs: [session.id], entries});
    await H.chatOpen(t); await H.pick(t, 'Record in session', /Notice history/);
    await t.page.reload();
    await H.conv(t).getByText('Finished.', {exact: true}).waitFor();
    await t.shot(`recorded-${t.vpName}.png`);
    await recorded(H.conv(t));
    await t.go('sessions');
    await t.page.locator(`[data-session-row="${session.id}"] .rowbtn`).press('Enter');
    const transcript = t.page.getByRole('list', {name: 'Transcript', exact: true});
    await transcript.waitFor();
    for (const toggle of ['data-chat-density-toggle', 'data-zen-toggle']) {
      const button = t.page.locator(`[${toggle}]`).last();
      if (await button.getAttribute('aria-pressed') !== 'true') await button.press('Space');
    }
    await recorded(transcript);
    await t.page.getByRole('button', {name: 'Source', exact: true}).press('Enter');
    await recorded(transcript);
    await transcript.locator('[data-harness-notice]').first().scrollIntoViewIfNeeded();
    await t.shot(`sessions-compact-${t.vpName}.png`);
    await t.go('board'); await t.openDrawer();
    await t.inspect('Execution'); const card = t.page.getByRole('list', {name: 'Run transcript'});
    await recorded(card); await card.locator('[data-harness-notice]').first().scrollIntoViewIfNeeded();
    await t.shot(`card-compact-${t.vpName}.png`); await H.noOverflow(t);
  }}
]);
