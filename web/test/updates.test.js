import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {compareVersions, releaseNotes} from '../src/lib/updates.js';

test('the bundled panel and server advertise the same release version', () => {
  const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
  const server = read('../../crates/server/Cargo.toml').match(/^version\s*=\s*"([^"]+)"/m)[1];
  const panel = JSON.parse(read('../package.json'));
  const lock = JSON.parse(read('../package-lock.json'));
  assert.equal(panel.version, server);
  assert.equal(lock.version, server);
  assert.equal(lock.packages[''].version, server);
});

test('release comparison follows SemVer precedence, not text order or machine-integer precision', () => {
  const versions = ['1.2.3-alpha', '1.2.3-alpha.1', '1.2.3-alpha.beta', '1.2.3-beta', '1.2.3-beta.2',
    '1.2.3-beta.11', '1.2.3-rc.1', '1.2.3', '1.10.0', '9007199254740992.0.0', '9007199254740993.0.0'];
  versions.slice(1).forEach((v, i) => {
    assert.equal(compareVersions(v, versions[i]), 1);
    assert.equal(compareVersions(versions[i], v), -1);
  });
  assert.equal(compareVersions('1.0.0-rc.9007199254740992', '1.0.0-rc.9007199254740993'), -1);
  assert.equal(compareVersions('1.0.0+a', '1.0.0+b'), 0);
  for (const bad of [null, '1.2', 'v1.2.3', '01.2.3', '1.2.3-01', '1.2.3-a..b', '1.0.0\n']) {
    assert.equal(compareVersions(bad, '1.2.3'), null);
  }
});

test('notes link must match the exact version, repository, protocol and tag page', () => {
  const tag = 'v1.0.0-rc.2+test', version = tag.slice(1);
  const root = 'https://github.com/Quat3rnion/entropy/releases/tag/';
  for (const url of [root + tag, root + encodeURIComponent(tag)]) assert.equal(releaseNotes({version, tag, url}), url);
  for (const url of [root + 'v1.0.1', root.replace('github.com', 'github.com.example'), root.replace('https', 'http') + tag,
    root + tag + '?go=elsewhere', 'javascript:alert(1)']) assert.equal(releaseNotes({version, tag, url}), '');
  assert.equal(releaseNotes({version, tag: '../elsewhere', url: root + '../elsewhere'}), '');
});

// t_c5c14e97 review: the update check (every api() call) resolves under the panel's base, and a failed check is retried.
import {apiBase} from '../src/lib/api.js';
import {retryPlan, RETRY_MS} from '../src/lib/updates.js';

test('API calls resolve under the directory the panel bundle was served from, so a path prefix works', () => {
  assert.equal(apiBase('https://host.example/entropy/assets/index-x.js'), 'https://host.example/entropy/api');
  assert.equal(apiBase('https://host.example/assets/index-x.js'), 'https://host.example/api');
  assert.equal(apiBase('http://127.0.0.1:18391/a/b/assets/index-x.js'), 'http://127.0.0.1:18391/a/b/api');
  // No module URL (tests, dev server): the same-origin root, as before.
  assert.equal(apiBase(undefined), '/api');
  assert.equal(apiBase('not a url'), '/api');
});

test('a failed update check is retried: after sign-in for a 401, on the next interval for other failures, never for a missing endpoint', () => {
  assert.deepEqual(retryPlan({status: 401}, 1000), {afterSignIn: true, at: 0});
  assert.deepEqual(retryPlan({status: 500}, 1000), {afterSignIn: false, at: 1000 + RETRY_MS});
  assert.deepEqual(retryPlan({name: 'TimeoutError', status: 0}, 1000), {afterSignIn: false, at: 1000 + RETRY_MS});
  assert.equal(retryPlan({status: 404}, 1000), null);
  assert.ok(RETRY_MS >= 60000, 'a failing endpoint is not hammered');
});

test('an answered check with status unavailable is retried on the next interval; ok is not', async () => {
  const {resultRetry} = await import('../src/lib/updates.js');
  assert.deepEqual(resultRetry({status: 'unavailable', release: null}, 1000), {afterSignIn: false, at: 1000 + RETRY_MS});
  assert.equal(resultRetry({status: 'ok', release: null}, 1000), null);
});
