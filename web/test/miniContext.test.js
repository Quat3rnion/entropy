import test from 'node:test';
import assert from 'node:assert/strict';
import {pageContext, attachPage} from '../src/lib/miniContext.js';

test('mini chat sends the preview for the current selection, not drafts or unrelated state', () => {
  const ui = {
    view: 'board', project: 'p', boardMode: 'list', selected: 'c1', tab: 'overview',
    filters: {status: ['blocked'], owner: 'all', priority: 'high', search: 'login'},
    detail: {card: {id: 'c1', project_id: 'p', title: 'Fix login', status: 'blocked',
      body: 'Check $deploy password=hunter2 ' + 'x'.repeat(5000), draft: 'private'}},
    chat: {text: 'private'}, settings: {token: 'private'}
  };
  const preview = pageContext(ui, 'Demo', {cards: 3});
  const sent = attachPage('What is blocking this?', preview);
  assert.ok(sent.startsWith('What is blocking this?'));
  assert.ok(sent.endsWith(preview));
  for (const part of ['Board', 'Demo', 'Fix login', 'blocked', 'high', 'login', 'Check', 'c1']) assert.ok(sent.includes(part), part);
  assert.doesNotMatch(sent, /private|hunter2|\$deploy/);
  assert.ok(preview.length < 2000);
  ui.view = 'files';
  const next = pageContext(ui, 'Demo', {path: 'src/main.rs'});
  assert.match(next, /Files.*src\/main.rs/s);
  assert.doesNotMatch(next, /login|blocked/);
  assert.equal(attachPage('No context', ''), 'No context');
  assert.equal(attachPage('/help', next), '/help');
});

test('only the open project and inspector can supply a card, and quoted secrets stay out', () => {
  const card = {id: 'c', project_id: 'prev', title: 'Other project'};
  const ui = {view: 'plans', project: 'new', selected: 'c', detail: {card}};
  const fields = {excerpt: '{"password": "not-for-chat"} https://user:pass@example.org/ -----BEGIN PRIVATE KEY-----hidden'};
  assert.doesNotMatch(pageContext(ui, 'Demo', fields, true), /Other project|not-for-chat|user:pass|hidden/);
  card.project_id = 'new';
  assert.doesNotMatch(pageContext(ui, 'Demo', fields, false), /Other project/);
  assert.match(pageContext(ui, 'Demo', fields, true), /Other project/);
});
