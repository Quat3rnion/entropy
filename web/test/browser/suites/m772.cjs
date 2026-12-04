const {suite, assert} = require('../lib.cjs');
const {controller} = require('../fake-controller.cjs');
const fake = target => controller(target, 'm772');
const {json} = require('./_shared.cjs');
const {pick} = require('./orchestrator.cjs').helpers;

const panel = t => t.page.getByRole('region', {name: 'Transferred files'});
const transfer = name => ({sender: 'operator', files: [{name, size: 5, transfer_id: 'recorded-file'}]});

module.exports = suite('m772', [
  {name: 'm772 Sessions lists only scoped files and sends a multipart file to a selected agent', needs: ['project', 'sessions'], viewports: ['desktop', 'mobile'], fn: async t => {
    const session = t.data.sessions[0];
    let sent = false;
    await fake(t.page).route(['GET /api/agents'], r => json(r, {agents: [{name: 'reviewer'}]}), {url: '**/api/agents?project=*'});
    await fake(t.page).route(['GET /api/messages'], r => {
      const q = new URL(r.request().url()).searchParams;
      assert.equal(q.get('project'), session.project);
      assert.equal(q.get('session'), session.id);
      assert.equal(q.has('card'), false);
      return json(r, sent ? [transfer('note.txt')] : []);
    }, {url: /\/api\/messages\?/});
    await fake(t.page).route(['POST /api/messages'], r => {
      assert.equal(r.request().method(), 'POST');
      assert.match(r.request().headers()['content-type'], /^multipart\/form-data; boundary=/);
      const raw = r.request().postData();
      assert.ok(raw.includes(JSON.stringify({project: session.project, session: session.id, recipient: 'reviewer', body: 'Please review.'})));
      assert.match(raw, /name="files"; filename="note\.txt"/);
      assert.match(raw, /hello/);
      sent = true;
      return json(r, {id: 3}, 201);
    });
    await t.open({view: 'sessions'});
    await t.page.getByRole('list', {name: 'Sessions'}).locator('.rowbtn', {hasText: session.goal}).click();
    const files = panel(t);
    await files.getByText('No transferred files in this session.').waitFor();
    await files.getByText('Send file to agent', {exact: true}).click();
    await pick(t, 'Recipient agent', 'reviewer');
    await files.getByLabel('File', {exact: true}).setInputFiles({name: 'note.txt', mimeType: 'text/plain', buffer: Buffer.from('hello')});
    await files.getByLabel('Message (optional)').fill('Please review.');
    await files.getByRole('button', {name: 'Send file', exact: true}).click();
    await files.getByText('File sent.').waitFor();
    const link = files.getByRole('link', {name: 'note.txt'});
    await link.waitFor();
    assert.equal(await link.getAttribute('href'), '/api/transfers/recorded-file/content');
    assert.ok(sent);
  }},
  {name: 'm772 Card Files has card scope, a download, and no send form for a viewer', needs: ['project', 'cards'], fn: async t => {
    const card = t.data.cards.find(c => c.status !== 'archived');
    await fake(t.page).route(['GET /api/auth/state'], r => json(r, {required: true, env_forced: false, has_users: true, principal: {id: 'viewer', name: 'Viewer', role: 'viewer'}}));
    await fake(t.page).route(['GET /api/messages'], r => {
      const q = new URL(r.request().url()).searchParams;
      assert.equal(q.get('project'), t.data.projectId);
      assert.equal(q.get('card'), card.id);
      assert.equal(q.has('session'), false);
      return json(r, [transfer('card-result.txt')]);
    }, {url: /\/api\/messages\?/});
    await t.open({view: 'board'});
    await t.openDrawer(card.title);
    await t.page.getByRole('tab', {name: 'Files', exact: true}).click();
    const files = panel(t);
    await files.getByRole('link', {name: 'card-result.txt'}).waitFor();
    assert.equal(await files.getByText('Send file to agent', {exact: true}).count(), 0);
  }},
]);
