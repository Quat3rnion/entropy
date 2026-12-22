import test from 'node:test';
import assert from 'node:assert/strict';
import {autoRetryState, autoRetryBody} from '../src/lib/autoRetry.js';
import {subsectionFor} from '../src/lib/settingsSections.js';

test('the save body holds auto_retry only, never the controller-owned mark', () => {
  assert.deepEqual(autoRetryBody(true), {auto_retry: true});
  assert.deepEqual(autoRetryBody(false), {auto_retry: false});
});

test('a controller without the field is unsupported, never off', () => {
  assert.equal(autoRetryState({auto_dispatch: true}), 'unsupported');
  assert.equal(autoRetryState({auto_dispatch: true}, true), 'unsupported', 'a later failed read keeps the last good settings');
  assert.equal(autoRetryState({auto_retry: false}), 'ready');
  assert.equal(autoRetryState({auto_retry: true, auto_retry_mark: 7}), 'ready');
  assert.equal(autoRetryState({auto_retry: null}), 'unavailable');
});

test('settings that were not read are loading or unavailable, never unsupported', () => {
  assert.equal(autoRetryState(null), 'loading');
  assert.equal(autoRetryState(null, true), 'unavailable');
});

test('a search for automatic retry finds its panel', () => {
  assert.equal(subsectionFor('project', ['automatic', 'retry']), 'auto-retry-heading');
  assert.equal(subsectionFor('project', ['automatic', 'dispatch']), 'auto-dispatch-heading');
});
