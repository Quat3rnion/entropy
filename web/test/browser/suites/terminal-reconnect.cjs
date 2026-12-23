// The host terminal keeps its session when a request fails, and never sends input twice. The terminal routes are a stateful fake, so no shell
// is opened and the read-only pass writes nothing. suites/checkout.cjs drives a real shell.
const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const {json, light} = require('./_shared.cjs');
const both = {viewports: ['desktop', 'mobile'], needs: ['directory'], allowResourceErrors: true, noWaitRows: true};
const button = (t, name) => t.page.getByRole('button', {name, exact: true});
const badge = (t, text) => t.page.locator('#terminal-h .badge').getByText(text, {exact: true}).waitFor({timeout: 15000});
const noOverflow = async t => assert.ok(await t.page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
const seen = (t, text) => t.page.waitForFunction(value => document.querySelector('.xterm-rows')?.textContent.includes(value), text);

// fail.poll and fail.input: 'abort', or an HTTP status. st.sent has each input request, st.accepted only those the shell got.
function fakeTerminal(t) {
  const st = {output: 'ready$ ', polls: 0, sent: [], accepted: [], closed: 0, exited: false, fail: {}};
  const failed = (r, kind) => {
    const how = typeof st.fail[kind] === 'function' ? st.fail[kind]() : st.fail[kind];
    if (!how) return false;
    if (how === 'abort') r.abort('connectionreset'); else json(r, {error: how === 429 ? 'terminal input is queued at its cap; retry' : 'refused by the test'}, how);
    return true;
  };
  controller(t.page, 'terminal-reconnect').route(['POST /api/fs/access', 'POST /api/terminal/open', 'POST /api/terminal/poll', 'POST /api/terminal/input', 'POST /api/terminal/resize', 'POST /api/terminal/close'], r => {
    const op = r.request().url().split('/').pop(), body = r.request().postDataJSON();
    if (op === 'access') return json(r, {edit: true, terminal: true});
    if (op === 'open') return json(r, {session: 'term-1'});
    assert.equal(body.session, 'term-1');
    if (op === 'close') { st.closed++; return json(r, {}); }
    if (op === 'poll') {
      st.polls++; if (failed(r, 'poll')) return;
      const output = Buffer.from(st.output).toString('base64'); st.output = '';
      return json(r, {output, exited: st.exited});
    }
    if (op === 'input') {
      const text = Buffer.from(body.data, 'base64').toString(); st.sent.push(text);
      if (failed(r, 'input')) return;
      st.accepted.push(text); st.output += text;
    }
    return json(r, {});
  });
  return st;
}
async function start(t) {
  const st = fakeTerminal(t); await t.open({view: 'terminal'});
  await button(t, 'Open terminal').click(); await badge(t, 'Connected'); await seen(t, 'ready$');
  return st;
}

module.exports = suite('terminal-reconnect', [
  {...both, name: 'Terminal keeps the shell when polls fail, and shows its output again', fn: async t => {
    const st = await start(t);
    for (const how of ['abort', 502, 429]) {
      st.fail.poll = how; await badge(t, 'Reconnecting');
      assert.match(await t.page.locator('[data-terminal-reconnecting]').innerText(), /continue on the host/);
      assert.equal(await button(t, 'Open terminal').count(), 0, 'a second shell can be opened'); assert.ok(await t.page.locator('.screen').isVisible());
      const n = st.sent.length; await t.page.locator('.xterm-helper-textarea').press('x'); await t.page.waitForTimeout(150); assert.equal(st.sent.length, n, 'typing is not off');
      if (how === 'abort') { await noOverflow(t); await t.shot(`terminal-reconnecting-${t.vpName}.png`); }
      st.output += `after ${how} `; st.fail.poll = null;
      await button(t, 'Try now').press('Enter'); await badge(t, 'Connected'); await seen(t, `after ${how}`);
    }
    assert.equal(await t.page.locator('[data-terminal-notice]').innerText().then(x => x.match(/Some output can be missing/g)?.length), 1, 'the notice is missing or repeated');
    await noOverflow(t); await t.shot(`terminal-back-${t.vpName}.png`);
    // The panel also polls again without help.
    st.fail.poll = 503; await badge(t, 'Reconnecting'); st.fail.poll = null; await badge(t, 'Connected');
    assert.equal(st.closed, 0, 'a failed request closed the shell');
    await button(t, 'Close terminal').click(); await badge(t, 'Closed'); assert.equal(st.closed, 1);
  }},
  {...both, name: 'Terminal sends refused input again in order, and never repeats input with an unknown result', fn: async t => {
    const st = await start(t);
    let refusals = 2; st.fail.input = () => (refusals-- > 0 ? 429 : 0);
    await t.page.keyboard.type('abc'); await seen(t, 'abc');
    assert.deepEqual(st.accepted, ['a', 'b', 'c']); assert.deepEqual(st.sent, ['a', 'a', 'a', 'b', 'c']);
    assert.equal(await t.page.locator('[data-terminal-notice]').count(), 0, 'the wait message stays');
    for (const how of ['abort', 502]) {
      st.sent.length = st.accepted.length = 0; let first = true;
      st.fail.input = () => { if (first) { first = false; return how; } return 0; };
      await t.page.keyboard.type('xyz'); await t.page.locator('[data-terminal-notice]').getByText(/It was not sent again/).waitFor(); await badge(t, 'Connected');
      assert.equal(st.sent[0], 'x'); assert.equal(st.sent.filter(s => s === 'x').length, 1, 'input with an unknown result was sent again');
      await t.page.waitForTimeout(300); st.sent.length = 0;
      if (how === 'abort') { await noOverflow(t); await t.shot(`terminal-unknown-input-${t.vpName}.png`); }
      await t.page.keyboard.type('q'); await t.page.waitForTimeout(300); assert.deepEqual(st.sent, ['q']);
      await button(t, 'Clear').click(); assert.equal(await t.page.locator('[data-terminal-notice]').count(), 0);
    }
    assert.equal(st.closed, 0);
  }},
  {...both, name: 'Terminal drops the input behind a part with an unknown result', fn: async t => {
    const st = await start(t); let first = true;
    st.fail.input = () => { if (first) { first = false; return 'abort'; } return 0; };
    // One paste of three parts.
    await t.page.locator('.xterm-helper-textarea').evaluate((e, text) => { const data = new DataTransfer(); data.setData('text/plain', text); e.dispatchEvent(new ClipboardEvent('paste', {clipboardData: data, bubbles: true})); }, 'p'.repeat(10000));
    await t.page.locator('[data-terminal-notice]').waitFor(); await t.page.waitForTimeout(500);
    assert.equal(st.sent.length, 1); assert.deepEqual(st.accepted, []); assert.equal(st.closed, 0);
  }},
  {...both, name: 'Terminal ends when the controller has no such session, and keeps the last screen', fn: async t => {
    const st = await start(t);
    st.fail.poll = 404; await badge(t, 'Exited'); assert.match(await t.page.getByRole('alert').innerText(), /ended this terminal session/);
    assert.ok(await t.page.locator('.screen').isVisible()); assert.equal(st.closed, 0);
    const n = st.polls; await t.page.waitForTimeout(900); assert.equal(st.polls, n, 'the panel still polls');
    await button(t, 'Reopen terminal').waitFor(); await noOverflow(t); await t.shot(`terminal-ended-${t.vpName}.png`);
  }},
  {...both, name: 'Terminal asks before the operator leaves the view with an open shell', fn: async t => {
    const st = await start(t); let answer = 'dismiss'; const asked = [];
    t.page.on('dialog', d => { asked.push(d.message()); return d[answer](); });
    await t.go('files'); await badge(t, 'Connected'); assert.equal(st.closed, 0);
    assert.equal(asked.length, 1); assert.match(asked[0], /command in it will stop/);
    answer = 'accept'; await t.go('files'); await t.page.locator('#terminal-h').waitFor({state: 'detached'}); assert.equal(st.closed, 1);
  }},
  {...both, name: 'Terminal reconnecting in the light theme', fn: async t => {
    const st = fakeTerminal(t); await t.open({view: 'terminal'}); await light(t);
    await button(t, 'Open terminal').click(); await badge(t, 'Connected'); await seen(t, 'ready$');
    st.fail.poll = 'abort'; await badge(t, 'Reconnecting'); await noOverflow(t); await t.shot(`terminal-reconnecting-light-${t.vpName}.png`);
  }}
]);
