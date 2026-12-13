import assert from 'node:assert/strict';
import test from 'node:test';
import {loadView, cachedView, chunkProblem} from '../src/lib/lazyView.js';
import {styleLast} from '../vite.config.js';

test('3.08 a failed page load is not cached, so Try again fetches again; a success is reused', async () => {
  let calls = 0, fail = true;
  const load = async () => { calls++; if (fail) throw new TypeError('Failed to fetch dynamically imported module'); return {default: 'Page'}; };
  await assert.rejects(loadView(load));
  assert.equal(cachedView(load), undefined);
  fail = false;
  assert.equal(await loadView(load), 'Page');
  assert.equal(cachedView(load), 'Page');
  assert.equal(calls, 2);
});

test('3.08 the failure text says when the device is offline', () => {
  assert.match(chunkProblem(true), /could not download the code/);
  assert.doesNotMatch(chunkProblem(true), /offline/);
  assert.match(chunkProblem(false), /offline/);
});

test('3.08 styleLast moves the style.css block to the end of the stylesheet and refuses a sheet without markers', () => {
  const s = '[data-entropy-css-mark=style-start]{--entropy-css-mark:1}', e = '[data-entropy-css-mark=style-end]{--entropy-css-mark:2}';
  assert.equal(styleLast(`.a{}${s}.g{}${e}.lazy{}`), `.a{}.lazy{}${s}.g{}${e}`);
  assert.throws(() => styleLast('.a{}'), /markers not found/);
});
