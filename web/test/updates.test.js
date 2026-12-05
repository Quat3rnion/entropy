import test from 'node:test';
import assert from 'node:assert/strict';
import {compareVersions, releaseNotes} from '../src/lib/updates.js';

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
