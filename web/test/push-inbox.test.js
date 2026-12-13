import test from 'node:test';
import assert from 'node:assert/strict';
import {inboxLink, clickTarget, sectionFromSearch, INBOX_SECTION} from '../src/lib/pushInbox.js';

const worker = 'https://panel.example/assets/pushWorker-abc.js';

test('a sibling controller or unrelated page on the same origin cannot receive the inbox message', () => {
  const other = {url: 'https://panel.example/other/?view=board'};
  const app = {url: 'https://panel.example/?view=chat'};
  assert.equal(clickTarget([other, app], worker).client, app);
  assert.equal(clickTarget([other], worker).action, 'open');
});

test('the deep link names only the worker origin and the known inbox section', () => {
  const link = new URL(inboxLink(worker));
  assert.equal(link.origin, 'https://panel.example');
  assert.equal(link.pathname, '/');
  assert.equal(link.searchParams.get('view'), 'settings');
  assert.equal(link.searchParams.get('cc'), INBOX_SECTION);
  assert.equal(link.hash, '');
});

test('a path-prefix deployment keeps the prefix instead of escaping to root', () => {
  const link = new URL(inboxLink('https://panel.example/entropy/assets/pushWorker-abc.js'));
  assert.equal(link.pathname, '/entropy/');
  assert.equal(link.origin, 'https://panel.example');
});

test('a click focuses an open app window and never opens a second one', () => {
  const focused = [];
  const app = {url: 'https://panel.example/?view=board', focus: () => focused.push('app'), postMessage: () => {}};
  const other = {url: 'https://elsewhere.example/', focus: () => focused.push('other'), postMessage: () => {}};
  const target = clickTarget([other, app], worker);
  assert.equal(target.action, 'focus');
  assert.equal(target.client, app, 'only a window of the worker origin is used');
  target.client.focus();
  assert.deepEqual(focused, ['app']);
});

test('without an app window the click opens the deep link, never a payload URL', () => {
  const target = clickTarget([{url: 'https://elsewhere.example/'}], worker);
  assert.equal(target.action, 'open');
  assert.equal(target.url, inboxLink(worker));
  assert.ok(target.url.startsWith('https://panel.example/'));
});

test('the startup address only steers to a known Control Center section', () => {
  assert.equal(sectionFromSearch('?view=settings&cc=notifications'), 'notifications');
  assert.equal(sectionFromSearch('?cc=health'), 'health');
  assert.equal(sectionFromSearch('?cc='), null);
  assert.equal(sectionFromSearch('?cc=top-level-notifications'), null);
  assert.equal(sectionFromSearch(''), null);
});
