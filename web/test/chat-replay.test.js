// Regressions for audit item 1.01 and t_360062d7: a stream response that disappears after
// acceptance must never replay the message as JSON, and a stream left running by a destroyed
// ChatView must survive re-entry instead of being dropped.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import {streamOutcome} from '../src/lib/chatstream.js';
import {liveStream, liveSid, trackStream, noteStreamSession, releaseStream} from '../src/lib/chatLive.js';

const res = (status, body = 'x') => ({status, ok: status >= 200 && status < 300, body});

test('1.01: only a definitive unsupported route falls back to JSON; a lost response is unknown, never replayed', () => {
  assert.equal(streamOutcome(res(404), false), 'json');
  assert.equal(streamOutcome(res(405), false), 'json');
  assert.equal(streamOutcome(res(200), false), 'stream');
  // The request may have been accepted before the response was lost: never resend.
  assert.equal(streamOutcome(null, true), 'unknown');
  assert.equal(streamOutcome(null, false), 'unknown');
  // A response without a body was accepted: unreadable, not definitively refused.
  assert.equal(streamOutcome(res(200, null), false), 'unknown');
  assert.equal(streamOutcome(res(500), false), 'refused');
});

test('1.01: a reader that lost the key to a replacement releases only its own entry', () => {
  const key = JSON.stringify(['scope-live', '']);
  const mine = {turn: {}, ctl: {}, sid: ''}, theirs = {turn: {}, ctl: {}, sid: ''};
  trackStream(key, mine);
  trackStream(key, theirs); // a replacement reader took the key while mine was still open
  releaseStream(key, mine); // mine ends: it must not delete the entry that is not its own
  assert.equal(liveStream(key), theirs, 'the finished reader deleted the replacement entry');
  noteStreamSession(key, 'ses-2');
  assert.equal(liveSid(key), 'ses-2', 'the session of the current entry is readable');
  releaseStream(key, theirs);
  assert.equal(liveStream(key), null);
  assert.equal(liveSid(key), '', 'a released stream leaves no session behind');
});

test('re-entry: the live-stream registry keys streams by chat key and releases them when the reader ends', () => {
  const key = JSON.stringify(['scope-test', '']);
  assert.equal(liveStream(key), null);
  const entry = {turn: {}, ctl: {}, sid: ''};
  trackStream(key, entry);
  assert.equal(liveStream(key), entry);
  noteStreamSession(key, 'ses-1');
  assert.equal(liveStream(key).sid, 'ses-1');
  noteStreamSession(key, '');
  assert.equal(liveStream(key).sid, 'ses-1', 'an empty session never overwrites a known one');
  releaseStream(key);
  assert.equal(liveStream(key), null);
});
